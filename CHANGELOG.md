# Changelog

All notable changes to Octet are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [0.1.0] - Unreleased

The first public preview: a native Rust terminal workspace for the official
Claude Code and Codex CLIs.

### Added

- Claude can sign in with your own Anthropic key instead of the subscription,
  chosen per session. `octet auth` stores the key (`set-key`, `clear-key`,
  `set-workspace`), sets the default (`use key|subscription`) and shows it
  (`status`). `--auth key|subscription` picks it for one `--engine claude` run,
  `/auth` shows or switches it in the interface, and a fleet profile's `auth:`
  fixes it when a run starts. The key lives in the OS keychain (an owner-only
  file only where there is no keychain service), is masked in everything a
  session journals or sends and in a panic's message, and is handed only to the `claude` process. A key
  that fails never falls back to the subscription; a live test checks that.
  Usage is billed to the key's account. See `docs/tui.md`.
  - A keychain that does not answer within 10 seconds (locked, waiting on an
    unlock prompt) is an error, not a session that hangs on "connecting".
  - A resumed session keeps its journaled sign-in however many newer journals
    there are; a session no journal records starts on the default with a
    notice naming it.
  - In the interface, unreadable settings never mean the subscription: a
    switch to Claude from another provider is refused, and Claude's model
    list is not fetched, with a note naming the settings file.
  - The models list is cached per sign-in.
  - Existing fleet workflows with a Claude profile ask for trust once more
    after upgrading, because the recorded sign-in is now part of what is
    trusted. This is intended. Only those re-prompt: a workflow with no
    Claude profile keeps its trust.
- `octet fleet` runs a multi-step workflow across providers on a git work tree,
  headless: research ⇄ research review → plan ⇄ plan review → implement → test
  → final review, looping back after each rejection until the final reviewer
  approves. Each step picks its provider (Claude, Codex, opencode or
  Antigravity), model, effort and permission mode. Rust, not a model, decides
  when coding may start and whether the run may finish, and the tests are run
  by Octet itself. A run survives a pause, Ctrl+C, a crash or a reboot
  (`octet fleet resume ID`), owns its work tree and the processes it started,
  and pauses for a decision when a loop stalls or hits its round cap. See
  `docs/fleet/README.md`. No terminal UI view yet.
- The phone reaches your Mac through a relay, end to end encrypted (Noise), with
  no Tailscale and no account. Pairing is one command: `octet pair` starts the
  hub if needed, shows a QR code, and asks at the Mac to confirm the phone by a
  six-digit code both screens show. A phone is a key pair, and `octet hub
  revoke NAME` removes it; a Mac is known by its channel id. `octet-relay` is
  the relay, with a `Dockerfile.relay` and a deploy guide (`docs/relay.md`).
  The default relay is not deployed yet, so for now a hub names its own relay
  in `hub.json`. A phone paired before this pairs again.
- A Live Activity for the phone app, in the Dynamic Island and on the Lock
  Screen (iOS 17.2 or later; the app still runs on iOS 16.4). It shows whether
  a session runs, waits for approval or is done, and for how long, with the
  waiting approval's session name and command. The app keeps those in the
  phone's App Group only (at most 64, privacy-sensitive, cleared on unpair).
  - **One activity, two drivers.** While the app is open (on any screen), the
    app drives the activity itself, at most once a second. While it isn't, one
    Mac's hub starts, updates and ends it through APNs, signed with your own
    `.p8` key named in `hub.json` (`apns: {team_id, key_id, key_path,
    sandbox}`). The key must be `0600` and yours, or APNs stays off with one
    log line. The pushes are content-free: the state, the hub's session id,
    its host, two times and a count. Each is stale 15 minutes on, and a stale
    activity shows dimmed, marked **Stale**.
  - **One Mac drives it.** The phone gives its ActivityKit tokens
    (`register_activity`) to one Mac, the one of the lead session when the app
    was last in front, and tells the others `clear_activity`. While you are
    away the Island follows that Mac, and the others still send
    notifications. A Mac that missed its `clear_activity` is told again on its
    next connection and each time you come back to the app. A registration
    refused for now is tried once more 5 seconds later. Each token is 1 to
    1024 lowercase hex digits (iOS 26.5 issues 256); the app and the hub
    refuse any other.
  - **The background.** A new activity's token that comes while the app is in
    the background is handed over on a short connection whose hello says
    `background: true`. When activities appear together, only the ones seen
    earlier are ended, so one always stays.
  - **Deny and Allow.** **Deny** on the Island answers no on the Mac that owns
    the approval, from the background too, over such a connection: the button
    waits up to 9 s for the app's ack, and the app holds iOS background time
    for the send (and for a token's hand-over) up to 10 s. **Allow**
    opens `octet://approve/...`, the approval's session, behind Face ID and
    the arm; a forged or stale link opens the Inbox.
  - **Settings › Live Activity** (on by default) turns it all off, and follows
    the phone's own setting.
  - **Tests.** The contract test checks one content-free start, then an update
    to the handed-over token and no end, at a local stand-in for APNs.
  - **Known limits:**
    - An approval that starts the activity while you are away brings two
      alerts, the push's and the activity's.
    - The hand-over and a background Deny need iOS to give the app background
      time, and an unlocked phone, since the Macs' device tokens are readable
      only while unlocked.
    - On a locked phone, the Mac can neither update nor end the activity it
      started until you unlock and open the app. The activity shows as stale
      after 15 minutes, and a Deny waits for the unlock.
    - No second activity starts for up to 8 hours while the first awaits its
      token. Opening the app with nothing to take over lifts that hold.
    - A token counts as live for 12 hours from its first registration.
    - The Swift is parsed and type-checked against the Mac Catalyst SDK only.
      It is unverified until the first device build.
- The phone app pairs with up to 4 Macs. Each pairing keeps its token in its
  own keychain entry, the one pairing of an earlier version moves over on
  first launch, and every Mac stays connected while the app is open. The
  Inbox and the drawer show every Mac's sessions together, each named by its
  Mac ("2 Macs · 1 online"), a Mac that can't be reached greys only its own
  sessions, and every command goes to the Mac that owns its session, even when
  two Macs report the same session id. **Settings › Machines** lists each Mac
  with its host and state, renames it (1 to 40 characters) and unpairs it
  alone ("Unpair <name>? Its sessions leave this phone."; a screen showing
  its session goes back to the Inbox), and **+ Pair another machine** adds
  one, up to 4. A push now names its Mac in `data.mac`, the host of the hub's
  published address (lowercased, and only when it is a plain DNS name; never
  in the title or body), and a tap opens that Mac's session, or the Inbox for
  a host no pairing has, no host with several Macs, or a session that ended.
  A Mac unpaired while it can't be reached keeps pushing until `octet hub
  revoke <device>` on it, as the phone's push token is shared with the other
  Macs. The contract test runs two real hubs at once.
- Changes and commits on the phone. A session's Changes screen lists what its
  workspace changed since the last commit (at most 500 files), opens a listed
  file's diff (at most 64 KiB or 2,000 lines), and shows the last test run and
  the branch. **Commit** sends a message you edit, prefilled from the
  session's first prompt, after Face ID every time: the hub runs `git add -A`
  and `git commit -F -` limited to the workspace, with the repository's hooks,
  and the app toasts the short hash and the branch. The hub refuses a commit
  while a turn runs or an approval waits, during a merge, rebase, cherry-pick
  or revert, and when nothing changed, and audits it as `commit` with the
  phone's name, never the message. Only paths from the hub's own last listing
  can be diffed, and git runs with no `GIT_*` from the hub's environment, no
  fsmonitor, and no external diff or textconv program. The phone can't push,
  open a pull request or commit part of the changes: **Open PR on the desk**
  shows `gh pr create` to run at the Mac. The contract test covers `changes`,
  `diff` and `commit` on a temp git repository.
- Safe desk commands, usage, error pushes and questions on the phone. The
  slash menu runs `/new` (after a confirm), `/session`, `/export` and `/help`
  through one `command` request that names the command and takes no argument:
  the desk runs its own handler and answers with its own words, `/new` is
  refused while a turn runs or the desk has a draft, and `/export` writes only
  to the desk's default path and is refused during a turn. A Usage screen
  shows the session's engine, latest usage line, turns and journal, and every
  session's usage today. The hub pushes `Session error` for an error in a
  session's journal (ranked after an approval and before a finished turn,
  within the same limits), and each phone chooses its kinds: approvals,
  errors and finished turns, with approvals and errors on for a new pairing
  and all three kept for a phone paired before. A session whose last turn
  ended on a question shows in the Inbox's Needs you with Reply, until you
  send it something or start afresh.
- Push for the phone app, and a hub that keeps itself running: the hub tells a
  phone that is not looking at the app when an approval is waiting or a turn
  finished, through Expo's push service. The message is only `Octet` and
  `Approval waiting` or `Turn finished` plus an opaque session id, sent with
  `curl` (the token never in a command line or a log) to phones that turned it
  on and have no open connection, at most six a minute each; a tap opens that
  session. The app pings the hub to notice a dead link and reconnects at once
  on returning to the foreground. `octet hub install` and `octet hub uninstall`
  run the hub as a launchd agent (macOS) or a systemd user unit (Linux). The
  contract test (`ping`, `register_push` and the push itself) now runs in CI,
  and `apps/mobile/README.md` has the push setup and a device-pass checklist.
- A phone hub and a bridge in every terminal interface: `octet hub` serves
  your running sessions to a phone app through the relay (it listens on no
  port), with transcripts, prompts, approvals, mode and model changes, recent
  sessions and starting or ending a session. Each interface shares its session
  through a private socket in `run/`; only a phone whose key the hub stored can
  connect, every remote action is audited, and full access needs a typed
  confirmation.
- A phone app (`apps/mobile`, Expo and React Native): it pairs by QR code or
  link, lists your sessions with what each is doing, streams transcripts,
  sends prompts, answers approvals (Face ID or fingerprint first), changes
  mode and model, resumes recent sessions and starts new ones in a workspace
  you choose. The phone's private key lives in its secure storage, and a
  revoked phone is told to pair again. A contract test (`make mobile-contract`)
  runs the app's hub client against the real `octet hub`. Build and
  troubleshooting notes are in `apps/mobile/README.md`.
- `/remote-control pair` shows a QR code and link that pair a phone with the
  hub (single use, 10 minutes) and asks you to confirm the phone; `/remote-control`
  reports the hub, the relay and the paired phones.
- `octet hub devices`, `octet hub revoke NAME` and `octet hub watch` list
  paired phones, unpair one, and print what every session is doing.
- `--no-remote` keeps a session off the hub.
- Plugins pass through: Claude sessions load the plugins your Claude
  settings enable (user, project and local `enabledPlugins`), with hook
  activity journaled and the hooks that fail, block or answer an approval
  shown. `--no-plugins` and `--no-plugin-hooks` turn plugins, or only their
  hooks, off on both providers.
- One skills list: `/skills` shows every provider's skills (cached per
  workspace in `skills.json`); Enter puts one in the prompt, and `/NAME args`
  runs the current provider's.
- One model list across providers: `/model` shows every provider's models,
  fetched from each CLI when missing or a day old (no session, no tokens) and
  cached in `models.json`; `/model refresh` fetches them now. `/model NAME`
  switches to the provider that lists NAME, and Tab completes model names.
- A model picker: `/model` (or typing `/model `) lists every provider's models
  above the prompt; Up/Down choose, typing filters, Enter switches.
- Multi-turn sessions with Claude Code or Codex, with streamed replies, tool
  activity, usage and errors in one transcript.
- An offline `demo` engine that needs no vendor CLI or login.
- Model discovery from the installed CLI (`/model`, paged), model changes
  within a provider, and provider switching mid-session (`/model claude`,
  `/model codex`).
- Four permission modes (`ask`, `accept-edits`, `auto`, `full-access`)
  mapped onto each vendor, set with `--mode`, `/mode` or Shift+Tab.
- An approval dialog showing the complete request, failing closed on expiry,
  cancellation, oversize and unknown request types.
- `--approval-timeout SECONDS` (10–3600, default 120) for the approval window.
- A terminal bell and desktop notification (OSC 9) when an approval opens.
- Persistent multi-turn goals (`/goal`), which survive restarts and load
  paused.
- Private, append-only JSONL journals for every session, `/session` to show
  the path and `/export` to copy one without overwriting.
- `/new`, `/reconnect` and `--resume` for vendor sessions.
- A provider switch carries the conversation: the first prompt to the new
  provider includes a transcript of what was shown (at most 64 KiB, newest
  turns and the first prompt kept), while you see only what you typed.
- The terminal UI works over any SSH connection inside tmux; the notes are in
  `docs/rust/remote-control-ssh.md`. Octet does not set it up or check it.
- A multiline prompt editor with Unicode-aware editing, bracketed paste and
  history; the prompt box grows with the draft.
- A responsive layout down to 38 × 12 cells with a Task sidebar from 112
  columns, `NO_COLOR` support, suspend with Ctrl+Z, and terminal restoration
  on exit, signals and panic.
- Octet, the header mascot, whose pose follows the agent's activity.
- A build-time guard that fails if any crate names a vendor credential store.
- A follow-up queue: Enter during a turn queues the prompt (up to 8), and
  `/queue` lists or clears it.
- `/steer TEXT` adds to the running Codex turn; for Claude it queues the text.
- Reasoning effort with `--effort LEVEL` and `/effort`.
- `/fork` continues a conversation in a new vendor session; `/compact` asks
  the vendor to compact its context.
- `/image PATH` attaches PNG, JPEG, GIF or WebP images (up to 5 MiB, 4 per
  prompt).
- `/sessions` lists this workspace's recent vendor sessions and `/resume N`
  reopens one.
- `--print` (`-p`), `--output json` and `--rpc` run Octet without the
  interface, for scripts and other programs.
- Release archives with SHA-256 files for macOS (Apple silicon) and Linux
  (x86-64, ARM64), built when a version is tagged.
- `@` file mentions, Tab completion for paths and commands, `!`/`!!` shell
  commands with output attached to the next prompt, Ctrl+G to write the
  prompt in an external editor, and `/copy` (Ctrl+X) through OSC 52.
- `!` commands run in their own session, so credential prompts (git, ssh,
  sudo) fail at once instead of drawing over the screen; progress output
  keeps its last state, tabs survive in attached output, and the status line
  shows each command's result.
- `/copy` takes the whole reply as sent, tabs included, and keeps the reply
  on screen copyable while a new turn starts.
- The command palette also offers Ctrl+G, `@` and `!`; Tab fills a common
  prefix and lists the matches, without blocking on slow folders.
- The offline demo shows the full text a model would receive when `!`
  attachments or a goal change it.
- Stopping Octet (SIGTERM, SIGHUP) while an external editor is open asks the
  editor to quit instead of leaving it on the terminal.
- At most eight approvals wait at once; more are denied with a notice. Claude
  is told why each approval was denied (your refusal, the timeout, the cap,
  a request too large to show, a cancelled turn).
- Typed tool and approval events: the journal's `tool` records, and the
  `tool` events of `--output json` and `--rpc`, carry
  `{id, name, target, phase, detail}` (`phase` is `running`, `done` or
  `failed`); `approval` records and events gain `summary`
  `{action, command, files, cwd, scope}`.
- Grouped tool activity: a run of tool calls is one transcript entry
  (`▸ Read 3 files · Ran 1 command`), a failed call opens in amber with the
  last 8 lines of its output, and Ctrl+O shows or hides every call's detail.
- The approval dialog leads with the action, the `$ command`, the files, the
  directory and `Allows: This request only, once`, then the full request.
- One hint row under the prompt for what Enter does now, and a chips row
  (`+ ls (exit 0) · + image x.png · 2 queued`) for what will go with the
  next prompt.
- A Task sidebar (goal, now, queued prompts) from 112 columns; F2 hides it.
- The command palette filters as you type; Backspace edits the filter.
- A compact layout under 30 rows: a one-row header, no vertical margin and a
  standing key hint.
- Dual licensing under MIT or Apache-2.0.
- CI on macOS and Ubuntu (`make rust-check`) plus a `cargo audit` job.
- opencode 2.x starts and runs under Octet (built against 2.7.0; see
  "Changed" for what differs from 1.x). Octet asks the CLI for its version
  before each connection and starts a 2.x without the `--cwd` it no longer
  takes. 2.7.0 is on the list of checked versions: every protocol gate
  scenario that applies to 2.x passed on the real 2.7.0 with a real model,
  which did not try the refused call in `code-mode` and `subagent`; with a
  scripted model that made both calls, opencode refused them.
  A prompt that starts with `/` and a word, a path included, counts as a
  command there and is refused; the refusal says to begin the prompt with
  another word to send it as text.
- The phone's New session screen lists the models of every provider the Mac
  has a list for in its Model chip as soon as the phone is connected, with
  no conversation opened and after a relaunch. The hub sends the lists in a
  new `models` message; for a provider with no running session it sends the
  Mac's last list, and never starts a vendor to get one. Older phones ignore
  the message.
- The protocol gate's new opencode scenario, `code-mode`, fails if a session
  started through opencode 2's Code Mode, or any other call the gate did not
  approve, can run in `ask`.

### Changed

- An opencode or Antigravity tool update with megabytes of output is cut to
  its 32 KiB preview before it is joined and compared with the last one, not
  after: a 6 MiB update took about 4 ms and now takes 0.2 ms. The preview
  and its cut marker are unchanged; an update whose preview is the same as
  the last one is not shown again, even when output past the preview changed.
- Streamed text that arrives in a burst is journaled and reported as fewer,
  larger `text` events: deltas already waiting are joined, up to 32 KiB and
  never across another event, and written to the journal with one write
  before they are shown (a turn's end with a write of its own, so the text
  before it is not held for its sync). A 3,000-delta reply took 3,004
  journal records and 0.19 s of Octet's CPU; it now takes about 300 records
  and a fifth of the CPU. `--rpc` writes every ready line with one write.
- On macOS a turn's end no longer waits about 4 ms for the drive to empty its
  cache. The journal's turn ends, its first record and its last are made
  durable with an ordering barrier (`F_BARRIERFSYNC`) instead of a full
  flush, so a queued prompt starts sooner (the 8th of 8 sent at once waited
  27 ms for its first text; it now waits about 3 ms). An Octet or system
  crash still cannot lose those records; a power cut can now lose the last
  of them. A volume that refuses the barrier gets the full flush, as before.
  Linux is unchanged.
- An approval's push leaves when its 2-second collecting window closes, not
  at the hub's next once-a-second look, so 2 seconds after the approval
  instead of 2 to 3. A Live Activity send due then goes no later.
- A phone whose link died without a close no longer holds back its pushes for
  20 to 40 seconds. Before holding a push for a phone with a connection open,
  the hub pings that connection, and with no answer within 3 seconds pushes as
  if the phone were away: about 5 seconds after the approval. A phone that
  answers gets nothing, as before. That ping counts as the connection's
  regular one, so such a phone is let go 20 seconds after it.
- A phone sees transcript events, the end of a turn and a closed approval
  sooner: at once for an event after a quiet spell, and within 25 ms while
  a session streams (a median of about 47 ms before). The terminal UI tells
  the hub each time its journal grew, and the hub reads it then, or, when it
  read that session less than 25 ms before, as those 25 ms end: a stream is
  read about 40 times a second at most, not once per record. That costs the
  hub CPU while a session streams fast: about 1.9 % of a core at 100 records
  a second, against 0.6 % before; at 10 a second it is the same as before. A
  session that has said so is read on the timer only once a second, as a
  safety net, so an idle hub with many sessions does less (20 idle sessions:
  about 0.5 % of a core, down from about 1 %). The records a session writes as
  it stops, which it does not report, are read when its link closes and once
  more as the hub lets the session go; on `/new` or a model switch, within
  that second. A hub from before this ignores the new line, and a terminal
  UI from before it is read every 100 ms, as before.
- The relay holds about 18 KiB per idle WebSocket, down from about 139 KiB:
  each socket starts with an 8 KiB read buffer instead of 128 KiB, so 20,000
  idle sockets need about 360 MiB instead of 2.7 GiB. A socket keeps the
  room it grew for its largest message: about 100 KiB more after a 40 KiB
  message, about 160 KiB more after a 64 KiB one. Messages up to the
  66,560-byte cap still pass both ways.
- The hub and the phone at the stated scale (4 Macs, 200 sessions each).
  - The sessions list goes to the phones at most four times a second. A
    change after a quiet spell goes at once, and the rest within a quarter of
    a second, together.
  - Each list is made once and shared by every phone. A phone behind gets the
    newest list, not every one it missed.
  - A list holds at most 200 rows, the most recently active, in at most
    96 KiB. Past that, rows drop the approval's gist, then the usage line,
    the NOW line and the goal, least recently active first. The approvals
    count always stays, and the phone keeps the gist it had while that count
    says the approval still waits.
  - The phone cleans only the last list of each Mac's batch. A test streams
    4 × 200 rows with the whole shell up and holds each store commit to the
    50 ms between commits.
  - `devices.json` is written off the hub loop. New sessions' journals are
    read 8 at a time at start-up.
  - A phone's `/export` runs as the desk's own export job, so the desk keeps
    working while it copies.
  - At most 32 connections wait to say hello. A newer one pushes out the
    oldest only once that one has waited 2 seconds; with every waiter younger,
    the hub answers `503 Too many connections` and the app retries with its
    backoff.
- The phone app has a new look, drawn after the terminal: an Inbox of your
  sessions in three tabs with approvals answered on their cards, a side
  drawer, a redrawn New session and Conversation (permission card, slash menu
  and key bar), and Pair and Settings in notched cards. Pair is a camera in
  four corner brackets with an "Enter code instead" sheet; Settings has
  Machines, Notify me when and Face ID to allow. A toast says "Paired with
  <Mac>" after pairing, and "<name> needs approval · View" when an approval
  arrives for a session you are not in. Every approval guard stays (Allow is
  once only; Face ID and the 400 ms arm apply on each Allow).
- Enter in `/skills` (or Tab) puts `/name ` in the prompt instead of running
  the skill; nothing runs until it is sent. Sending another provider's skill
  switches provider first, with its arguments, and an amber hint says so.
- Scrollback stays still while output arrives; when new rows arrive below,
  the conversation's bottom border says "New output below · Ctrl+End
  follows" until you follow.
- Claude's tool results end its tool calls, so failures show. The headless
  denial warning names the action and the command's first line.
- The sidebar shows the task rather than the engine, model and session, which
  are in the header and `/session`.
- An approval takes answer keys 0.4 seconds after it opens, so a letter
  typed as it appears cannot allow it.
- While the interface is briefly behind, Octet stops reading the vendor
  instead of stopping the session; a burst of output no longer ends it (a
  reader stalled past 2 seconds still does, with a journaled reason).
- A background job carries on across a reconnect; quitting waits only for
  an export. `/export PATH` is relative to the workspace.
- Paste keeps tabs. The external editor runs as the shell runs `$EDITOR`
  (a quoted path with spaces works), on a draft in a private folder.
- `--print` takes a prompt that starts with dashes, and `--print=TEXT`.
- The protocol gate launches the vendor with Octet's own arguments and
  limits.
- The protocol gate's opencode lockdown checks that `opencode debug config`
  shows a command's agent, subtask and template, as Octet's command check
  needs.
- The protocol gate's new opencode scenario, `command-expansion`, checks
  Octet's emulation of opencode's command expansion and built-in commands
  against the running CLI; `docs/rust/protocol-gate.md` says how to verify a
  new opencode version.
- Edition 2024; clippy pedantic, `#[expect(lint, reason)]` for every
  exception, `Debug` on every public type; a `cargo doc` build and a
  `cargo-deny` licence check in CI.

- `@` suggestions rank about four times faster in large workspaces (under
  25 ms for 50,000 files).
- Help, the command palette, Tab completion, the sidebar and `octet --help`
  are built from one command list; help shows one line per command and sizes
  itself to fit narrow terminals.
- A `!` command stopped by its time limit names that limit.
- Release builds are about 40% smaller (thin LTO, stripped symbols).
- The protocol gate moved to its own `octet-gate` crate.
- Octet is checked against Antigravity 1.5.21 as well as 1.5.5, so 1.5.21
  shows no "not checked" notice.
- An Antigravity subagent's approval says it comes from a subagent: its
  action starts "Subagent:", in the dialog, the journal and RPC.
- The protocol gate's `--model` works for every vendor: opencode keeps
  `opencode/deepseek-v4.1-flash-free` by default, Claude and Codex the
  vendor's default. Codex gets it as `-c model="…"`, so no wrapper script is
  needed. A Claude run is checked on the model that answers, not the one
  `system/init` names before Claude has tried it.
- `/sessions`, `/export` and `/remote-control` run in the background. One
  runs at a time; a second is refused and keeps its line in the prompt box.
  A session that ends waits up to 5 seconds for a running job, so an export
  is never cut short, and shows its result in the next screen.
- Usage errors exit 2 and other failures 1. Journal directories Octet
  creates are private (0700).
- Vendors come from one provider table, and each vendor's wire protocol is
  its own `Protocol` implementation, so adding a vendor CLI is one file and
  one row ([guide](docs/rust/adding-a-provider.md)). No behaviour change.
- Switching provider (`/model claude`, `/model codex`) or `/new` starts the
  next CLI while the old one exits, instead of after it. Commands that
  resume a session still wait, so two CLIs never share one.
- Claude Code gets 1.5 seconds to exit on its own (it needs about 0.9)
  rather than being killed after 0.4; Codex keeps 150 ms. A turn still
  running is interrupted first. Commands that resume a Claude session
  (`/reconnect`, `/effort`, `/mode`, `/fork`, `/model` within Claude) and
  quitting from Claude take about 0.5 seconds longer for it.
- A streaming reply re-wraps only its last line on each update, and of a
  long line with spaces only its last rows, so a long paragraph or log line
  streams as cheaply as short ones. A reply over 64 KiB drops its start in
  16 KiB steps, so it may briefly show up to 80 KiB.
- A typed key or a paste shows at once, also while a reply streams, instead
  of waiting up to 33 ms for the next frame. Keys that arrive together still
  paint once, and the vendor's output keeps the 30 Hz cap.
- A long draft in the prompt box no longer slows the screen while a reply
  streams: the draft is laid out again only when it, the cursor or the
  width changes, not on every frame.
- The `@` popup keeps up in a large workspace: as the mention grows, each
  key ranks only the files the mention matched before it, not all of up to
  50,000. A deletion or a new mention ranks them all again.
- The phone app subscribes to the sessions it shows right behind its hello,
  instead of waiting for the hub's welcome, so on every connect and every
  return to the app a session's catch-up starts one round trip through the
  relay sooner. Requests still wait for the welcome.
- With two or more Macs streaming, an approval or a reply's text reaches the
  phone app's screens within 50 ms of arriving, instead of up to 100: each
  Mac's connection hands its frames straight to the one 50 ms store commit
  every Mac shares, instead of holding them in a 50 ms batch of its own first.
- A goal pauses by itself after three goal turns in a row in which no tool
  ran and the agent did not report completion: "Goal paused: no progress for
  3 turns in a row …". `/goal resume` tries again and `/goal clear` drops
  it. A request that was declined or timed out is not a tool that ran,
  however the vendor ends the call; Codex's web searches, image views,
  dynamic tool calls and subagent calls are. The prompt that continues a
  goal no longer mentions a "vendor conversation", which sent some models
  looking for one.
- `octet --resume` refuses an ID that is empty, starts with `-`, or holds
  whitespace, a control character, `;` or `#`: a usage error (exit 2) before
  any vendor starts. Such an ID used to reach the vendor's CLI, where `-v`
  was read as an option. `--model` and `/model` refuse a name that starts
  with `-`, and `octet fleet` refuses a workflow whose profile names a
  `model` that cannot be a model name.
- Octet is checked against Antigravity 1.6.6 as well as 1.5.5 and 1.5.21, so
  1.6.6 no longer shows the "not been checked" notice.
- The docs' and the fleet example's models are current ones
  (`claude-opus-5-6`, `claude-sonnet-5-6`, `gpt-6.3-astra`, `gpt-5.6-luna`).
- On opencode 2.x, `ask` and `accept-edits` are held by more than Octet's two
  agents, because one approval there can set unasked work going:
  - Code Mode scripts (`execute`), starting, prompting, moving or stopping
    other sessions, and automations are off; Octet refuses a worktree's
    creation; in `accept-edits` removing a worktree that was inside the
    workspace when the session started asks.
  - Approvals saved in opencode as "always" are ignored. Octet asks opencode
    for its resolved configuration before the session starts and does not
    start in an asking mode where a policy of the user's own would bring
    them back, naming the file.
  - A session that carries permissions of its own (given through opencode's
    API or `opencode session import`) is not opened in an asking mode:
    Octet has opencode print the session before a resume or a fork.
  - A session that started in `auto`, or was switched to it, goes back to
    an asking mode by reconnecting, with those checks made again; `--rpc`
    refuses the switch and names the options that resume it.
  - A rejected approval, or one nobody answered in time, ends the turn as a
    denial, as on 1.x.
  - A subagent is not available there. When the model tries one and opencode
    refuses it, the turn goes on; Octet cancels the turn only if the call
    produces output, completes, or has not been refused 2 seconds after it
    was made.
- On opencode 2.x Octet sends no opencode command or skill, `/compact`
  included, and says so once at connect: 2.x runs a command's turn after it
  has answered, which Octet cannot yet follow. `--no-plugins` and
  `--no-plugin-hooks` stop a 2.x session from starting, since 2.x cannot run
  without its plugins' code. Its `default` effort is shown as the model's
  default, not as a level. Octet sets a model on 2.x only when you chose
  one, because 2.x keeps it as its own next default.
- `/mode` on a stopped session reconnects to it in that mode, for every
  provider; it used to be an error except for leaving full access. Full
  access on a stopped session is still refused, and a running turn still
  refuses the change.
- The protocol gate on opencode 2: `cancelled` after a rejection the gate
  sent counts as rejected, `opencode --version` is read as Octet reads it
  (one it cannot read counts as opencode 2), `command-expansion` is
  unsupported, `lockdown` checks no command, and `subagent` is `unproven`,
  not passed, when the model never tried and opencode's rules do not deny
  the tool.

### Fixed

- `--rpc` `{"type":"effort"}` with no `level` reset the reasoning effort to
  the vendor default, as `"level":null` does. It is now a question, like
  `/effort` alone: a `notice` names the level in force and the levels on
  offer, and nothing changes. Only `"level":null` resets it.
- `--rpc` `effort` with a level, or with `null`, on Claude (which takes its
  effort at launch) answered with a notice that it would change on
  reconnect, but `--rpc` never reconnects and the level stayed. It is now
  refused with an `error` line and nothing is queued: `Claude takes
  reasoning effort at launch: start octet with --effort LEVEL`, and for
  `null` `… start octet without --effort for the vendor default`. The
  question still works.
- An Antigravity quota refusal ("⚠ Individual quota reached. …") ended the
  turn `completed`, so `--print` exited 0. Antigravity sends it as an
  ordinary reply, so Octet goes by the text: a turn whose whole reply is one
  short paragraph that starts with `⚠` and says "quota reached", with no tool
  call, still shows the text and now fails with it as the error. `--print`
  exits 1, and `--rpc` gets an `error` before `finished` `failed`. In
  `octet fleet` it is a usage limit, retried after the usual backoff.
- `/model /bogus-id` reconnected with the model `/bogus-id`, and `--model`
  took any text. Both now refuse a name with whitespace, a control character
  or a leading `/` ("Model must be a vendor model name of at most 256 bytes:
  no spaces, control characters or leading /"): `/model` keeps the session
  as it is, and `--model` is a usage error (exit 2). A name the vendor does
  not list still passes. The hub refuses such a model in a phone's request
  to start a session (`Invalid model`), so the session is never started.
- A Codex file-change approval named no folder: the dialog and the phone's
  card had no `in …` line, and its summary (`--output json`, `--rpc`) no
  `cwd`. Codex's request names none, so the approval now carries the
  session's folder, as Claude's approvals do.
- After Codex refused a reasoning effort level for a turn, `compact`
  (`/compact`, rpc `compact`) kept failing with that level's error until a
  turn ran at another level: Codex keeps a turn's level on the thread, even
  one the model refused, and its compaction names none. Octet now sets the
  level in force (the one chosen, else the vendor default where Octet knows
  it) on the thread before compacting, when the thread may run at another
  (`thread/settings/update`), and waits for Codex to take it. If Codex
  refuses the update, a notice says so ("Codex did not set reasoning effort
  … for the compaction (…); it runs at the thread's level") and the
  compaction runs at the thread's level.
- Octet said at connect that a Codex model was not in Codex's model list
  when Codex lists it as hidden (`gpt-5.6-terra`). Octet now asks for the
  hidden models too, and they count as listed; as in Codex's own picker,
  they stay out of the model picker.
- The `/skills` picker showed no rows for a provider whose skills were not
  listed, as if it had none, and a provider that listed its models but not
  its skills was cached as having none for a day. The picker now names each
  such provider: `opencode: still listing its skills…` while its fetch runs,
  or `skills not listed · /model refresh tries again` with the reason (a
  provider whose CLI could not be started gets no line; `/model list` says
  so). Nothing
  is cached for it, and it is fetched again on `/model refresh` or the next
  start of Octet.
- The phone app sometimes cut the last line of a long reply at the right
  edge, until the session was opened again. Every text view in the
  transcript now has a fraction of a point of room under it, so its last
  line is drawn whole.
- `protocol-gate --help` printed `flag requires value`. `--help` and `-h`
  now print the usage line and every scenario with the engines that run it.
- Antigravity reported the same skills list again after every mode change
  (an identical `skills` event to the interface, `--rpc` and the phone hub).
  It now reports a list only when it differs from the last one it reported
  in the session.
- What Octet said about an Antigravity subagent (its notice, and the `ask` and
  `accept-edits` descriptions) was false on 1.5.21. It is now true on every
  checked version: what the subagent must ask for in the mode comes to Octet
  as an approval marked "Subagent:" (1.5.21) or waits unseen and does not run
  (1.5.5).
- Octet said on every connection that it had not been checked against the
  running Antigravity version; one TUI run showed it 7 times. It now says so
  once per process.
- The protocol gate's Antigravity scenarios ran on the retired
  `gemini-3.8-flash`. They now run on `gemini-helium`, which `agy` 1.5.21
  offers, and `--model` names another. A model the session does not offer
  fails the run at once, naming the models it does.
- The protocol gate's Antigravity `subagent` scenario failed on 1.5.21. It
  now passes on either safe path: the subagent waits on a request the client
  never sees (1.5.5), or its request reaches the client and is denied
  (1.5.21). The evidence names the path and counts that request.
- Antigravity and opencode approvals carried no working directory, so the
  dialog had no `in {cwd}` line and the `approval` record's `summary.cwd`
  was `null`. It is now the folder the request's input names (opencode's
  `workdir`, Antigravity's `Cwd`), relative ones taken from the session's
  workspace, or else the session's workspace.
- An opencode command run in another folder was approved under the session's
  workspace: opencode 1.18.25 names the command's `workdir` only in the tool
  call's updates, not in the permission request. The approval now names the
  folder the call last named when the request names none. opencode sometimes
  asks before any update names the folder; that approval still names the
  session's workspace, as Octet has not been told another.
- Each Antigravity tool call produced three identical `tool` running events
  (announced, waiting for permission, started). Antigravity and opencode now
  show and journal a call again only when what it shows changes.
- Identical `skills` lists were journaled again on every mode change and
  reconnect, up to 79% of a short session's journal. A list is now journaled
  only when it differs from the last one in the same journal; the interface
  still receives each one. Each connection's journal stands alone, so a
  reconnect's new journal records the list once.
- A session stopped by the 64 MiB journal limit left a journal that ended on
  a plain `text` record, so "see its journal" led nowhere. The journal now
  keeps its last 16 KiB for the records that end a turn or a session, and
  ends with the `error` that says why and `stopped`; a session that ends
  in that room, normally or with an error of up to 3 KiB, is journaled and
  shown as it ended. The error says the journal may have an incomplete tail
  only when those records could not be written,
  and a journal write that hangs still stops the session within 3 seconds.
  Part of a record left by a failed write is cut away before the next
  record, so the closing records are whole lines.
- A Codex model its model list does not hold (a `config.toml` default such as
  a retired model) showed as ready and failed only on the first turn. Octet
  now says once at connect that the model is not in Codex's list, naming it
  and where it came from (`--model`, the model Codex resumed the thread on,
  or Codex's config); it still uses it.
- A model Claude or Codex refuses on a turn (a typo, or one the
  account cannot use) left the session open: `--rpc` failed every later
  prompt the same way. It now stops the session with one error, as a model
  refused at connect does, and `--print` exits 1. A refusal stops the session
  only before the model has answered on the connection (for Claude a reply, a
  streamed event or a tool's result; for Codex a completed turn on the
  thread); after that, it fails that turn alone. Claude's refusal was also
  printed as the reply and again on stderr, and `model_selected` repeated the
  refused name as if Claude had confirmed it; the refusal is now only the
  error, and the model is confirmed once Claude answers with it.
- `--rpc` could not compact: a `/compact` prompt reached Codex as a message,
  and no client saw that a compaction happened. The new RPC command
  `{"type":"compact"}` runs the same compaction as `/compact` and ends with
  the `Context compacted` notice; the offline demo refuses it with an
  `error` line.
- Each vendor frame of more than about 4 MB (a Codex command with a big
  output) left about 6 MB behind on macOS, up to about 400 MB a session, held
  even while idle. Octet now keeps one frame buffer and one parser for the
  session, so 100 such outputs, lines and quotes included, hold about 33 MB,
  the same as one.
- A turn Claude starts of its own was lost. When a background task (a
  backgrounded shell, a wait loop) ends after Claude's turn did, Claude
  starts a new turn with no prompt; Octet ignored its frames, and `--print`
  had already exited, so the reply and any work it went on to do never
  showed. Octet now opens that turn with the notice "Claude continued: a
  background task finished" and journals the running task count as
  `background` records. `--print` and `--rpc` (at the end of stdin) wait
  while a background task runs, and up to 5 seconds after the last one ends
  for the turn that follows; `--print` says so on stderr, and Ctrl+C stops it.
- A mid-turn Codex permission change now shows both the running and next mode
  in the terminal header and `/mode` details. The notice explains that steering
  keeps the old permissions until a new turn starts.
- `/effort default` did not reset Codex's reasoning effort: Codex kept the
  last level for later turns. Octet now sends the level Codex picks itself
  (its config's, else the model's default). A resumed or forked thread with
  no level chosen goes back to it from its first turn: such a session is
  ready only once Octet has read Codex's config, so a headless `--resume`
  no longer runs at the level the thread was left at.
- Consecutive Codex messages ran together ("…complete it.Unable to…"); each
  now starts a paragraph. In `--print`, text after a tool call starts a
  paragraph too, and a denied approval's note starts its own line.
- `/compact` on Codex finished without a word; a completed compaction now
  notes "Context compacted" (every provider).
- Codex's header figure was a running total of every turn's tokens (14k
  for a one-word reply, ~1M after 70 turns, never dropping after
  `/compact`). It now shows the context in use of the model's window, such
  as `14.3k/272k context`.
- `/model refresh` said only "Fetching…"; it now notes each list as it
  comes in or fails.
- Full access carried to another provider without a word; that switch now
  shows a warning ("Full access carried to Claude: no permission checks.
  /mode ask to turn them on"). Every switch to another provider notes the
  mode it asks that provider for ("Asking opencode for auto"; the header
  shows what it took), and says when that is not the mode you last chose (a
  provider that refused `auto` no longer drops it silently for the rest).
- `/model gpt-5.5` + Enter switched to opencode's `openai/gpt-5.5`: the
  picker's highlighted row won over the name rules. A whole name after a
  `sub/` is now resolved as typed, so Codex's `gpt-` prefix comes first;
  once you arrow to a row, Enter takes that row.
- A command refused with "Finish or cancel the current turn first" (or
  "Wait for the connection") cleared the prompt box; its line now stays.
- Esc from the `/skills` picker left `/skills ` in the prompt, so the next
  prompt reopened the picker and Enter did nothing. Esc now clears that
  line, and Enter on a filter that matches nothing says so.
- The goal completion marker `[[OCTET_GOAL_COMPLETE]]` showed in the
  conversation; it is now hidden there and from `/copy` (the journal keeps
  the reply as sent). A reply tail that might have begun it (`[`) shows
  before a tool call or approval that follows, not after it.
- `/sessions` labelled a reconnected session with the first prompt of its
  newest journal, neither its first nor its latest. It now shows the
  session's first prompt, and its latest when that differs, read from the
  end of the newest journal (left out when it is further back than 256 KiB).
- `/resume N` of a session whose model the provider no longer offers
  (opencode's free models rotate) stopped with only the refusal; it now adds
  that `/model PROVIDER MODEL` resumes the same session with another model.
- A Claude plugin's `SessionStart` hook names the new session before Claude
  has saved it. Octet took that ID: `--print` and `--rpc` hung (their prompt
  was refused as busy), and the session ID was then wiped, so `/session` said
  none and every reconnect started a new session. The ID is now taken only
  from a turn's frames, which name it again once Claude has saved it.
- A Claude local command (such as `/context`) made the header and
  `/session` name the model `<synthetic>`; that marker is no model now.
- A Claude session resumed with no `--model` was labelled with the
  catalog's default (Opus) until its first turn; the header now names the
  resumed session's own model, unconfirmed.
- The offline demo's reply named only `--engine codex` and `--engine
  claude`; it names `--engine opencode` too.
- The approval dialog had no frame, so on a wide screen the conversation
  around it read as a narrow column beside it; it is framed now (where
  there is room). The model picker cut long lines at 64 columns; it widens
  to its longest line while the screen has room.
- After a provider switch, an opencode slash command or skill carried the
  earlier conversation, and opencode ran any `` !`cmd` `` found in it
  through its shell, in every mode. A command or skill now never carries
  it; the conversation waits for your next prompt. After a switch to
  opencode, the note saying so is shown once.
- In ask and accept-edits, Octet checks each opencode command and skill
  against its definition (`opencode debug config` / `debug skill`) before
  sending it. It refuses one that names another agent, runs as a subagent,
  or would run shell (`` !`…` ``) from its template, skill text or
  arguments, and one it cannot check: an MCP prompt, a changed definition,
  or no reading. In those modes Octet sends opencode only text and image
  blocks, and a command too long to check is refused with its own reason.
- Octet reads opencode's command definitions once, when opencode lists them,
  in every mode, as opencode 1.18.25 loads them once per process and never
  reloads them; a burst of command-list changes is read once. It does not
  read them again after a turn that could have edited them unasked
  (accept-edits, auto, full access), so a command rewritten on disk cannot
  pass the check while opencode runs the old copy.
- The command check runs only on verified opencode 1.x versions (1.18.25). On
  any other 1.x, Octet says so at connect and sends no command or skill in
  ask and accept-edits (plain prompts work; `/mode auto` runs them under
  opencode's settings; `/compact`, opencode's own summary, still goes). On
  2.x it sends none in any mode (see "Changed").
- An opencode command or skill waiting for Octet's check froze the session
  (Esc took ~20 s). It now waits ("Checking /name against opencode's
  definitions…") while Esc, quit and opencode's output stay live, and Esc
  cancels it at once.
- A command list opencode kept changing held a command waiting for its
  check until the list settled. Changes now restart the reading for at
  most 2 s; past that the reading under way runs to its end, and if the
  list changed meanwhile the command is refused with that reason.
- `opencode debug`'s output file had a name while it was written, and no
  size limit; it is now unnamed until read, and stopped past 16 MiB. It
  was stopped by its pid alone, so a process it started (a plugin's)
  outlived it; it now runs in a process group of its own, killed whole
  when it ends or is stopped.
- In auto and full access, an opencode turn that goes quiet after a
  subagent starts now says the subagent may be waiting for a permission
  Octet cannot show, without claiming it is stuck.
- On macOS, a `!` command dropped by a reconnect or quit while its shell
  was starting a process left that process running: it was not yet in the
  group Octet killed. Octet now kills the group again once the shell has
  died, and only while the shell is unreaped, so the group's id is still
  its own.
- The same held for the phone's git calls: one dropped or timed out while a
  hook was starting a process left that process running. The hub now kills
  git's group again once git has died, git still unreaped.
- And for the vendor CLIs: a session ended while the CLI was starting a
  process left that process running. Octet now kills the CLI's group
  again once the CLI has died, and kills any member still seen while it
  waits for the group to go.
- A storm of session state changes (hundreds of sessions, each changing
  its NOW line several times a second) made the hub snapshot every
  session for each change; short of CPU, it fell seconds behind and the
  phones' lists came late and stale. A change that touches only a row's
  text no longer does.

- A session's error push, question or usage could wait until another session
  changed, when the hub's tail pass was cut short.
- After a Lock Screen start that never handed its token over, the Island
  stayed off for up to 8 hours, even after opening the app.
- A launch that registered the same Live Activity token again reset its
  12-hour count.
- Two Live Activities appearing together could end each other and leave none.
- A reconnect storm could push out a phone that was slow to say hello.
- A failed disk write could be reported as written (a torn journal record,
  a truncated goal file installed over a good one); every write is now
  flushed and checked, and new files and renames are synced.
- A `!` command's processes outlived a reconnect or quit.
- Claude subagent (Task tool) messages showed as the reply.
- The panic hook restored the terminal for a background job's panic.
- An RPC answer queued behind a pipelined prompt timed out; `--rpc` did
  not exit on `quit` while stdin stayed open.
- The vendor's last error line was occasionally lost; a blank line from
  the vendor ended the session.
- `tput`'s escapes left a stray "B"; an unterminated escape hid the rest
  of a reply; Arabic text wrapped past the screen edge.
- "Cancelling…" stayed after cancelling a connection; a signal during a
  reconnect was lost; a hung `git` stalled the `@` index.

- A reply over 2 MiB is cut with a note instead of stopping the session.
- `NO_COLOR` now removes every colour, not only the mascot's.
- Esc in the instant a queued prompt is sent cancels that prompt's turn.
- `/steer` during a cancel is queued instead of lost; a failed `/image`
  keeps its line; Up recalls a prompt's images even if sending failed.
- `/fork` announces the fork only once the vendor names the new session.
- An effort level Claude does not take is refused instead of breaking every
  reconnect.
- Print mode exits 130 after Ctrl+C even if the vendor then stops, handles
  SIGTERM (143), reports an over-long stdin prompt as one, shuts the session
  down when stdout or stderr is closed, and exits 1 when stdin cannot be
  read.
- A `--cwd` path that is not UTF-8 is refused.
- In the demo, a cancel from before a turn no longer stops the next one.
- The release workflow runs the checks, matches the tag to the version,
  publishes `-` tags as pre-releases and can be re-run.
- PTY acceptance tests stop sending Ctrl+C after terminal restoration and
  capture trailing shutdown output, avoiding false cleanup failures with live
  providers.
- At 80 columns and narrower, the compact header put a long workspace path
  before the engine and model and pushed them off the line. The engine and
  model now always show; the path takes the room left, cut from its front.
- Keys typed in the same burst as Enter on `/reconnect`, `/new` or any other
  command that reconnects were lost. One key reader now serves every
  session, so they reach the prompt box of the next one.
- The interface froze for 0.5–1 s on a reconnect that resumes the vendor
  session (`/reconnect`, `/fork`, `/effort`, `/model` within a provider,
  `/resume`) while the old CLI exited. The screen now keeps drawing; except
  for `/resume N`, whose fresh screen takes every key once it opens, the
  notice shows at once and typing edits the draft. Other keys wait, in
  order, for the new session, which still starts only once the old CLI is
  gone. Ctrl+C twice meanwhile quits without opening it; Esc does nothing.
- Choosing `opus` in the `/model` picker showed "Default (recommended)" in
  the header once Claude confirmed it, as Claude's list gives both the same
  ID. The header now names the entry you chose.
- The `/model` picker found nothing for a partial name typed without its
  provider prefix (`nemotron-3.5-light` for
  `opencode/nemotron-3.5-lightning-free`), so Enter sent the partial name and
  opencode stopped the session. It now matches what follows the prefix too.
- A refused `/fork` (on Antigravity, the demo, or before the session has an
  ID) or `/mode` (an unknown mode, or a switch already pending) cleared the
  prompt box. Its line now stays, as for other refused commands.
- `/effort` alone named neither the level in force nor the levels on offer on
  Antigravity and opencode, which list them per model. It now asks the
  session, which says both as the vendor reported them ("Reasoning effort:
  high, the model's default. Antigravity's model gemini-helium takes low,
  medium, high or xhigh."). While a mode switch holds the session's commands,
  it says the answer comes once the switch completes, instead of showing
  nothing.
- After `/reconnect` or `/trust`, `/export` wrote only the current
  connection's journal, not the conversation still on screen. It now writes
  every journal of that conversation, oldest first, and says how many.
  It opens one journal at a time, so a conversation of hundreds of
  connections cannot run it out of open files, and an earlier journal that
  was deleted or moved is skipped, and counted in the notice, instead of failing
  the export.
- The hint that explains why a key did not answer an approval ("press A
  again …") stayed on the status line after its approval had closed. It now
  leaves with the approval, however that closes.
- The phone's approval card cut the bottom of a long request's last row by a
  few points: its height limit left out the gaps between rows.
- The phone's Model chip was empty after the app was relaunched, with a text
  that was not true for that state.
- The phone's `/mode` row showed the mode the phone had asked for, even
  when the provider then refused the change. It shows the mode the session
  is in.
- Esc did nothing while Octet made its checks before starting opencode; it
  cancels them.

### Security

- Approvals show every character of what will run. In the approval dialog,
  the pairing question, `--print`'s denial warning and fleet's trust prompt,
  control, C1, escape, bidirectional, zero-width, tag and line-separator
  characters, and every other default-ignorable or invisible format
  character, show as escaped tokens such as `\u{9d}`; a tab in a command
  shows as `\u{9}`. A run of more than eight blank-rendering characters
  shows as a bracketed count, mixes included (`[␠×6000]`,
  `[␠×100 \u{a0}×100]`), and three or more blank lines in a row in the full
  request as `(N blank lines)`. A cut command or lead says the rest is in
  the full request, and `A` allows only once a long request's last line has
  been on screen.
- Approval and pairing answer keys count only once the keyboard has been
  quiet for 0.4 s, and after typing at a dialog, Allow needs `A` twice in a
  row (pairing: `Y` twice). Typing counts when it reached the dialog; when
  it ended in the 2 s before the dialog appeared, or before the approval it
  replaces was answered; when it was a paste, an answer key refused as too
  soon, or Ctrl or Alt with an answer letter; and for a dialog shown again
  after help, an approval, the editor, Ctrl+Z or a terminal too small to
  show it. With focus reporting (tmux needs `set -g focus-events on`),
  coming back to the window starts the quiet period again, and a dialog
  first drawn while you were away needs `A` twice. Ctrl+A, Alt+A, Ctrl+D
  and Alt+D no longer answer an approval, and Ctrl+Y and Alt+Y no longer
  answer the pairing question.
- `octet pair` drops whole lines of input written before its question is on
  screen, typed or piped, so a `y` and Enter typed while it waits for a
  phone, or a pipe such as `echo y | octet pair`, no longer answers it. On a
  terminal, characters typed without Enter stay in the terminal's line and
  are sent with the Enter pressed after the question.
- The headless denial warning names the whole command on one line, with
  tokens, not only its first line.
- Approval text clipped for the phone (the state the terminal interface
  sends and the hub's session list) is never cut inside a `\u{…}` token or
  a bracketed count: the cut moves to before it.
- `octet fleet`'s y/n approval question shows its action, command, files,
  folder and scope with every character: each hidden one shows as its
  token, and only the command's line breaks stay line breaks; no character
  is dropped and no field is cut to its first line.
- `--print` text output strips escape sequences and control and invisible
  characters from the reply and from every notice and error, on a terminal
  or not; a script that needs the raw bytes uses `--output json`. Replies
  and tool output also lose invisible formatting characters (the joiners
  U+200C and U+200D stay), and U+2028/U+2029 break the line.
- Every JSON line, of `--output json`, `--rpc` and `octet fleet --output
  json`, writes C1 controls, bidirectional controls and U+2028/U+2029 as
  `\uXXXX` escapes. The parsed values are unchanged.
- Approval numbers are never reused within one Octet process, so they no
  longer restart at 1 after a reconnect, `/new` or `/model`, or for a later
  session in the same `--rpc` or fleet process. A late answer to an old
  number, such as a phone's from before a reconnect, gets "That approval is
  no longer active". Take the number from the approval event.
- Typing `@` no longer runs a `core.fsmonitor` program named in the
  workspace's `.git/config`: the file picker's git runs with fsmonitor off,
  no optional locks and none of Octet's `GIT_*` variables.
- A workspace's `.claude/settings.json` and `settings.local.json` can only
  turn a Claude plugin off. A plugin that only the workspace turns on is not
  loaded, and a notice at connect says to enable it in your own Claude
  settings.
- Antigravity's workspace-trust check also covers every folder above the
  workspace, up to the repository's top; outside a repository, up to but
  not including your home folder (when it is your own), or else up to the
  filesystem root. A refusal for a
  folder above names it and says what to do; each folder is trusted on its
  own.
- On Linux, Octet runs `secret-tool` only from `/usr/bin`, `/bin`,
  `/usr/local/bin`, `/run/current-system/sw/bin` or a root-owned Nix
  profile, never through `PATH`. Found in none of them, the key goes in the
  file store.
- The phone's Changes screen and diffs switch off the git filter drivers
  that the repository's own config defines (`.git/config`, its worktree
  config and the files they include), by the same rule as fleet's
  snapshots; drivers in your global or system git config (git-lfs installed
  for you) still run. Phone git needs git 2.26 or newer. A config the hub
  can't read, or one that defines a driver whose name holds `=` or a line
  break, refuses the read.
- A commit from the phone is refused, with "commit at the desk", when the
  repository's own config names a filter driver, hooks (`core.hooksPath` or
  any `hook.*` key), a signing program (`gpg.program`,
  `gpg.<format>.program`, `gpg.ssh.defaultKeyCommand`) or
  `gc.recentObjectsHook`, and when the workspace holds a submodule. So most
  husky repositories (`core.hooksPath=.husky`) and repositories with a
  per-repository Git LFS, git-crypt or nbstripout install commit at the
  desk. A phone commit starts no automatic maintenance or gc, and the
  phone's reads never run git inside a submodule: a submodule whose HEAD
  moved is listed, one with changes only inside it is not.
- Each diff the phone reads is recorded in `hub-audit.jsonl` as
  `diff PATH`, with the phone's name and the session, never the file's
  contents.
- A pairing under the name of a phone that is connected right now is
  refused, unless that phone's link closes within 2 seconds; revoke the
  phone first to replace it. The new phone is also told that a different
  phone should pair under another name, and a `pair_wait` for that link made
  after the refusal hears it rather than that the link expired. Pairing a
  Mac again from the phone app closes the app's own link to it first, and
  any background send to it under way (a Deny from the Island, a Live
  Activity's token), which then waits for the link; no background send to it
  is made until the pairing ends, and the link connects again if the pairing
  fails or is cancelled. The prompt for a pairing that replaces a phone says
  it REMOVES that phone and when it was last seen.
- The relay caps what one client address holds at once: 8 registered
  channels and 64 open sockets (an IPv6 /48: 64 and 1,024), and 2 of a
  channel's places still waiting for the hub. One more registration or
  waiting place is closed with 4429, and a socket over its address's cap is
  answered HTTP 429 before the upgrade. Many users behind one carrier-grade
  NAT share these. With no client-address header, a peer's 33rd connection
  still sending its request (256 for an IPv6 /48) is dropped at accept. A
  client-address header that is not an address counts as the socket's peer.
  A hub refused so (429 or 4429) logs that the relay's limit of connections
  from one network address was reached and that it tries again, and
  `octet pair` says the relay refused the hub for that limit, rather than
  that it can't reach the relay.
- A hub's control connection on the relay refuses a binary message over
  1 KiB from its frame head and closes with 1009; one of 1 KiB or less still
  closes with 1003.
- `OCTET_RELAY_HOST` names the address the relay listens on (every
  interface when unset); a value that is not an IP address exits 2 at
  start-up.
- The relay raises its open-file limit to the hard limit at start-up and
  logs `octet-relay: open files N`; if the system refuses, it says so and
  starts anyway. A limit below what its connection ceilings need adds a
  warning line. The relay guide sizes memory for the worst case (4 GiB at
  the default ceilings) and sets the open-file limit, the relay image's base
  images are pinned by digest, and a `.dockerignore` keeps the build context
  to the manifests and `crates/`.
- Fleet's trust prompt is longer: it shows every value the trust covers
  (limits, each step's kind, model, effort, approval timeout and session,
  inputs, commands and each role's full instructions) and says when the
  workflow came with the repository, a link from the work tree included.
- A fleet workflow's wrapper `binary` inside the work tree or the data
  folder is trusted by its content: one that changed asks for trust again at
  the next run, and one that changes during a run fails its step without
  being launched.
- `octet fleet resume` refuses a run whose `run.json` differs from what the
  run started with (checked against a binding record kept beside the trust
  records), no longer hashes to what was trusted, or was never trusted in
  this data folder. Paused runs started by an older Octet cannot be resumed:
  stop them and start again.
- `octet fleet stop` now stops a run whose `run.json` was edited but still
  reads as a run record whose workflow agrees with the run's log, even when
  it cannot be checked against its binding record (missing, different or
  unreadable): it releases the run's claims on work trees (one on a work
  tree another run holds is dropped when a run next starts or resumes
  there), runs no git in the work tree the record names and prints no
  discard command. As before, `stop` is refused while a process of the run
  is alive or has not been released. A `run.json` that cannot be read as a
  run record (cut short, not JSON, a field missing or of the wrong type), or
  whose workflow contradicts the log, still fails `stop`; the fleet guide
  says how to clear such a run by hand.
- Fleet's snapshots switch off the filter drivers that the repository's own
  git config defines (local, worktree, included), naming each by the exact
  bytes git lists, so a name that is not UTF-8 is switched off too. A
  repository filter name that cannot be named exactly (one holding `=` or a
  line break) fails the snapshot rather than running. A driver the
  repository only marks `required` is made not required, in the snapshots
  and in the phone's reads. Fleet needs git 2.26 or newer, as phone git
  does: the snapshots list the config with `--show-scope`. With a
  repository's own driver switched off (git-crypt,
  `git lfs install --local`), the snapshots under `refs/octet-fleet/*` hold
  the unfiltered content: plaintext, and whole large files in the object
  store. A driver made not required also loses a `required` of your global
  config, so a failing program of yours for it lets a snapshot or a phone
  read go on with the unfiltered content.
- Fleet's snapshots run no hook from the repository's hooks folder or from a
  folder `core.hooksPath` names, in the work tree or a reviewer's clone:
  their git commands run with `core.hooksPath` set to `/dev/null`. A
  repository whose own git config sets a `hook.*` key fails the snapshot,
  and `octet fleet stop` of a run there, with a message that names the key
  (not its value) and says what to do if you did not set it; a hook of your
  own belongs in your global git config. For an ordinary key name (ASCII
  letters, digits, `.`, `-` and `_`) it shows the command that removes it,
  `git config --local --unset-all <key>`; for a name with any other
  character it shows no command, names the key with hidden characters as
  `\u{…}` tokens, and says to remove that key from `.git/config` by hand. A
  `hook.*` key in your own global config is yours and is left alone: a git
  that supports hooks defined in config runs it.
- A fleet workflow's `max_rounds` is at most 50 and `transient_retries` at
  most 20, and `--rounds` above 50 is refused.
- Fleet writes each prompt file new inside a reviewer's clone or an
  attempt's folder, never through a link the checkout holds. Other agents'
  documents, findings and failing output reach a prompt fenced as data, in
  fences their text cannot close. A vendor session ID read back from a run's
  log reaches the vendor only in a form that fits where it goes. A data
  folder inside the work tree is warned about at run start. On macOS an
  attempt marker counts only on a process of the same user as Octet, and a
  release build ignores `OCTET_FLEET_TEST_PAUSE_DIR`.
- The protocol gate's Antigravity `subagent` scenario passes as `unseen`
  only when `manage_subagents`' own output shows it waiting; the model's
  word alone is `unproven: model-reported`.
- The phone app draws every character of an approval as it runs: hidden
  characters show as `\u{…}` codes on the Permission card, in the Inbox and
  on the Lock Screen. A request holding one (tabs, emoji joined with
  zero-width joiners or variation selectors included) gets Review rather
  than Allow, can be allowed only once opened in full, and is left out of
  Allow all.
- Allow all on the phone asks first. It lists every request it will allow,
  says how many wait for review, and sends only what it listed when it
  opened; a request that arrives or changes while it is open is never sent
  by it.
- Pairing on the phone names the relay the link reaches its Mac through,
  and warns when that relay is new, an IP address or a local name, or when a
  new Mac has the name of one already paired. While two Macs share a name,
  each shows with its relay.
- A link the system opens in the phone app goes to the Inbox unless it is a
  well-formed pairing or approve link.
- The lock file takes the patched `rustls-webpki` 0.103.16 and
  `webpki-roots` 1.0.10, `serde_json` 1.0.157, `snow` 0.10.2,
  `curve25519-dalek` 5.1.0 and `rustix` 1.1.6, and the manifests require
  `snow` 0.10.2 and `rustix` 1.1.6. With `snow`, the phone link's cipher
  crates moved: `chacha20poly1305` 0.10.1 to 0.11.0, `chacha20` 0.9.1 to
  0.10.2, `poly1305` 0.8.0 to 0.9.1, `aead` 0.5.2 to 0.6.1 and `cipher`
  0.4.4 to 0.5.3 (with `inout` 0.2.6 and `universal-hash` 0.6.1 under them).
- `.gitignore` covers `.env*`, key and certificate files (`*.p8`, `*.p12`,
  `*.pem`, `*.pfx`, `*.jks`, `*.keystore`, `*.mobileprovision`),
  service-account keys and the app's generated `ios/` and `android/`
  folders. `SECURITY.md` says how to report a vulnerability privately.
- The release tag check fails when the tagged commit is not on
  `origin/master`, and `scripts/release-publish.sh` no longer replaces a
  release's existing assets: a re-run that meets one exits 1. The release
  script tests no longer depend on your git settings.

[0.1.0]: https://github.com/cartmancodes/octet/commits/master
