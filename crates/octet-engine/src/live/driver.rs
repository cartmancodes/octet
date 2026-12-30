//! The vendor process loop every protocol shares. Each vendor's wire format
//! lives in its own file as a `Protocol`; this loop owns the timers,
//! approvals and commands, and calls the protocol for the rest.
use super::{
    BUSY, CANNOT_START, CUT_MARK, Channels, Command, Config, DriverError, Engine, Event,
    FULL_ACCESS_RECONNECTS, HEADROOM, ImageAttachment, Limits, Mode, NO_TURN, NOT_SENT, Outcome,
    Prepared, TurnGate, deadline_after, launch_env, prepare,
    protocol::{Core, Phase, Protocol},
    redact::Redactor,
    vendor_process,
};
use crate::auth::Auth;
use octet_proc::{Process, ProcessConfig};
use serde_json::Value;
use std::{ffi::OsString, path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

/// One vendor connection: the shared core and the vendor's protocol.
struct Driver<P> {
    core: Core,
    protocol: P,
    /// Turn commands the user cancelled before they started.
    gate: TurnGate,
    /// A turn command that arrived, while idle, with a mode switch waiting
    /// for the vendor (see `must_hold`): it starts once the switch is
    /// confirmed or refused, so a switch sent while idle lands before the
    /// next prompt, and fails unsent if the switch is reported unconfirmed.
    /// Or one that waits for the protocol (see `Protocol::must_wait`): it
    /// is sent once that is done. While one is held no other command is
    /// read, so the command queue's own bound (and its `Busy` refusal)
    /// still applies; frames, timers, cancel and stop stay live.
    held: Option<Held>,
    /// The mode of the last switch sent to the vendor.
    switch_target: Option<Mode>,
}

/// A turn command held until a pending mode switch resolves, or until
/// what the protocol waits for is done.
struct Held {
    /// The command, not yet sent.
    command: Command,
    /// Its number among turn commands, which a cancel may cover.
    turn: u64,
    /// It waits for the protocol (`Protocol::must_wait`), not for a switch.
    waits: bool,
}

/// Why `engine`'s CLI did not start.
pub(super) fn cannot_start(engine: Engine, error: &octet_proc::ProcessError) -> String {
    format!("{CANNOT_START}{engine}: {error}. Install the CLI and sign in first.")
}

/// Runs one session with protocol `P` until it stops.
pub(super) async fn run<P: Protocol>(
    config: Config,
    limits: Limits,
    channels: Channels,
) -> Result<(), String> {
    let Channels {
        mut commands,
        mut cancel,
        mut stopping,
        events,
        key,
        tools_ran,
        asks_anew,
    } = channels;
    let engine = config.engine;
    if config.fork && !engine.provider().forks {
        return Err(format!("{} cannot fork a session", engine.title()));
    }
    let Prepared {
        notices,
        scratch,
        workspace,
        env,
        env_remove,
        secret,
    } = {
        // A keychain read can take up to its deadline: off the async workers.
        let config = config.clone();
        tokio::task::spawn_blocking(move || prepare(&config))
            .await
            .map_err(|error| format!("Could not prepare the session: {error}"))??
    };
    if let Some(secret) = &secret {
        // Set once, here; a driver that panics later is reported masked.
        let _ = key.set(secret.clone());
    }
    // And the panic hook masks it, until the session ends.
    let _active = secret.as_ref().map(super::panic_mask::register);
    // Key mode: the key is masked in the final error too, whose stderr tail
    // could print it.
    let mask = secret.as_ref().map(Redactor::new);
    let masked = |result: Result<(), String>| match &mask {
        Some(mask) => result.map_err(|error| mask.line(&error)),
        None => result,
    };
    // Declared before the process, so it is dropped after it: the folder goes
    // once the CLI has stopped, and when the spawn fails.
    let _scratch = Scratch(scratch);
    let command = child_process(&config, P::launch_args(&config), env, env_remove);
    let process = Process::spawn(&command).map_err(|e| cannot_start(engine, &e))?;
    let mut driver = Driver {
        core: Core::new::<P>(config, limits, process, events, (tools_ran, asks_anew)),
        protocol: P::default(),
        gate: TurnGate::default(),
        held: None,
        switch_target: None,
    };
    if let Some(secret) = &secret {
        // The hint is key mode's: a key inherited in subscription mode is
        // masked, and the notice at the start already named it.
        let hint = (driver.core.config.auth == Auth::Key).then(|| super::claude::key_hint(secret));
        driver.core.hide_key(secret, hint);
    }
    driver.protocol.prepared(workspace);
    let result = match std::mem::take(&mut driver.core.config.start_notices)
        .into_iter()
        .chain(notices)
        .try_for_each(|notice| driver.core.emit(Event::Notice(notice)))
    {
        Ok(()) => driver.run(&mut commands, &mut cancel, &mut stopping).await,
        Err(error) => Err(error),
    };
    driver.protocol.stopping(&mut driver.core).await;
    driver
        .core
        .end_key_mode(matches!(result, Err(DriverError::Vendor(_))))
        .await;
    let report = driver.core.process.shutdown().await;
    let verified = report.reaped && report.descendants_stopped;
    masked(finish(result, verified, engine, &report.stderr_tail))
}

/// The vendor CLI's process for `config`: `args`, the provider's launch
/// environment with `prepare`'s `env` set on top, and every inherited
/// variable `prepare` asked to remove (key mode's credentials and routing)
/// taken away.
fn child_process(
    config: &Config,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    env_remove: Vec<OsString>,
) -> ProcessConfig {
    let mut child_env = launch_env(config);
    child_env.extend(env);
    let mut command = vendor_process(
        config.engine,
        config.binary.clone(),
        args,
        child_env,
        config.cwd.clone(),
    );
    command.env_remove.extend(env_remove);
    command
}

/// A folder made for one launch (`Prepared::scratch`), removed with what is
/// in it when dropped. A failure to remove it is ignored.
struct Scratch(Option<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(folder) = &self.0 {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// The session's result: the vendor's error with its stderr, and a note when
/// its processes could not be confirmed stopped. Neither hides the other.
fn finish(
    result: Result<(), DriverError>,
    verified: bool,
    engine: Engine,
    stderr: &[u8],
) -> Result<(), String> {
    const UNVERIFIED: &str = "Could not verify all vendor children stopped";
    match (result, verified) {
        (Ok(()), true) => Ok(()),
        (Ok(()), false) => Err(UNVERIFIED.into()),
        (Err(error), true) => Err(with_stderr(error, engine, stderr)),
        (Err(error), false) => Err(format!(
            "{}\n{UNVERIFIED}",
            with_stderr(error, engine, stderr)
        )),
    }
}

impl<P: Protocol> Driver<P> {
    async fn run(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        cancel: &mut watch::Receiver<u64>,
        stopping: &mut watch::Receiver<bool>,
    ) -> Result<(), DriverError> {
        self.protocol.initialize(&mut self.core).await?;
        self.core.deadline = deadline_after(self.core.limits.connect);
        loop {
            self.release_held(cancel).await?;
            let wake = self.next_wake();
            // Backpressure: while the interface is behind, leave the vendor's
            // output in the transport's queue (and then the pipe) instead of
            // overflowing the event queue. Commands, cancel and timers stay live.
            let roomy = self.core.tx.capacity() > HEADROOM;
            let tx = &self.core.tx;
            tokio::select! {
                biased;
                _ = stopping.changed() => {
                    self.interrupt_before_stop().await;
                    break;
                }
                changed = cancel.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    self.cancel_held(cancel)?;
                    self.on_cancel().await?;
                }
                () = tokio::time::sleep_until(wake), if self.timers_armed() => self.on_timer().await?,
                command = commands.recv(), if self.held.is_none() => match command {
                    None => break,
                    Some(command) => {
                        if self.gate.cancelled(&command, cancel) {
                            self.cancelled_before_start(&command)?;
                        } else if let Some(target) = self.mode_unknown_for(&command) {
                            self.refuse_while_mode_unknown(&command, target)?;
                        } else if self.must_hold(&command) {
                            self.hold(command)?;
                        } else {
                            let turn = self.gate.last();
                            self.dispatch(command, turn, false).await?;
                        }
                    }
                },
                // The held command's check (or whatever it waits for) is
                // done: the loop's top sends or refuses it.
                () = self.protocol.wait_over(), if self.held.as_ref().is_some_and(|held| held.waits) => {}
                // Waits for room; the permits are released at once.
                room = async { tx.reserve_many(HEADROOM + 1).await.map(drop) }, if !roomy => {
                    // The interface has gone: the session is over.
                    if room.is_err() {
                        break;
                    }
                }
                frame = self.core.process.next_frame(), if roomy => {
                    let frame = frame
                        .map_err(|e| e.to_string())?
                        .ok_or("Vendor disconnected. Check its login and installation.")?;
                    self.on_frame(frame).await?;
                }
            }
        }
        Ok(())
    }

    /// A mode switch takes effect only from the next turn: the provider
    /// says so, or its protocol holds turns for a pending switch.
    fn switch_reaches_next_turn_only(&self) -> bool {
        self.core.config.engine.provider().mode_applies_next_turn
            || self.protocol.holds_turn_for_switch()
    }

    /// Whether `command` waits for the pending mode switch: a turn the
    /// session could start now, sent while the vendor has not answered a
    /// switch, on a provider whose switch reaches only the next turn
    /// (opencode applies it at the next prompt) or whose protocol holds a
    /// turn for a pending switch (`Protocol::holds_turn_for_switch`:
    /// Antigravity answers requests in no fixed order). Claude reads its
    /// input in order, so its switch is applied before a prompt sent after
    /// it. A busy session refuses the turn at once, as it would anyway.
    fn must_hold(&self, command: &Command) -> bool {
        command.starts_turn()
            && self.core.phase == Phase::Idle
            && self.switch_reaches_next_turn_only()
            && self.protocol.mode_change_pending()
    }

    /// The target of an unanswered, timed-out switch when `command` is a
    /// turn the session could start now on a provider whose switch reaches
    /// only the next turn: the vendor may run either mode, so the turn must
    /// not be sent.
    fn mode_unknown_for(&self, command: &Command) -> Option<Mode> {
        (command.starts_turn()
            && self.core.phase == Phase::Idle
            && self.switch_reaches_next_turn_only())
        .then(|| self.protocol.mode_unsettled())
        .flatten()
    }

    /// A turn sent while the vendor's mode is unknown: recorded as failed,
    /// never sent, saying how to get out (wait, or `/reconnect`, which
    /// resumes the session with its model and sets the header's mode).
    fn refuse_while_mode_unknown(
        &self,
        command: &Command,
        target: Mode,
    ) -> Result<(), DriverError> {
        let display = command.turn_display().unwrap_or_default().to_owned();
        self.core.emit(Event::User(display))?;
        self.core.emit(Event::Started)?;
        self.core.emit(Event::Error(format!(
            "{NOT_SENT}{} has not confirmed the switch to {}, so its mode is unknown. \
             Wait for it, or use /reconnect to start again in {}",
            self.core.config.engine.title(),
            target.label(),
            self.core.mode.label()
        )))?;
        self.core.emit(Event::Finished {
            outcome: Outcome::Failed,
        })
    }

    /// Holds `command` until the pending switch resolves, saying so: a
    /// compaction or a skill is a turn, not the user's prompt.
    fn hold(&mut self, command: Command) -> Result<(), DriverError> {
        let what = match command {
            Command::Compact | Command::Skill { .. } => "starting the turn",
            _ => "sending your prompt",
        };
        let turn = self.gate.last();
        self.held = Some(Held {
            command,
            turn,
            waits: false,
        });
        let target = self.switch_target.map_or("the new mode", Mode::label);
        self.core.emit(Event::Notice(format!(
            "Waiting for {} to confirm the switch to {target} before {what}",
            self.core.config.engine.title()
        )))
    }

    /// Starts `command`, numbered `turn`, unless the protocol says it must
    /// wait first: then it is held, saying so unless it already `waited`
    /// (a reading tried again).
    async fn dispatch(
        &mut self,
        command: Command,
        turn: u64,
        waited: bool,
    ) -> Result<(), DriverError> {
        let waits = if command.starts_turn() && self.core.phase == Phase::Idle {
            self.protocol.must_wait(&self.core, &command)
        } else {
            None
        };
        let Some(what) = waits else {
            return self.on_command(command).await;
        };
        self.held = Some(Held {
            command,
            turn,
            waits: true,
        });
        if waited {
            return Ok(());
        }
        self.core.emit(Event::Notice(format!(
            "Checking /{what} against {}'s definitions…",
            self.core.config.engine.title()
        )))
    }

    /// Starts the held turn once no switch is pending, or once what it
    /// waits for is done; one the user cancelled meanwhile is recorded as
    /// interrupted, and one whose switch went unconfirmed fails, neither of
    /// them sent.
    async fn release_held(&mut self, cancel: &watch::Receiver<u64>) -> Result<(), DriverError> {
        let still = match &self.held {
            None => return Ok(()),
            Some(held) if held.waits => self.protocol.waiting(),
            Some(_) => self.protocol.mode_change_pending(),
        };
        if still {
            return Ok(());
        }
        let Some(held) = self.held.take() else {
            return Ok(());
        };
        if TurnGate::covers(held.turn, cancel) {
            self.cancelled_before_start(&held.command)
        } else if !held.waits && self.protocol.take_switch_timed_out() {
            self.unsent_behind_switch(&held.command)
        } else {
            self.dispatch(held.command, held.turn, held.waits).await
        }
    }

    /// A cancel that covers the held turn ends it now, unsent, instead of
    /// when the switch resolves.
    fn cancel_held(&mut self, cancel: &watch::Receiver<u64>) -> Result<(), DriverError> {
        match self.held.take() {
            Some(held) if TurnGate::covers(held.turn, cancel) => {
                self.cancelled_before_start(&held.command)
            }
            held => {
                self.held = held;
                Ok(())
            }
        }
    }

    /// The earliest timer. The connect/turn deadline is stale when idle;
    /// counting it then would make every idle timer fire immediately and spin.
    /// It is also paused while an approval waits: the vendor is then silent
    /// because of us.
    fn next_wake(&self) -> Instant {
        let core = &self.core;
        let watchdog =
            (core.phase.watchdog_applies() && core.pending.is_empty()).then_some(core.deadline);
        core.pending
            .values()
            .map(|pending| pending.deadline)
            .chain(self.protocol.deadline())
            .chain(watchdog)
            .min()
            .unwrap_or(core.deadline)
    }

    fn timers_armed(&self) -> bool {
        let core = &self.core;
        core.phase.watchdog_applies()
            || !core.pending.is_empty()
            || self.protocol.deadline().is_some()
    }

    /// A turn still running when the session stops is interrupted first, so
    /// the vendor does not carry on with it while it exits. Best effort: the
    /// shutdown that follows stops it either way.
    async fn interrupt_before_stop(&mut self) {
        if self.core.phase.is_running() && self.core.phase != Phase::Interrupting {
            let _ = self.protocol.interrupt(&mut self.core).await;
        }
    }

    async fn on_cancel(&mut self) -> Result<(), DriverError> {
        if !self.core.phase.is_ready() {
            return Err(DriverError::Cancelled);
        }
        // Already stopping: a second Esc must not resend the interrupt or
        // push the deadline for an unresponsive vendor further out.
        if !self.core.phase.is_running() || self.core.phase == Phase::Interrupting {
            return Ok(());
        }
        self.core.phase = Phase::Interrupting;
        self.protocol.interrupt(&mut self.core).await?;
        self.core.deadline = deadline_after(self.core.limits.interrupt);
        self.core.deny_all_pending().await
    }

    async fn on_timer(&mut self) -> Result<(), DriverError> {
        // The connect/turn deadline only applies while connecting or in a turn;
        // when idle it is stale and other timers can wake this branch.
        let core = &mut self.core;
        if core.phase.watchdog_applies()
            && core.pending.is_empty()
            && Instant::now() >= core.deadline
        {
            return Err(self.watchdog_error().into());
        }
        let expired: Vec<u64> = core
            .pending
            .iter()
            .filter(|(_, pending)| pending.deadline <= Instant::now())
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            let Some(pending) = core.pending.remove(&id) else {
                continue;
            };
            core.rejected = true;
            core.send(core.deny(&pending.wire, "No answer in time; denied"))
                .await?;
            core.emit(Event::ApprovalClosed(id))?;
            core.emit(Event::Notice("Approval timed out and was denied".into()))?;
            core.resume_watchdog();
        }
        self.protocol.on_deadline(&mut self.core).await
    }

    fn watchdog_error(&self) -> String {
        let core = &self.core;
        if !core.phase.is_ready() {
            format!(
                "Vendor did not finish connecting within {}; session stopped.",
                seconds(core.limits.connect)
            )
        } else if core.phase == Phase::Interrupting {
            format!(
                "Vendor did not stop within {} of the interrupt; session stopped. Resume using the session ID.",
                seconds(core.limits.interrupt)
            )
        } else {
            format!(
                "Vendor sent nothing for {}; session stopped. Resume using the session ID.",
                seconds(core.limits.turn_idle)
            )
        }
    }

    /// A turn cancelled before it reached the vendor: recorded as an
    /// interrupted turn, never sent.
    fn cancelled_before_start(&self, command: &Command) -> Result<(), DriverError> {
        let display = command.turn_display().unwrap_or_default().to_owned();
        self.core.emit(Event::User(display))?;
        self.core.emit(Event::Started)?;
        self.core.emit(Event::Finished {
            outcome: Outcome::Interrupted,
        })
    }

    /// A turn held behind a switch the vendor did not confirm in time:
    /// recorded as failed, never sent. The vendor may already have applied
    /// the switch, so the turn could run under a mode the header does not
    /// show.
    fn unsent_behind_switch(&self, command: &Command) -> Result<(), DriverError> {
        let display = command.turn_display().unwrap_or_default().to_owned();
        let target = self.switch_target.map_or("the new mode", Mode::label);
        self.core.emit(Event::User(display))?;
        self.core.emit(Event::Started)?;
        self.core.emit(Event::Error(format!(
            "{NOT_SENT}{} has not confirmed the switch to {target}; send it again once it does",
            self.core.config.engine.title()
        )))?;
        self.core.emit(Event::Finished {
            outcome: Outcome::Failed,
        })
    }

    async fn on_command(&mut self, command: Command) -> Result<(), DriverError> {
        match command {
            Command::Prompt(text) => self.start_turn(text.clone(), text, Vec::new()).await,
            Command::PromptWithDisplay {
                wire,
                display,
                images,
            } => self.start_turn(wire, display, images).await,
            Command::Answer { id, allow } => self.answer_approval(id, allow).await,
            Command::SetMode(target) => self.set_mode(target).await,
            Command::Steer(text) => self.steer(text).await,
            Command::SetEffort(effort) => self.set_effort(effort).await,
            Command::DescribeEffort => {
                let set = self.core.config.effort.as_deref();
                let summary = self
                    .protocol
                    .effort_summary(set)
                    .unwrap_or_else(|| effort_summary(self.core.config.engine, set));
                self.core.emit(Event::Notice(summary))
            }
            Command::Compact => self.compact().await,
            Command::Skill {
                name,
                path,
                args,
                display,
                context,
            } => {
                if self.begin_turn(display)? {
                    self.protocol
                        .send_skill(
                            &mut self.core,
                            &name,
                            path.as_deref(),
                            &args,
                            context.as_deref(),
                        )
                        .await?;
                }
                Ok(())
            }
        }
    }

    async fn start_turn(
        &mut self,
        wire: String,
        display: String,
        images: Vec<ImageAttachment>,
    ) -> Result<(), DriverError> {
        if self.begin_turn(display)? {
            self.protocol
                .send_prompt(&mut self.core, &wire, &images)
                .await?;
        }
        Ok(())
    }

    /// Compaction runs as a turn, so Esc cancels it and its events stream;
    /// its completion is announced.
    async fn compact(&mut self) -> Result<(), DriverError> {
        if self.begin_turn("/compact".into())? {
            self.core.compacting = true;
            self.protocol.compact(&mut self.core).await?;
        }
        Ok(())
    }

    /// Starts a turn shown as `display`; false (with a notice) when the
    /// session is not ready for one.
    fn begin_turn(&mut self, display: String) -> Result<bool, DriverError> {
        if !self.core.phase.is_ready() || self.core.phase.is_running() {
            self.core.emit(Event::Notice(BUSY.into()))?;
            return Ok(false);
        }
        self.core.phase = Phase::InTurn;
        self.core.compacting = false;
        self.core.rejected = false;
        self.protocol.turn_started();
        self.core.deadline = deadline_after(self.core.limits.turn_idle);
        self.core.emit(Event::User(display))?;
        self.core.emit(Event::Started)?;
        Ok(true)
    }

    /// Live where the provider takes effort per turn or by request. Where it
    /// takes it only at launch, neither the interface (it reconnects instead)
    /// nor `--rpc` (it refuses the command) sends this; a sender that does
    /// is told the level did not change.
    async fn set_effort(&mut self, effort: Option<String>) -> Result<(), DriverError> {
        let provider = self.core.config.engine.provider();
        if !provider.effort_live {
            return self.core.emit(Event::Notice(format!(
                "{} takes reasoning effort at launch: this session's level did not change",
                provider.title
            )));
        }
        if self
            .protocol
            .set_effort(&mut self.core, effort.clone())
            .await?
        {
            return Ok(());
        }
        let notice = effort_notice(effort.as_deref(), self.core.phase.is_running());
        self.core.config.effort = effort;
        self.core.emit(Event::Notice(notice))
    }

    async fn steer(&mut self, text: String) -> Result<(), DriverError> {
        match self.core.phase {
            Phase::InTurn => {}
            Phase::Interrupting => {
                return self.core.emit(Event::Notice(format!(
                    "The turn is stopping; this steer was not sent: {text}"
                )));
            }
            _ => {
                return self.core.emit(Event::Notice(NO_TURN.into()));
            }
        }
        if self.protocol.steer(&mut self.core, &text).await? {
            self.core.emit(Event::User(format!("[steer] {text}")))
        } else {
            let title = self.core.config.engine.title();
            self.core.emit(Event::Notice(format!(
                "{title} cannot steer the running turn"
            )))
        }
    }

    async fn answer_approval(&mut self, id: u64, allow: bool) -> Result<(), DriverError> {
        let core = &mut self.core;
        let Some(pending) = core.pending.remove(&id) else {
            return core.emit(Event::Notice("That approval is no longer active".into()));
        };
        let withheld = allow && P::allow_withheld(&pending.wire);
        core.rejected |= !allow || withheld;
        core.send(core.answer(&pending.wire, allow)).await?;
        if withheld {
            core.note_declined(&pending.wire);
            core.emit(Event::Notice(format!(
                "{} offered no way to allow this request once; Octet refused it instead",
                core.config.engine.title()
            )))?;
        }
        core.emit(Event::ApprovalClosed(id))?;
        // The silence watchdog was paused while the user decided.
        core.resume_watchdog();
        Ok(())
    }

    async fn set_mode(&mut self, target: Mode) -> Result<(), DriverError> {
        // Refusals re-emit the current mode so the TUI clears its pending indicator.
        let core = &self.core;
        if target == Mode::FullAccess || core.mode == Mode::FullAccess {
            core.emit(Event::Notice(FULL_ACCESS_RECONNECTS.into()))?;
            core.emit(Event::ModeChanged(core.mode))
        } else if !core.phase.is_ready() {
            core.emit(Event::Notice(
                "Wait for the connection before changing modes".into(),
            ))?;
            core.emit(Event::ModeChanged(core.mode))
        } else if self.protocol.mode_change_pending() {
            core.emit(Event::Notice("A mode change is already pending".into()))
        } else if target == core.mode {
            core.emit(Event::ModeChanged(core.mode))
        } else {
            self.switch_target = Some(target);
            self.protocol.set_mode(&mut self.core, target).await
        }
    }

    async fn on_frame(&mut self, frame: Value) -> Result<(), DriverError> {
        // The turn limit is a silence watchdog, not a cap on turn length. Only
        // frames the protocol counts as progress reset it.
        let ours = self.protocol.is_progress(&self.core, &frame);
        if self.core.phase == Phase::InTurn && ours {
            self.core.deadline = deadline_after(self.core.limits.turn_idle);
        }
        self.protocol.on_frame(&mut self.core, frame).await
    }
}

/// A failure plus what the vendor itself said on stderr, which usually names
/// the real cause (an unknown session ID, an expired login).
pub(super) fn with_stderr(error: DriverError, engine: Engine, tail: &[u8]) -> String {
    // Failures the driver itself caused say nothing about the vendor.
    let DriverError::Vendor(error) = error else {
        return error.to_string();
    };
    let mut end = &tail[tail.len().saturating_sub(1024)..];
    // Cut mid-stream with no whole line left: the text starts mid-line, and
    // says so with the cut mark, which key mode's mask treats as a cut.
    let mut mid_line = false;
    if end.len() < tail.len() {
        // Cut mid-stream: start at the next whole line.
        match end.iter().position(|byte| *byte == b'\n') {
            Some(newline) => end = &end[newline + 1..],
            None => mid_line = true,
        }
    }
    let text = String::from_utf8_lossy(end);
    let text = text.trim();
    if text.is_empty() {
        error
    } else if mid_line {
        format!("{error}\n{engine} stderr: {CUT_MARK}{text}")
    } else {
        format!("{error}\n{engine} stderr: {text}")
    }
}
/// What `/effort` alone says where the vendor reported no levels: the level
/// Octet `set` (else the vendor's default), and the levels `engine` lists.
fn effort_summary(engine: Engine, set: Option<&str>) -> String {
    let levels = match engine.provider().efforts {
        [] => "the levels your model offers".to_owned(),
        levels => levels.join(", "),
    };
    format!(
        "Reasoning effort: {}. Use /effort <level> ({levels}) or /effort default.",
        set.unwrap_or("vendor default")
    )
}
/// What Octet says once the reasoning effort is `effort` (`None`: the
/// vendor's default), from the next turn when one is `running`.
pub(super) fn effort_notice(effort: Option<&str>, running: bool) -> String {
    let shown = effort.unwrap_or("vendor default");
    let when = if running {
        "from the next turn"
    } else {
        "from now on"
    };
    format!("Reasoning effort: {shown} ({when})")
}

/// `limit` as a person reads it: milliseconds below a second.
pub(super) fn seconds(limit: Duration) -> String {
    match limit.as_secs() {
        0 => format!("{} ms", limit.as_millis()),
        1 => "1 second".into(),
        n => format!("{n} seconds"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_scratch_folder_goes_with_what_is_in_it() {
        let temp = octet_testkit::TempDir::new("octet-scratch-guard");
        let folder = temp.path().join("scratch");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("file"), "x").unwrap();
        drop(Scratch(Some(folder.clone())));
        assert!(!folder.exists());
        // Nothing to remove, or already gone: no panic.
        drop(Scratch(None));
        drop(Scratch(Some(folder)));
    }
    #[test]
    fn an_unverified_shutdown_keeps_the_vendor_error() {
        let vendor: Result<(), DriverError> = Err("Vendor disconnected".into());
        let error = finish(vendor, false, Engine::CODEX, b"login expired\n").unwrap_err();
        assert_eq!(
            error,
            "Vendor disconnected\ncodex stderr: login expired\n\
             Could not verify all vendor children stopped"
        );
        assert_eq!(
            finish(Ok(()), false, Engine::CODEX, b"").unwrap_err(),
            "Could not verify all vendor children stopped"
        );
        assert_eq!(finish(Ok(()), true, Engine::CODEX, b""), Ok(()));
    }
    #[test]
    fn stderr_is_attached_only_to_vendor_failures_and_starts_on_a_line() {
        let vendor = || DriverError::from("Vendor disconnected.");
        assert_eq!(
            with_stderr(vendor(), Engine::CLAUDE, b"reason\n"),
            "Vendor disconnected.\nclaude stderr: reason"
        );
        assert_eq!(
            with_stderr(vendor(), Engine::CLAUDE, b" \n"),
            "Vendor disconnected."
        );
        for (local, text) in [
            (DriverError::Cancelled, "Connection cancelled"),
            (
                DriverError::ConsumerOverloaded,
                "Output consumer overloaded; session stopped",
            ),
            (
                DriverError::TurnItemLimit,
                "Turn item limit reached; session stopped",
            ),
        ] {
            assert_eq!(
                with_stderr(local, Engine::CODEX, b"unrelated log line\n"),
                text
            );
        }
        let mut long = vec![b'a'; 1500];
        long.extend_from_slice("\nlast line é\n".as_bytes());
        let text = with_stderr("x".into(), Engine::CODEX, &long);
        assert!(text.ends_with("codex stderr: last line é"), "{text}");
    }
    #[test]
    fn key_mode_removes_every_variable_prepare_names_from_the_child() {
        use crate::auth::{StoreKind, check_key, settings, store};
        use crate::live::claude_vars::{CREDENTIAL_VARS, ROUTING_VARS, TOKEN_VAR};
        const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
        // Key mode on a file store in a temporary data folder: no keychain.
        let data = octet_testkit::TempDir::new("octet-driver-child-env");
        std::fs::create_dir_all(data.path()).unwrap();
        let mut stored = settings::Settings::default();
        stored.key_store = Some(StoreKind::File);
        settings::save(data.path(), &stored).unwrap();
        store::open(StoreKind::File, data.path())
            .write(&check_key(KEY).unwrap())
            .unwrap();
        let mut config = Config::new(Engine::CLAUDE, "claude", "/w");
        config.auth = Auth::Key;
        config.data_dir = Some(data.path().to_path_buf());
        // What the driver does: `prepare`, then the child from what it left.
        let prepared = prepare(&config).unwrap();
        let wanted = prepared.env_remove.clone();
        let command = child_process(&config, Vec::new(), prepared.env, prepared.env_remove);
        for name in CREDENTIAL_VARS.into_iter().chain(ROUTING_VARS) {
            assert!(wanted.contains(&OsString::from(name)), "{name}");
            assert!(
                command.env_remove.contains(&OsString::from(name)),
                "{name} is inherited by the child"
            );
        }
        for name in &wanted {
            assert!(command.env_remove.contains(name), "{name:?}");
        }
        // The token is set, as the stored key.
        assert!(
            command
                .env
                .iter()
                .any(|(name, value)| name == TOKEN_VAR && value == KEY),
            "the child gets the token"
        );
        // Subscription mode removes nothing and sets nothing.
        let config = Config::new(Engine::CLAUDE, "claude", "/w");
        let command = child_process(&config, Vec::new(), Vec::new(), Vec::new());
        assert!(command.env_remove.is_empty());
        assert!(command.env.iter().all(|(name, _)| name != TOKEN_VAR));
    }
    #[test]
    fn a_stderr_tail_cut_mid_key_is_masked() {
        use crate::live::redact::Redactor;
        const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
        let mask = Redactor::new(&crate::auth::check_key(KEY).unwrap());
        // No newline in the last 1024 bytes: the cut lands inside the key,
        // at every position.
        for kept in 1..KEY.len() {
            let mut tail = vec![b'a'; 1500];
            tail.extend_from_slice(KEY.as_bytes());
            tail.extend(std::iter::repeat_n(b'z', 1024 - kept));
            let text = with_stderr("x".into(), Engine::CLAUDE, &tail);
            assert!(
                text.starts_with(&format!("x\nclaude stderr: {CUT_MARK}")),
                "{kept}"
            );
            let shown = mask.line(&text);
            let hidden = &KEY[10..KEY.len() - 4];
            // No 6 characters of what the redacted form hides show.
            let leaks =
                (0..=hidden.len() - 6).any(|start| shown.contains(&hidden[start..start + 6]));
            assert!(!leaks, "{kept} kept");
        }
        // A cut that finds a whole line keeps no mark.
        let mut tail = vec![b'a'; 1500];
        tail.extend_from_slice(b"\nlast\n");
        assert_eq!(
            with_stderr("x".into(), Engine::CLAUDE, &tail),
            "x\nclaude stderr: last"
        );
    }
    #[test]
    fn seconds_read_naturally() {
        assert_eq!(seconds(Duration::from_millis(400)), "400 ms");
        assert_eq!(seconds(Duration::from_secs(600)), "600 seconds");
    }
}
