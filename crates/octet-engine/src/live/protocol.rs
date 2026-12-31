//! What every vendor connection shares (`Core`), and what each vendor
//! supplies (`Protocol`). The driver loop in `driver.rs` joins the two; a new
//! vendor implements `Protocol` in its own file and adds a provider row.
use super::{
    ApprovalSummary, Command, Config, DriverError, EVENT_BYTES, Event, FINAL_WAIT, ImageAttachment,
    Limits, Mode, Outcome, ToolPhase, activity::one_line, deadline_after, emit, mode::confirm_mode,
    redact::Redactor,
};
use crate::auth::Secret;
use octet_proc::Process;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    future::Future,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

/// Where a vendor connection is. The stages are ordered: a later stage
/// implies every earlier one, so readiness is a comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    /// The process is up; the handshake is unanswered.
    Starting,
    /// The handshake is answered but the session is not open (Codex).
    Handshaken,
    /// Ready, with no turn running.
    Idle,
    /// A turn is running.
    InTurn,
    /// A cancel was sent; waiting for the turn's end.
    Interrupting,
}
impl Phase {
    /// The session is open.
    pub(crate) fn is_ready(self) -> bool {
        self >= Phase::Idle
    }
    /// A turn is running, possibly being cancelled.
    pub(crate) fn is_running(self) -> bool {
        matches!(self, Phase::InTurn | Phase::Interrupting)
    }
    /// The connect/turn silence watchdog applies (it is also paused while
    /// an approval waits).
    pub(crate) fn watchdog_applies(self) -> bool {
        self != Phase::Idle
    }
}

/// What Octet says once a compaction turn completes.
pub(super) const COMPACTED: &str = "Context compacted";

/// The most approvals waiting on the user at once; more are denied.
pub(super) const MAX_PENDING_APPROVALS: usize = 8;

/// The most declined tool calls remembered in one turn.
const MAX_DECLINED: usize = 1024;

/// A vendor approval shown to the user, denied when its deadline passes.
pub(super) struct Pending {
    pub(super) wire: Value,
    pub(super) deadline: Instant,
}

/// Key mode's part of a session: the mask on everything it says, and the
/// hint naming the sign-in, given once.
struct KeyMode {
    redactor: Redactor,
    /// Taken when given.
    hint: Option<String>,
}

impl KeyMode {
    /// `event`, masked, after any streamed text held back, with the hint
    /// after the session's first error or before its first failed turn's
    /// end, whichever comes first.
    fn events(&mut self, event: Event) -> Vec<Event> {
        let failed = matches!(
            event,
            Event::Finished {
                outcome: Outcome::Failed
            }
        );
        let error = matches!(event, Event::Error(_));
        let mut events = self.redactor.event(event);
        if (failed || error)
            && let Some(hint) = self.hint.take()
        {
            let at = events.len() - usize::from(failed);
            events.insert(at, Event::Notice(hint));
        }
        events
    }

    /// What the session's end owes the interface: the streamed text held
    /// back, then the hint when the session `failed` without giving it.
    fn ending(&mut self, failed: bool) -> Vec<Event> {
        let held = self.redactor.flush();
        let hint = if failed { self.hint.take() } else { None };
        (!held.is_empty())
            .then_some(Event::Text(held))
            .into_iter()
            .chain(hint.map(Event::Notice))
            .collect()
    }
}

/// Sends the session's last `events` in order, as the final error is sent
/// after them: each waits for room in the queue as long as that does.
async fn deliver(tx: &mpsc::Sender<Event>, events: Vec<Event>) {
    for event in events {
        // A queue still full after the wait has a stalled reader: stop.
        if !matches!(timeout(FINAL_WAIT, tx.send(event)).await, Ok(Ok(()))) {
            return;
        }
    }
}

/// One vendor connection's shared state and the operations every protocol
/// uses on it.
pub(crate) struct Core {
    pub(super) config: Config,
    pub(super) limits: Limits,
    pub(super) process: Process,
    /// The interface's queue. Events go out through [`Core::emit`], which
    /// masks the key in key mode, never straight onto this.
    pub(super) tx: mpsc::Sender<Event>,
    pub(super) phase: Phase,
    pub(super) session: String,
    pub(super) mode: Mode,
    /// Connect deadline, then the turn's silence watchdog.
    pub(super) deadline: Instant,
    pub(super) pending: HashMap<u64, Pending>,
    /// The running turn is a compaction: its completion is announced, as
    /// vendors compact without a word.
    pub(super) compacting: bool,
    /// An approval of this turn was rejected, by the user or by Octet.
    pub(super) rejected: bool,
    /// The protocol's approval reply, for approvals denied here. `Core`
    /// keeps the protocol's functions as pointers rather than being generic
    /// over it, so the driver, `Core` and every protocol share one
    /// non-generic type.
    answer: fn(&Value, bool) -> Value,
    /// The protocol's deny with a reason, where the vendor takes one.
    deny: fn(&Value, &str) -> Value,
    /// The tool calls whose requests were declined this turn, by ID: none of
    /// them counts as run, however the vendor ends it. A lock, because
    /// requests are declined, and events go out, through `&self`.
    declined: Mutex<HashSet<String>>,
    /// The tool calls that ran, for [`super::Handle::tools_ran`].
    tools_ran: Arc<AtomicU64>,
    /// A mode that asks takes a new connection, for
    /// [`super::Handle::mode_needs_reconnect`].
    pub(super) asks_anew: Arc<AtomicBool>,
    /// Set in key mode: every event passes through it on its way out. A
    /// lock, because events go out through `&self`.
    key_mode: Option<Mutex<KeyMode>>,
}

impl Core {
    pub(super) fn new<P: Protocol>(
        config: Config,
        limits: Limits,
        process: Process,
        tx: mpsc::Sender<Event>,
        (tools_ran, asks_anew): (Arc<AtomicU64>, Arc<AtomicBool>),
    ) -> Self {
        Self {
            mode: config.mode,
            config,
            limits,
            process,
            tx,
            phase: Phase::Starting,
            session: String::new(),
            deadline: deadline_after(limits.connect),
            pending: HashMap::new(),
            compacting: false,
            rejected: false,
            answer: P::answer,
            deny: P::deny,
            declined: Mutex::default(),
            tools_ran,
            asks_anew,
            key_mode: None,
        }
    }

    /// Hides `key` in everything the session says from now on, and gives
    /// `hint`, when there is one, once something fails.
    pub(super) fn hide_key(&mut self, key: &Secret, hint: Option<String>) {
        self.key_mode = Some(Mutex::new(KeyMode {
            redactor: Redactor::new(key),
            hint,
        }));
    }

    /// The session is ending: the streamed text held back in case it began
    /// the key goes out, and the hint, when the session `failed` without it.
    pub(super) async fn end_key_mode(&self, failed: bool) {
        let Some(key_mode) = &self.key_mode else {
            return;
        };
        let events = key_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ending(failed);
        deliver(&self.tx, events).await;
    }

    /// Notes that the vendor request `wire` was declined, so the call it
    /// names (if it names one) does not count as run.
    pub(super) fn note_declined(&self, wire: &Value) {
        // Claude's, ACP's and Codex's name for it.
        let call = [
            "/request/tool_use_id",
            "/params/toolCall/toolCallId",
            "/params/itemId",
            "/params/callId",
        ]
        .iter()
        .find_map(|pointer| wire.pointer(pointer)?.as_str());
        if let Some(call) = call {
            self.note_declined_call(call);
        }
    }

    /// Notes that the tool call `id` was declined.
    pub(super) fn note_declined_call(&self, id: &str) {
        let mut declined = self.declined.lock().unwrap_or_else(PoisonError::into_inner);
        if declined.len() < MAX_DECLINED {
            declined.insert(one_line(id));
        }
    }

    /// The tool call `id` finished: it is counted as run unless it was declined.
    pub(super) fn tool_finished(&self, id: &str) {
        let declined = self.declined.lock().unwrap_or_else(PoisonError::into_inner);
        if !declined.contains(&one_line(id)) {
            self.tools_ran.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Sends `event` to the interface; in key mode, masked.
    pub(super) fn emit(&self, event: Event) -> Result<(), DriverError> {
        if let Event::Tool(call) = &event
            && call.phase != ToolPhase::Running
        {
            self.tool_finished(&call.id);
        }
        let Some(key_mode) = &self.key_mode else {
            return emit(&self.tx, event);
        };
        let events = key_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .events(event);
        events
            .into_iter()
            .try_for_each(|event| emit(&self.tx, event))
    }

    pub(super) async fn send(&self, value: Value) -> Result<(), DriverError> {
        timeout(Duration::from_secs(3), self.process.sender().send(&value))
            .await
            .map_err(|_| DriverError::from("Vendor stdin is unresponsive"))?
            .map_err(|e| DriverError::from(e.to_string()))
    }

    /// The wire reply allowing a vendor approval, or the user denying it.
    pub(super) fn answer(&self, wire: &Value, allow: bool) -> Value {
        if allow {
            (self.answer)(wire, true)
        } else {
            self.deny(wire, "The user denied this request")
        }
    }

    /// The wire reply denying a vendor approval, saying why where the vendor
    /// passes a reason on to the model. It also records the call the request
    /// names as declined, so it does not count as run: build a deny only to
    /// send it.
    pub(super) fn deny(&self, wire: &Value, reason: &str) -> Value {
        self.note_declined(wire);
        (self.deny)(wire, reason)
    }

    /// Restarts the silence watchdog once no approval is waiting on the user.
    pub(super) fn resume_watchdog(&mut self) {
        if self.pending.is_empty() && self.phase == Phase::InTurn {
            self.deadline = deadline_after(self.limits.turn_idle);
        }
    }

    /// Shows a vendor approval to the user, or denies it when it is too large
    /// to show completely or too many are already waiting.
    pub(super) async fn queue_approval(
        &mut self,
        wire: Value,
        detail: String,
        summary: ApprovalSummary,
    ) -> Result<(), DriverError> {
        let refusal = if detail.len() > EVENT_BYTES {
            Some((
                "Oversized approval denied: cannot show the complete request".to_owned(),
                "Too large to show the user; denied",
            ))
        } else if self.pending.len() >= MAX_PENDING_APPROVALS {
            Some((
                format!("Too many approvals are waiting ({MAX_PENDING_APPROVALS}); denied another"),
                "Too many approvals are waiting; denied",
            ))
        } else {
            None
        };
        if let Some((notice, reason)) = refusal {
            self.rejected = true;
            self.send(self.deny(&wire, reason)).await?;
            return self.emit(Event::Notice(notice));
        }
        // Numbered for the whole process, not this connection: vendors
        // number their own wire requests.
        let id = super::next_approval_id();
        self.emit(Event::Approval {
            id,
            detail,
            summary,
        })?;
        let deadline = deadline_after(self.config.approval_timeout);
        self.pending.insert(id, Pending { wire, deadline });
        Ok(())
    }

    pub(super) async fn deny_all_pending(&mut self) -> Result<(), DriverError> {
        for (id, pending) in std::mem::take(&mut self.pending) {
            self.send(self.deny(&pending.wire, "The turn was cancelled; denied"))
                .await?;
            self.emit(Event::ApprovalClosed(id))?;
        }
        Ok(())
    }

    /// The turn ended: its approvals no longer apply.
    pub(super) fn close_all_pending(&mut self) -> Result<(), DriverError> {
        for id in std::mem::take(&mut self.pending).into_keys() {
            self.emit(Event::ApprovalClosed(id))?;
        }
        Ok(())
    }

    /// Opens a turn the vendor started without a prompt, saying why in
    /// `notice`.
    pub(super) fn begin_vendor_turn(&mut self, notice: &str) -> Result<(), DriverError> {
        self.phase = Phase::InTurn;
        self.compacting = false;
        self.rejected = false;
        self.deadline = deadline_after(self.limits.turn_idle);
        self.emit(Event::Notice(notice.into()))?;
        self.emit(Event::Started)
    }

    /// Ends the running turn: the session is idle again, its approvals are
    /// closed, and `error` (if any) is reported before the outcome.
    pub(super) fn finish_turn(
        &mut self,
        outcome: Outcome,
        error: Option<String>,
    ) -> Result<(), DriverError> {
        self.phase = Phase::Idle;
        self.declined
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.close_all_pending()?;
        if let Some(error) = error {
            self.emit(Event::Error(error))?;
        }
        if std::mem::take(&mut self.compacting) && outcome == Outcome::Completed {
            self.emit(Event::Notice(COMPACTED.into()))?;
        }
        self.emit(Event::Finished { outcome })
    }

    /// Takes the mode the vendor reports at connect (noting a mismatch) and
    /// tells the interface.
    pub(super) fn adopt_mode(
        &mut self,
        reported: Option<(Option<Mode>, String)>,
    ) -> Result<(), DriverError> {
        let title = self.config.engine.title();
        self.mode = confirm_mode(self, title, self.mode, reported)?;
        self.emit(Event::ModeChanged(self.mode))
    }
}

/// One vendor's wire protocol. The driver owns the loop, timers and
/// approvals; a protocol turns commands into frames and frames into events.
pub(crate) trait Protocol: Default + Send {
    /// The vendor CLI's arguments.
    fn launch_args(config: &Config) -> Vec<OsString>;
    /// Handed what `prepare` checked, once, before `initialize`.
    fn prepared(&mut self, _workspace: Option<String>) {}
    /// Starts the handshake.
    fn initialize(
        &mut self,
        core: &mut Core,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Sends the user's prompt and its images; the turn has already started.
    fn send_prompt(
        &mut self,
        core: &mut Core,
        text: &str,
        images: &[ImageAttachment],
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Runs the skill `name` with `args`, after `context` when there is
    /// one; the turn has already started.
    fn send_skill(
        &mut self,
        core: &mut Core,
        name: &str,
        path: Option<&Path>,
        args: &str,
        context: Option<&str>,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Asks the vendor to compact its context; the turn has already started.
    fn compact(&mut self, core: &mut Core) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Asks the vendor to stop the running turn.
    fn interrupt(
        &mut self,
        core: &mut Core,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Switches to `target`, which differs from the current mode and is not
    /// full access; the driver has checked both.
    fn set_mode(
        &mut self,
        core: &mut Core,
        target: Mode,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// Handles one frame from the vendor.
    fn on_frame(
        &mut self,
        core: &mut Core,
        frame: Value,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
    /// The reply allowing or denying the approval request `wire`.
    fn answer(wire: &Value, allow: bool) -> Value;
    /// Whether `answer` cannot allow `wire` and refuses it instead (it
    /// offers no way to allow once); the driver then says so.
    fn allow_withheld(_wire: &Value) -> bool {
        false
    }
    /// The reply denying `wire` because of `reason`. A vendor that passes a
    /// reason on to the model overrides this; the default is a plain deny.
    fn deny(wire: &Value, _reason: &str) -> Value {
        Self::answer(wire, false)
    }
    /// Whether `frame` shows the turn is alive, resetting its silence
    /// watchdog.
    fn is_progress(&self, _core: &Core, _frame: &Value) -> bool {
        true
    }
    /// A mode change is waiting for the vendor to confirm it. The driver
    /// then refuses another switch and, for a provider whose mode applies
    /// from the next turn, holds a turn sent while idle until this is false,
    /// so the turn runs under the mode the header shows.
    fn mode_change_pending(&self) -> bool {
        false
    }
    /// Whether the last mode switch was reported unconfirmed (its
    /// confirmation window passed) since it was sent; reading it clears it.
    /// A turn held behind that switch is then not sent: the vendor may
    /// already apply the new mode while the header shows the old one.
    fn take_switch_timed_out(&mut self) -> bool {
        false
    }
    /// A turn sent while a mode change is pending waits for it although the
    /// provider's switch reaches a running turn: the vendor answers requests
    /// in no fixed order.
    fn holds_turn_for_switch(&self) -> bool {
        false
    }
    /// A switch that timed out is still unanswered, so the mode the vendor
    /// runs is unknown: the target of the latest such switch. For a
    /// provider whose mode applies from the next turn, the driver refuses
    /// every turn until the vendor answers.
    fn mode_unsettled(&self) -> Option<Mode> {
        None
    }
    /// Whether `command`, a turn the session could start now, must wait
    /// before it is sent, starting what it waits for: for opencode, a slash
    /// command whose definitions Octet is still reading. `Some` names what
    /// it waits for, for the notice; the driver holds the command, and the
    /// session goes on, until [`Protocol::waiting`] is false.
    fn must_wait(&mut self, _core: &Core, _command: &Command) -> Option<String> {
        None
    }
    /// Whether what a command held by [`Protocol::must_wait`] waits for is
    /// still under way.
    fn waiting(&mut self) -> bool {
        false
    }
    /// Resolves once what a held command waits for is done; never while
    /// nothing is under way. Dropping it loses nothing.
    fn wait_over(&mut self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
    /// The protocol's own timer, if one is armed.
    fn deadline(&self) -> Option<Instant> {
        None
    }
    /// Runs when the loop wakes for a timer; checks its own deadline.
    fn on_deadline(
        &mut self,
        _core: &mut Core,
    ) -> impl Future<Output = Result<(), DriverError>> + Send {
        async { Ok(()) }
    }
    /// A turn is starting: clears per-turn protocol state.
    fn turn_started(&mut self) {}
    /// The session is ending, for whatever reason, and the vendor process
    /// is about to be stopped: the last chance to clean up after it.
    fn stopping(&mut self, _core: &mut Core) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    /// Sets the reasoning effort (`None`: the vendor's default) on a
    /// provider that takes it live. `Ok(false)` means the protocol has no
    /// request for it: the driver records the level for the next turn and
    /// says so.
    fn set_effort(
        &mut self,
        _core: &mut Core,
        _effort: Option<String>,
    ) -> impl Future<Output = Result<bool, DriverError>> + Send {
        async { Ok(false) }
    }
    /// What `/effort` alone says, from the levels the vendor reported for
    /// the current model; `set` is the level Octet asked for. `None` leaves
    /// it to the driver, from what the provider lists.
    fn effort_summary(&self, _set: Option<&str>) -> Option<String> {
        None
    }
    /// Adds `text` to the running turn. `Ok(false)` means the protocol cannot
    /// steer; the driver says so.
    fn steer(
        &mut self,
        _core: &mut Core,
        _text: &str,
    ) -> impl Future<Output = Result<bool, DriverError>> + Send {
        async { Ok(false) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::claude::key_hint;
    #[test]
    fn the_shared_core_names_no_vendor() {
        let source = include_str!("protocol.rs");
        let code = &source[..source.find("#[cfg(test)]").unwrap()];
        for vendor in ["claude", "codex", "opencode", "antigravity", "acp"] {
            assert!(!code.contains(&format!("{vendor}::")), "{vendor}");
        }
    }
    #[tokio::test]
    async fn the_last_key_mode_events_wait_for_room_in_order() {
        let key =
            crate::auth::check_key("sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz").unwrap();
        let mut mode = KeyMode {
            redactor: Redactor::new(&key),
            hint: Some(key_hint(&key)),
        };
        assert!(mode.events(Event::Text("sk-ant".into())).is_empty());
        let ending = mode.ending(true);
        // The queue is full when the session ends.
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Event::Started).unwrap();
        let sender = tokio::spawn(async move {
            deliver(&tx, ending).await;
            tx.send(Event::Error("final".into())).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(format!("{:?}", rx.recv().await.unwrap()));
        }
        sender.await.unwrap();
        assert_eq!(seen[0], "Started");
        assert_eq!(seen[1], "Text(\"sk-ant\")");
        assert!(
            seen[2].starts_with("Notice(\"Signed in to Claude"),
            "{seen:?}"
        );
        assert_eq!(seen[3], "Error(\"final\")");
    }
    #[test]
    fn the_key_hint_comes_once_after_an_error_or_before_a_failed_end() {
        let key =
            crate::auth::check_key("sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz").unwrap();
        let key_mode = || KeyMode {
            redactor: Redactor::new(&key),
            hint: Some(key_hint(&key)),
        };
        let failed = || Event::Finished {
            outcome: Outcome::Failed,
        };
        let hint = |events: &[Event]| -> Vec<bool> {
            events
                .iter()
                .map(|event| matches!(event, Event::Notice(text) if text.contains("sk-ant-usr…wxyz")))
                .collect()
        };
        // A failed end with no error: the hint comes before it, once.
        let mut mode = key_mode();
        assert_eq!(hint(&mode.events(Event::Text("ok".into()))), [false]);
        assert_eq!(hint(&mode.events(failed())), [true, false]);
        assert_eq!(hint(&mode.events(Event::Error("again".into()))), [false]);
        assert_eq!(hint(&mode.events(failed())), [false]);
        // An error: the hint follows it, and the turn's end has none.
        let mut mode = key_mode();
        assert_eq!(hint(&mode.events(Event::Error("x".into()))), [false, true]);
        assert_eq!(hint(&mode.events(failed())), [false]);
        // A held-back start of the key comes out before the hint.
        let mut mode = key_mode();
        assert!(mode.events(Event::Text("sk-ant".into())).is_empty());
        let events = mode.events(failed());
        assert!(matches!(&events[0], Event::Text(text) if text == "sk-ant"));
        assert_eq!(hint(&events), [false, true, false]);
        // A key inherited in subscription mode is masked, with no hint.
        let mut mode = KeyMode {
            redactor: Redactor::new(&key),
            hint: None,
        };
        let events = mode.events(Event::Error(key.expose().to_owned()));
        assert!(matches!(&events[..], [Event::Error(text)] if text == "sk-ant-usr…wxyz"));
        assert!(mode.ending(true).is_empty());
    }
    #[test]
    fn phase_answers_readiness_and_running_questions() {
        use Phase::*;
        for (phase, ready, running, interrupting) in [
            (Starting, false, false, false),
            (Handshaken, false, false, false),
            (Idle, true, false, false),
            (InTurn, true, true, false),
            (Interrupting, true, true, true),
        ] {
            assert_eq!(phase.is_ready(), ready, "{phase:?}");
            assert_eq!(phase.is_running(), running, "{phase:?}");
            assert_eq!(phase == Interrupting, interrupting, "{phase:?}");
            assert_eq!(phase.watchdog_applies(), phase != Idle, "{phase:?}");
        }
    }
}
