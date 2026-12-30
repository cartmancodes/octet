# Octet terminal UI

A native terminal application now runs against the official Codex, Claude,
opencode and Antigravity CLIs. The harness uses Rust only: no browser, HTTP server or Python runtime.
This is an interactive vertical slice, not the completed feature-parity release.

## Run

From the repository root, with the pinned Rust toolchain and a native linker:

```sh
make rust-build
./target/release/octet --engine demo
./target/release/octet --engine codex --cwd /path/to/project
./target/release/octet --engine claude --cwd /path/to/project
./target/release/octet --engine opencode --cwd /path/to/project
./target/release/octet --engine antigravity --cwd /path/to/project
```

`make tui-demo` builds and opens the offline demo. `make tui` opens Codex.
Vendor modes require the corresponding CLI on PATH and its normal login. Use
`--binary /absolute/path/to/cli` when needed. Octet does not read the vendors'
logins; the one key it holds is one you give it for Claude (see
[Sign in to Claude with your own key](#sign-in-to-claude-with-your-own-key)).
`--model MODEL` selects a model when opening the session. Antigravity's CLI is
`agy`.

Build on Linux to produce a Linux executable. For a user-level installation:

```sh
scripts/rust-env.sh cargo install --locked --path crates/octet --root "$HOME/.local"
"$HOME/.local/bin/octet" --engine demo
```

The install command deliberately omits `--force`: resolve any existing
`octet` binary before replacing it. The optimized executable can also be run
directly. A pushed `v*` tag builds archives for `aarch64-apple-darwin`,
`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, each with a
SHA-256 file, and attaches them to a GitHub release
(`.github/workflows/release.yml`). The tag must name `crates/octet`'s
version and its commit must be on `origin/master`
(`scripts/release-tag-check.sh`), the full checks run first, and a tag with
a `-` (`v0.2.0-rc1`) is published as a pre-release. A re-run never replaces
an archive: `scripts/release-publish.sh` stops at the first archive name the
release already has, before uploading anything, so a release left
half-uploaded is completed by hand.

`--effort LEVEL` sets the reasoning effort (see below). `--no-plugins` and
`--no-plugin-hooks` turn the vendors' plugins, or only their hooks, off (see
[Plugins and skills](#plugins-and-skills)). `--trust-workspace-config` lets
Antigravity load a workspace's `.agents` configuration, as it was when Octet
started, for one run (see
[Antigravity](#antigravity)). `--no-remote` keeps this session
off the phone hub (see [Phone app (hub)](remote-control.md#phone-app-hub)).

### Without the interface: print, JSON and RPC

These modes need no terminal, so scripts and other programs can drive a
session.

```sh
octet --engine claude --print "Summarise the README"    # the reply, on stdout
git diff | octet -p - --output json                      # every event, one JSON line each
octet --rpc                                              # JSON-line commands on stdin
```

- **`--print PROMPT` (`-p`)** runs one turn and writes the reply text to
  stdout; notices and errors go to stderr. The reply, every notice and every
  error go through the interface's cleaner, whether or not stdout is a
  terminal: escape sequences are removed (even split across chunks of the
  reply), and so are control and invisible formatting characters; tabs and
  line breaks stay. `--output json` is the raw form. `-` reads the prompt from stdin.
  The prompt is taken as given, so it may start with dashes
  (`-p "--help me"`); `--print=TEXT` works too.
  The exit code is 0 when the turn completes, 1 when it fails (or stdin
  cannot be read), 2 for a usage error (a bad option, an empty, over-long
  or non-UTF-8 prompt, a `--cwd` path that is not UTF-8), and 130 after
  Ctrl+C (SIGINT), which cancels the turn first (also if the vendor then
  stops). SIGTERM stops the session and exits 143.
  When Claude's turn ends with a background task still running, the run
  waits: Claude starts a turn of its own when the task ends, and the run
  exits after that turn (or 5 seconds after the last task ends, if none
  starts). Ctrl+C stops the wait.
- **`--output json`** writes every event as one JSON line in the journal's
  shape, `{"type": …, "data": …}`. A turn that runs ends with
  `{"type":"finished",…}`; a session that stops ends with `stopped`.
  In every JSON line (here and in `--rpc`), U+0080–U+009F, the bidirectional
  controls and U+2028/U+2029 are written as `\uXXXX` escapes, so a line shown
  raw in a terminal has no control for it to act on; a JSON parser reads the
  same string.
- **Approvals in print mode are denied**, with a note on stderr. For
  unattended runs choose the policy up front with `--mode auto` (the
  vendor's reviewer decides) or `--mode full-access`.
- **`--rpc`** reads one JSON command per line and writes events as JSON
  lines. Commands: `{"type":"prompt","text":…}`,
  `{"type":"answer","id":N,"allow":true|false}`, `{"type":"interrupt"}`,
  `{"type":"mode","mode":"auto"}`, `{"type":"effort","level":"high"}` (or
  `null` for the vendor default), `{"type":"compact"}` and `{"type":"quit"}`.
  `{"type":"effort"}` with no `level` is a question, like `/effort` alone: a
  `notice` names the reasoning effort in force and the levels on offer, and
  nothing changes (only `"level":null` resets it to the vendor default).
  Claude takes its reasoning effort at launch and `--rpc` cannot reconnect,
  so there `effort` with a level, or with `null`, is refused with an `error`
  line (`Claude takes reasoning effort at launch: start octet with --effort
  LEVEL`, and for `null` `… start octet without --effort for the vendor
  default`) and nothing is queued; the question still works. The offline demo
  answers any `effort` with a `notice` that it has no reasoning effort.
  `compact` runs the same compaction as `/compact`, as a turn of its own
  (journaled as the prompt `/compact`); a completed one ends with the event
  `{"type":"notice","data":"Context compacted"}` before `finished`. A
  provider that cannot compact refuses it with an `error` line: the offline
  demo at once, Antigravity in a session that lists no `compact` command as
  a failed turn. A `/compact` sent as a prompt's text is only text: Claude
  and Antigravity may run it as their own command, Codex reads it as a
  message, and none of them gets the notice. An approval arrives
  as an `approval` event with its `id`; unanswered, it is denied when the
  approval window ends. An `id` is never reused within one Octet process,
  across reconnects too, so an `answer` to an approval that is gone gets the
  notice `That approval is no longer active` and allows nothing else. A
  command that cannot be read gets an `error` line.
  Commands sent before the `ready` event, and prompts sent while a turn
  runs, wait their turn in order (up to 64), so a script can be piped in.
  An `answer` is sent at once (once `ready`), ahead of any prompt waiting
  for the next turn.
  At the end of stdin Octet finishes the waiting work, denying any approval
  it can no longer ask about, then exits 0, or 1 if a turn failed. `quit`
  exits 0 at once, even while the client keeps stdin open; RPC exits 1 if
  the vendor stops. SIGINT and SIGTERM stop
  the session cleanly, finishing its journal, and exit 130 and 143.

Every headless run is journaled like an interactive one, and shuts its
session down on every exit path, even when stdout or stderr has been closed
(`octet -p … | head`). If the session gives up on a reader that stopped
reading, the run says the turn did not finish (on stderr, or as an `error`
line) and the journal records why.

## Interaction

The warm charcoal background, muted crimson accents and amber approval state adapt
to narrow terminals; a Task sidebar (goal, what the agent is doing now, the
queue) appears from 112 columns, and F2 hides it. Engine, model and session are
in the header and `/session`. Under 30 rows the layout turns compact: a one-row
header (`◆ Octet · mode · engine / model  workspace   ● status · usage`, where
the workspace path takes the room left and is cut from its front, so the engine
and model always show), no vertical margin, and a standing hint, ` F1 help · Ctrl+C ×2 quit`. NO_COLOR is
respected. The minimum usable size is 38 columns by 12 rows.

| Key | Action |
| --- | --- |
| Enter | Send prompt |
| Alt+Enter, Shift+Enter, Ctrl+J | Newline (terminal modifier support varies) |
| Left/Right, Home/End | Edit by Unicode grapheme / move within a line |
| Up/Down | Prompt history, or vertical movement in a multiline draft |
| Ctrl+U | Clear draft |
| PageUp/PageDown | Scroll the conversation or approval details |
| Ctrl+End | Follow the latest output |
| Ctrl+O | Show or hide every tool call's detail |
| F2 | Show or hide the Task sidebar (from 112 columns) |
| Esc / Ctrl+C | Cancel the active operation. Ctrl+C also closes help or the palette, and clears a draft when idle |
| Ctrl+P | Command palette: type to filter it, Backspace edits, Up/Down choose, Enter runs (also offers Ctrl+G, `@`, `!` and Ctrl+O) |
| `@` | Mention a workspace file; a popup suggests paths as you type (Enter or Tab inserts, Esc closes) |
| `/model` | Model picker: Up/Down choose, Enter switches, Tab inserts the name, Esc closes |
| `/skills` | Skills picker: Up/Down choose, Enter or Tab puts `/name ` in the prompt (nothing runs until you send it), Esc closes it and clears its `/skills` line |
| Tab | Complete a path, or a `/command` at the start of the prompt |
| Ctrl+G | Write the prompt in `$VISUAL` or `$EDITOR` (default `vi`), run by the shell as git runs it: quote a path with spaces |
| Ctrl+X | Copy the last reply to the clipboard (same as `/copy`) |
| Shift+Tab | Cycle permission mode: ask → accept-edits → auto (on opencode 2.x, from `auto` back to `ask` by a reconnect) |
| F1 | Help |
| Ctrl+C twice | Quit, as in Claude Code: on an idle, empty prompt the first press shows "Press Ctrl+C again to quit", and a second within 1.5 seconds stops vendor children, finishes journal writes and exits |
| Ctrl+Z | Restore terminal and suspend; use the shell's `fg` to return |
| A / D / Esc in an approval | Allow once / deny / deny, once the keyboard has been quiet for 0.4 s with the dialog on screen; after other keys reached the dialog, Allow is `A` twice in a row (PgUp/PgDn read the full request; `A` waits until its last line has been shown) |

Bracketed paste preserves newlines and tabs without submitting them (a tab
shows as spaces to the next stop of four, and is sent as a tab). A rejected
oversized paste leaves the draft intact; a paste while a dialog is open is
dropped, with a hint. Approval requests are never answered by pasted text (a paste at
an approval or the pairing question counts as typing at it, below), and
answer keys count only once the keyboard has been quiet for 0.4 seconds with the
dialog on screen: the wait starts when it appears (again, after help, the palette,
an approval over the pairing question, Ctrl+G's editor, Ctrl+Z or a terminal too
small to draw it hid it), and every key that reaches it, a refused answer key
or a scroll key too, starts the wait again, so a sentence you were typing for the
prompt cannot answer it. An answer key carries no Control or Alt (Ctrl+A, Alt+A or
Ctrl+Y is typing). Once any key other than an answer key, PgUp/PgDn or Ctrl+C,
or an answer key refused because the keyboard was not quiet (an `A` at a request
not yet read to its end among them), has reached the dialog, it says "Keys were
typed here: Allow needs A twice in a row", and Allow then takes `A` twice with no
other key between, each after the quiet wait. With the keyboard quiet, an `A` at
a request not yet read to its end only shows "Read the whole request first"; it
does not mark the dialog typed into, so one `A` allows once you have read to its
end. Octet asks the terminal for focus reports: while the window is out
of focus a dialog counts as unseen, and when focus returns its next draw is a
fresh first view. Octet draws a frame at most one frame time (33 ms) after losing focus, and a dialog
drawn while the window is away is typed into once focus returns, so every dialog
open across a focus loss (longer than that frame) needs `A` twice (`Y` twice to
pair), as does one that first appeared while the window was away or one that gets
a key within 0.4 seconds of the return. A key or a paste while the
window is reported away counts as its return (a lost report never locks the
dialog). A terminal that sends no
focus reports (tmux forwards them only with `set -g focus-events on`) works as
if the window always had focus. A key of any kind in the two seconds before a dialog is shown,
first or again after it was hidden (a prompt you were typing, the key that answered the
approval before it, prose typed at an approval drawn over the pairing question, the key
that closed help, or the editor or shell Octet has just come back from), counts the same way, and so does typing at the approval it replaces in its last
two seconds; `D` and Esc still deny with one key. The pairing question asks the
same way: `Y` twice after typing, `N`, Enter or Esc once. Answers from the phone
keep their own guard. Approval expiration (120 seconds by default; `--approval-timeout SECONDS`
sets 10–3600), cancellation and unknown request types fail closed; requests too large to display completely are denied explicitly.
At most eight approvals wait at once; a ninth is denied with a notice. Claude
receives the reason with each denial (your refusal, the timeout, the cap), so it
can tell a refusal from a limit; Codex's decline carries no reason.
Allowing answers with the request's allow-once option only, never one that
allows for longer, even when the vendor offers one: when an opencode or
Antigravity request offers no allow-once option, Octet refuses it instead
(with its reject option, else by cancelling it) and says so. An Antigravity turn that ends while
an approval still waits denies it.
Vendor sandbox policy still applies. The vendor policy depends on the permission
mode below; this is not a promise that every vendor action raises a dialog.
When an approval starts waiting, Octet rings the terminal bell once and sends a desktop
notification (OSC 9). The bell passes through tmux and mosh to a phone app;
the notification reaches only a desktop terminal connected directly.

The prompt box, titled ` Prompt ` (` Next prompt ` while a turn runs), grows
with the draft: 4 rows when empty, up to 7 for a draft of four or more lines
(one more while the chips row shows), leaving the rest of the screen to the
conversation. One hint row sits under the draft: `Enter send · Alt+Enter newline · ↑ history · Ctrl+P commands`
when idle, and `Enter queue · Esc cancel turn · Ctrl+P commands` while a turn
runs; under 80 columns, `Enter send · Ctrl+J newline` (a phone rarely sends
Alt+Enter) and `Enter queue · Esc cancel turn`.
When the draft names only another provider's skill, the hint turns amber:
`Enter switches to {provider}, then runs /name`, or during a turn
`Finish the turn to switch to {provider}`. Above the hint a chips row
lists what will go with the next prompt: `+ ls (exit 0) · + image x.png ·
2 queued`.

A prompt starting with `!` runs the rest as a shell command in the workspace:
`!git status` shows the output in the conversation as a `SHELL` entry and
attaches it to your next prompt (the chips row shows
`+ git status (exit 0)`); `!!git status` shows it without attaching. The
vendor receives the output as a fenced block after your text; the
conversation and the journal show `[+ git status]`. Commands run with your
shell and your permissions, without an approval, with stdin closed. Each
keeps its last 32 KiB of output and stops after 10 minutes; Esc stops it
sooner. Attachments wait up to 32 KiB in total; Esc on an empty prompt
removes them. `cd` and `export` do not carry over between commands.

`@` inserts the path only; the vendor reads the file with its own tools.
The file list comes from `git ls-files` (tracked and untracked, not
ignored) or, outside git, a walk that skips hidden folders, `target` and
`node_modules`, up to 50,000 files and folders. A `git` that hangs is
stopped after 10 seconds and the walk used instead. That `git ls-files` runs
no program the workspace's `.git/config` names (`core.fsmonitor=false`),
takes no optional lock, and gets none of Octet's own `GIT_*` variables, as
the hub's git calls do. Ctrl+G's draft is written
to a file in a private (0700) folder of its own, removed with it. While the
editor is open, Octet keeps receiving the vendor's output and repaints when
you return; an approval that arrives meanwhile rings the bell and its timer
keeps running.

A `!` command's output is kept as a terminal would show it: a carriage
return starts a line over, so a progress counter keeps only its last state.
Attached output keeps its tabs. Commands run in their own session, without
access to Octet's terminal, so a credential prompt (git, ssh, sudo) fails at
once rather than drawing over the screen. A command, and everything it
started, is stopped when its session ends (a reconnect, `/new`, a quit).

Tab fills the longest common start of several matches and lists them in the
popup. It waits at most half a second for a folder listing, so a slow
network mount cannot freeze the screen.

`/copy` takes the turn's whole reply as the vendor sent it, tabs included.
It uses the OSC 52 escape. Inside tmux it needs
`set -g set-clipboard on`; mosh 1.4 and later pass it on; terminal and
phone apps vary in whether they accept it.

Commands: `/help`, `/model`, `/skills`, `/mode`, `/goal`, `/session`, `/new`, `/reconnect`, `/export [new-path]`, `/copy`,
`/remote-control`, `/queue`, `/steer`, `/effort`, `/fork`, `/compact`, `/image`, `/sessions`, `/resume`,
`/auth`, `/trust`, `/quit` (or `/exit`).
Help (F1) and the command palette (Ctrl+P) scroll when the screen is short;
in the palette, typing filters the list (by name or summary) and Backspace
edits the filter.
`/remote-control` reports whether the hub is running, whether the relay has
it, and how many phones are paired; it changes nothing. `/remote-control pair`
asks a running `octet hub` for a pairing link and shows it as a QR code and a
link for the phone app (it works once and expires after 10 minutes). When a
phone uses it, the screen asks `Phone shows 482 913? Pair "NAME" (ios)? [y/N]`:
check the code matches the one on the phone, then press `Y` (`N`, Enter or Esc
refuse). Its keys wait for a quiet keyboard as an approval's do, and after typing
at it, yes is `Y` twice in a row. It never starts or installs the hub; with no hub running it says to run
`octet pair` in a terminal, which does both. See
[Use Octet from your phone](remote-control.md).
The preview also supports persistent multi-turn goals through `/goal`.
Changing sessions or exporting requires an idle turn, and `/compact` a
connected one; a refused command explains why on the status line and its
line stays in the prompt box, to send again or correct. So does `/fork` where
it cannot fork (Antigravity, the demo, a session not yet named) and `/mode`
with a mode Octet does not know or while a switch is pending.

`/sessions`, `/export` and `/remote-control` run in the background: the
status line names the job, and replies, approvals and keys keep working.
One runs at a time; a second is refused with "Wait for: …" and its line stays
in the prompt box. A job outlives a reconnect (`/new`, `/reconnect`, `/model`,
`/fork`, `/resume`): it carries on and reports in the next screen. Quitting
waits up to 5 seconds for an export, so it is never cut short, and stops any
other job at once. `/export PATH` is relative to the workspace (`~/` is your
home folder); with no path it writes the journal's name into the workspace.
The export holds the whole conversation the screen shows: after a reconnect
that keeps it (`/reconnect`, `/trust`, `/model`, `/effort`, `/fork`), each
connection's journal follows the one before it, oldest first, every one
starting with its own `session` record (on a line of its own, even after a
journal that a crash cut off mid-record), and the notice says how many went
in. Each journal is copied as far as it reached when the export began, into a
new owner-only file; an existing file or link at that path is never written.
The journals are opened one at a time, so a conversation of any length can be
exported. An earlier journal that has been deleted or moved is left out, and the
notice says so; the connection in use must be readable, or the export fails and
leaves no file.

In the demo, a prompt
sent with `!` attachments (or by a goal) gets a reply that also shows the
full text a model would receive. `/approval-demo` exercises
the dialog in offline demo mode. Unknown preview commands return a visible error and leave the draft in place. A
prompt may start with a path such as `/usr/lib`; it is sent, not treated as a command.
`/reconnect` keeps the visible conversation and prompt history; `/new` clears them.
Keys typed right after either, even in the same burst as its Enter, reach the
prompt box of the session that follows. A reconnect that resumes the vendor
session (`/reconnect`, `/fork`, `/effort`, `/model` within a provider,
`/resume`) waits for the old CLI to exit before the new one starts; meanwhile
its notice shows at once and typing edits the draft. `/resume N` opens a fresh
screen instead, so while it waits the status line says "Waiting for ENGINE to
stop…" and every key waits for the new session. Ctrl+C twice quits
without opening the new session (once the old CLI is gone), and Esc does
nothing. Any other key waits, in order, for the new session.

## During and between turns

**The follow-up queue.** While a turn runs, Enter queues the draft instead of
sending it; the chips row shows `N queued` and the Task sidebar lists the
prompts under QUEUED. When the turn finishes,
the next queued prompt goes, with the `!` output and images attached when it
was queued. The queue holds 8 prompts. Esc or Ctrl+C cancels the turn and
drops the queue ("Dropped N queued prompts"), even a prompt sent the moment
before Esc that the vendor had not started. `/queue` lists it and
`/queue clear` empties it. An active goal's continuation goes first.

**Steering.** `/steer TEXT` adds TEXT to the running turn. Codex takes it
into the same turn (`turn/steer`). Claude, opencode and Antigravity have no
steering request, so the text is queued as the next prompt, and Octet says so;
for opencode, that prompt runs under a mode selected meanwhile. While a
cancelled turn is still stopping, `/steer` text is queued as the next
prompt too. With no turn running, `/steer` sends the text as a prompt.

**Reasoning effort.** `--effort LEVEL` at launch, or `/effort LEVEL` later;
`/effort` alone shows it and `/effort default` returns to the vendor's
default. Claude takes `low`, `medium`, `high`, `xhigh` and `max`, and Octet
refuses other levels for it. Codex's levels depend on the model, so any
word is passed on and Codex decides. opencode's levels depend on the model
too (its variants: `opencode/deepseek-v4.1-flash-free` offers `low`, `high`
and `max`; some models offer none), and Octet refuses a level the model
does not list, naming the ones it does. A `/model` switch to a provider that
does not take the level falls back to its default, with a notice.
Codex takes it with each turn, so a change applies from the next turn.
Codex keeps a turn's level for the turns after it (and in the thread, for
`--resume`), so `/effort default` sends the level Codex picks itself: the
`model_reasoning_effort` of its config, else the model's own default. A
resumed or forked Codex thread with no level chosen sends that level with its
first turn too, and is ready once Octet has read it. Codex keeps a level the
model refused, too, and its compaction names none, so before `/compact` Octet
sets the level in force on the thread (`thread/settings/update`) when the
thread may run at another. If Codex refuses that, the compaction goes on
anyway and a notice says so ("Codex did not set reasoning effort high for the
compaction (…); it runs at the thread's level").
opencode 2.x lists `default` among a model's levels; Octet takes it as the
model's default, which `/effort default` sends, and never shows or offers it as a
level.
opencode sets it in the open session: `--effort` once the session opens,
after the model and before the first prompt (a level the model does not
list is dropped with a notice and the session goes on), and `/effort` at
once; `/effort default` goes back to the level the model started at. A
model's level can reset when the model changes, so Octet sets it again at
connect when the new model lists it.
Antigravity's levels depend on the model too, and some models list none. It
sets the level in the open session like opencode: `--effort` once the session
opens, after the model and before the first prompt (a level the model does not
list is dropped with a notice and the session goes on), and `/effort` at once,
refusing a level the model does not list and naming the ones it does ("This
Antigravity model takes no thinking level" for a model with none);
`/effort default` goes back to the level the model opened at.
Claude takes it at launch, so a change reconnects to the same session (in
`--rpc` there is no reconnect: start with `--effort`). The
level carries across `/model`, `/new` and `/reconnect`.
`/effort` alone names the level in force and the levels on offer. On opencode
and Antigravity that is what the vendor reported for the current model
("Reasoning effort: high, the model's default. Antigravity's model
gemini-helium takes low, medium, high or xhigh."); before it has reported them,
and on Codex and Claude, it names the level Octet set (else the vendor
default) and the levels Octet knows the provider takes.

**Fork.** `/fork` continues this conversation in a new vendor session and
leaves the original as it was (Codex `thread/fork`, Claude
`--resume ID --fork-session`, opencode `session/fork`; Antigravity cannot fork,
and `/fork` says "Antigravity cannot fork a session"). The transcript
stays on screen and the new session's ID replaces the old one. "Forking
from X…" shows at once; "Forked from X into Y" once the vendor names the
new session. It needs an idle session that the vendor has already named.
opencode names the fork as it opens. Claude names the fork with its first
turn; a reconnect before then (for example `/effort`) forks again, so the
original is never written to.

**Compaction.** `/compact` asks the vendor to compact its context (Codex
`thread/compact/start`, Claude's own `/compact`, and opencode 1.x's `/compact`,
which summarizes the session although opencode does not list it among its
commands; opencode 2.x lists it, and Octet refuses it there with every other
command). Antigravity's `/compact` is sent only when its list of commands
for the session holds `compact`; otherwise the turn fails with
"Antigravity does not offer compaction in this session" and nothing is sent.
It runs as a turn: its output streams as usual and Esc cancels it.
Once it completes Octet notes "Context compacted", as Codex compacts without
a word.

**Images.** `/image PATH` attaches an image to the next prompt; the prompt
box's chips row shows `+ image name.png` (or `+N images`). PNG, JPEG, GIF and WebP
are accepted, by extension, up to 5 MiB each and 4 per prompt. A relative
path is in the workspace, `~/` is your home folder, and a path dragged in
from Finder (quoted, or with `\ ` escapes) works as typed. Codex receives
the file's path and reads it itself. Claude, opencode and Antigravity
receive the bytes inside the prompt, which limits each image to 3.75 MiB and a prompt's images to
5.25 MiB together; `/image` refuses more. The bytes are read when the prompt
is sent; if a file has gone or grown past the limits by then, the turn fails
with a message and the session carries on. Up recalls a prompt together with
the images it was sent with (unless the prompt you are writing has images of
its own, which stay attached); a failed `/image` leaves the line in the prompt
box to correct. The transcript and journal show `[+ image name.png]`,
never the image. Esc on an empty prompt drops attached images and `!` output.

**Tool activity.** A run of tool calls is one transcript entry, not a line
per call. Collapsed, it reads `▸ Read 3 files · Ran 1 command   Ctrl+O
details`; while a call runs it shows `… Bash cargo test`. A failed call opens
in amber: `✗ Bash …` with the last 8 lines of its output and `+N more lines ·
Ctrl+O` when there are more. A call still running when its turn ends (cancelled
or otherwise) is marked `· stopped`. Ctrl+O shows or hides the detail of every call at once.

**Approvals.** The dialog leads with what is being asked: the action (for
example `Edit 2 files`), the command as `$ command`, the files (five at most,
then `+N more`), `in {cwd}` (for Antigravity and opencode, the folder the
request's input names, as opencode's `workdir` or Antigravity's `Cwd`, or for
opencode the one its tool call last named when the request names none, taken
from the session's workspace when relative; else the session's workspace.
opencode 1.18.25 sometimes asks before it names a command's `workdir`; that
approval names the session's workspace although the command runs elsewhere),
and `Allows: This request only, once`. A Codex command approval names the
folder Codex sends with it. Codex's file-change request names no folder, so
its approval names the session's folder, as Claude's approvals do. Below
that, under the heading "Full request · PgUp/PgDn", is the complete request as
the vendor sent it, then the keys row. A run of more than eight characters that
draw as blank or as nothing (any whitespace, the Braille blank U+2800, the
Hangul fillers, escaped tokens) shows as a count, in the command and in the full
request, each stretch of one kind in order so nothing is lost, always in brackets
so where a count ends never depends on the text after it: `[␠×6000]` for one
kind, `[␠×100 \u{a0}×100]` for a hundred of each, `[␠ \u{a0} ␠ \u{a0}]` for the two
alternating. Text that only looks like a token (`\u{65}`, written by the agent) is
text and never counted. In the full request an indentation of up to 40 spaces
stays as it is, and three or more lines in a row that are empty or hold only
whitespace show as one `(N blank lines)` row; a line with anything else, an
escaped token included, is always drawn. A command of more
than three lines ends with `… N more lines in the full request`; a lead cut to
fit a small window says so. When the full request does not fit, its heading
says how many lines are below (`Full request · 67 more lines · PgDn`), the box
keeps eight rows where the window has room, PgUp/PgDn move by the rows shown (eight
at most, so none is skipped), and `A` does not allow until the request's last line
has been on screen, with a hint saying so; `D` and Esc always deny. No character of what you are asked
to allow is dropped: in the action, the command, the files, the folder and the
full request, every control character (C0, DEL, C1, ESC), U+2028/U+2029 and every
Unicode default-ignorable character (zero-width and bidirectional controls,
variation selectors such as U+FE0F, Hangul fillers, tag characters and the like)
and every other format character (such as the interlinear annotation marks
U+FFF9-FFFB and the Arabic number signs U+0600-0605) shows as an escaped token such as `\u{9d}`, the form fleet's trust prompt uses; a
line break in a command stays a line break. Headless, the denial warning names the
action and the whole command on one line, shown the same way (a line break as
`\u{a}`).

**Scrollback.** Scrolling up with PageUp/PageDown stops following: the text
stays where you put it, and when new rows arrive below, the conversation's
bottom border says "New output below · Ctrl+End follows". Ctrl+End returns to the
latest output.

## Permission modes

`--mode MODE` at launch, `/mode MODE` at runtime, Shift+Tab to cycle. The default
is `ask`; the mode is not remembered between launches but is kept across
`/model`, `/new` and `/reconnect`. It is the mode the last provider confirmed, so
one that refused your choice (Claude's `auto` on Haiku) passes its own on. A
switch to another provider (`/model`, or `/resume` of another provider's
session) notes the mode it asks the new provider for, which that provider
confirms once ready (the header then shows the mode it took), and when that is
not the one you last chose, says so ("Asking opencode for ask, not auto as you
last chose").

A session that has stopped, with any provider, cannot switch live: there
`/mode MODE` reconnects to the same session in that mode (a new one if there is
none to resume yet), with every check of a start made again. It does
so for `ask`, `accept-edits` and `auto`; `full-access` is refused until the
session is connected. While a turn is running, a mode change that needs a
reconnect is refused. Shift+Tab does not reconnect a stopped session, except
on opencode 2.x to leave `auto` (see below).

Full access carried to another provider is a warning: "Full access carried to
Claude: no permission checks. /mode ask to turn them on". `/mode` alone shows
the table for the current provider. The header shows the selected mode; during a Codex or opencode turn
it also shows the running mode when a change is waiting for the next turn.

| Mode | Claude | Codex (sandbox · approval · reviewer) | opencode (agent) | Antigravity (mode) |
| --- | --- | --- | --- | --- |
| `ask` | `default` | workspace-write · untrusted · user | `octet-ask` (subagents off) | `default` |
| `accept-edits` | `acceptEdits` | workspace-write · on-request · user | `octet-accept-edits` (subagents off) | `accept-edits` |
| `auto` | `auto` (Claude's classifier) | workspace-write · on-request · `auto_review` | `build` (opencode's own permission settings) | `auto` (Antigravity's own checker) |
| `full-access` | `bypassPermissions` | danger-full-access · never · user | `octet-full-access` | `default` with `toolPermission` set to `always-proceed` |

`auto` hands approval decisions to the vendor's own reviewer; Octet never
allows a vendor approval by itself (on opencode 2.x it refuses a few; see below). When you deny an opencode 2.x approval,
opencode stops the turn there; Octet shows it finished, as on 1.x, not
interrupted. opencode's `ask` and `accept-edits`
agents turn subagents (its `task` tool) off: opencode runs a subagent under
an agent of its own that would not ask, and opencode 1.18.25 never passes a
subagent's approval requests on to Octet.

On opencode 2.x both agents also turn off every tool whose one approval sets
more running than you are asked about, or that acts without asking: scripts
(Code Mode's `execute`; the tools a script would call are then offered one by
one, each asking under its own name), starting, prompting, moving or stopping
another session, opencode's own API, copying to or forwarding ports between machines,
Console watches, and creating, changing, pausing, resuming or deleting an
automation (listing them too needs no approval and still works). Creating a
git worktree can run the project's start command, so Octet refuses that
request itself in both modes, with a notice. In `accept-edits` on 2.x an edit
outside the workspace asks, and so does removing a worktree. opencode counts
that as an edit and has no rule for it alone, so Octet lists the worktrees
inside the workspace (`.worktrees/x`, say) with git as the session starts, and
has opencode ask for each. One that appears inside the workspace after the
session started, that belongs to another repository there, or that opencode
names through a symbolic link inside the workspace, is removed in
`accept-edits` without asking, the uncommitted work in it included; so are all
of them when git cannot list them, which Octet then says. In `ask` every
removal asks. `auto` and `full-access` keep all of these. Without asking, both agents
may still read files, load a skill, list models, worktrees and automations, and
have a text classified by a model. They may also list MCP resources without
asking; reading one asks.

opencode 2.x keeps the approvals you answer "always" in opencode itself, per
project, and applies them to every agent: `touch *` after one `touch`, any
file after one edit. A session Octet starts in `ask` or `accept-edits` ignores
them, for as long as it runs (so also after a switch to `auto`, where opencode
then asks for whatever your own settings ask for). One started in `auto` keeps
them.

A setting of yours can undo that: a policy in your own opencode configuration
that allows `experimental.permission.save` (in `policies`, or in
`experimental.policies`) wins over Octet's. So before a 2.x session starts in
`ask` or `accept-edits`, Octet has opencode print the configuration it loads
(`opencode debug config --standalone`), and does not start it when such a
policy is there, naming its file, or when opencode gives no answer.

An opencode 2.x session can also carry permissions of its own, given through
opencode's API or by `opencode session import`, and those win over any agent's.
So before Octet opens an existing 2.x session in `ask` or `accept-edits`
(`--resume`, `/resume`, a fork, a reconnect, or from the phone), it has
opencode print the session (`opencode api --standalone session.get`, about
half a second, 20 s at most) and does not open one that has any, whatever they
say, or that opencode does not print. Start a new session instead, or resume
it with `--mode auto`, where opencode's own rules apply.

Octet looks once, as opencode starts: a policy or a session's permissions
added while it runs are not seen. In `auto` the model could add either without
asking, so on 2.x a session that started in `auto`, or that you switched to it,
goes back to `ask` or `accept-edits` only by a new connection, with those checks
made again. The interface makes it by itself, for `/mode`, Shift+Tab and the
phone: it reconnects to the same session, as it does to leave full access, once
no turn is running. A session it then refuses can go back with `/mode auto`.
`--rpc` cannot reconnect: there Octet refuses the switch and names the options
that resume the session in that mode.

opencode's slash commands and skills run in ways those agents cannot see,
so in `ask` and `accept-edits` Octet checks each one before it sends it,
against the definition opencode would run. opencode 1.18.25 loads its
commands and skills once, when the session opens, and runs that copy for the
rest of the process: a command or skill file edited afterwards, by you or by
opencode's own tools, changes neither what opencode runs nor what it lists.
So Octet reads the definitions once too, as opencode lists them, in every
mode, with `opencode debug config` and `opencode debug skill` run with the
session's own launch settings in its workspace (at most 20 s), and checks
every command against that reading for the rest of the session; it reads
them again only if opencode lists different commands, once the list has
stayed the same for 200 ms (opencode lists them again as MCP servers
connect). A list that keeps changing restarts the reading for at most 2 s;
past that the reading under way runs to its end, and is not trusted if the
list changed meanwhile. A command sent before the reading is done waits for
it ("Checking /name against opencode's definitions…"); the session goes on
meanwhile, and Esc cancels the command.

The check emulates how opencode 1.18.25 expands and runs a command, so it
holds only for the opencode 1.x versions Octet has verified (1.18.25). opencode
updates itself; when it reports another 1.x version at connect, Octet says so
once, and in `ask` and `accept-edits` sends no command or skill at all: plain
prompts still work, and `/mode auto` runs commands under opencode's own
settings. The one exception is `/compact` while opencode lists no command of
that name: opencode then runs its own summary, with no expansion and no
shell, so Octet still sends it. `docs/rust/protocol-gate.md` says how a new
version is verified.

opencode 1.x and 2.x start and behave differently, so at every connection
Octet first asks the CLI for its version (`opencode --version`, for at most
10 s). A version it cannot read counts as 2.x. opencode 2.x serves the folder
it starts in, the workspace, and takes no `--cwd`.

On opencode 2.x Octet sends no command or skill in any mode, `/compact` included
(2.x lists it as a command): 2.x answers a command at once and runs its turn
afterwards, and nothing in the protocol marks where that turn ends, so Octet
could neither show it, cancel it nor hold the next prompt for it. It says so
once at connect, on a verified 2.x (2.7.0) too ("Octet cannot yet follow a
command's turn on opencode 2"), and again, in place of the turn, for each one
you send; plain prompts work. A prompt that starts with `/` and a word counts as
a command, a path such as `/etc/hosts` included, and a space before it changes
nothing. The refusal says how to send such text: begin the prompt with another
word. The checks described here are 1.x's: Octet does not read a 2.x's commands
and skills. The one `opencode debug` it runs there is
`opencode debug config --standalone`, for the policies, before a session starts
in `ask` or `accept-edits`.

Under Octet's launch settings opencode takes commands from your own
configuration (`~/.config/opencode` and `~/.opencode`: `opencode.json`,
`command/`, `commands/`, skill folders; `OPENCODE_CONFIG`,
`OPENCODE_CONFIG_DIR`, `OPENCODE_CONFIG_CONTENT`), from plugins and MCP
prompts, and from skills in `~/.claude/skills`, `~/.agents/skills`, and the
workspace's own `.claude/skills` and `.agents/skills` (up to the repository
root). It does not read the workspace's `opencode.json` or `.opencode/`
folder. Octet does not send a command that:

- names an agent other than the mode's (`agent: build`, say), whose
  permissions would apply instead of the mode's;
- runs as a subagent (`subtask: true`, an agent that is a subagent, or the
  built-in `/review`);
- would run shell before any permission check: opencode runs each
  `` !`cmd` `` of a command's text in its shell first, so a `` !` `` in its
  template, in a skill's text, or put there by its arguments refuses it.

It also does not send one it cannot check: a command with no definition it
can read (an MCP prompt), one opencode lists differently from the
definition Octet read (an MCP prompt of the same name takes a command's
place), or any command when the definitions cannot be read. A reading that
failed is tried once more when a command needs it, but not after a turn
has run in `accept-edits`, `auto` or `full-access`, where opencode edits
files without asking: the files may then differ from what opencode loaded.
For the same reason a reading made while such a turn was sent is not
trusted: a prompt sent in `auto` or `full-access` while the reading made at
connect still runs leaves it untrusted, so after a later switch to `ask` or
`accept-edits` every command is refused until `/reconnect`. In both cases
`/reconnect` starts opencode, and the reading, afresh. The turn then fails
with the reason, and nothing reaches opencode;
`/compact` (1.x's own summary) needs only to not be one of your commands.

What this does not catch: a file changed in the seconds between opencode
loading it and Octet reading it by anything other than an `accept-edits`,
`auto` or `full-access` turn (your editor, another program); plugin code,
including a plugin's `command.execute.before` hook, which runs outside these
checks; and an MCP prompt with the same name and description as a command.
Should a subagent still start, Octet cancels the turn as soon as opencode
reports it; by then opencode has started it. opencode 2.x also reports a
subagent the model tried although it is off, and then refuses it itself: the
turn goes on after that. Octet cancels the turn when that subagent completes or
shows output instead, or when no refusal has come within 2 seconds of the call
being made; until then one that did start has been running. The time the model
takes to write the call does not count, as nothing runs before the call is
made. A plain prompt runs no shell. In `auto`, opencode's
own permission settings decide; a subagent whose own settings ask then waits
unseen (in `auto` and in `full-access`, where its own agent's settings
apply), so when a turn goes quiet for 10 s after a subagent starts, a notice
says it may still be working, or waiting for a permission Octet cannot show
(Esc cancels).
Reading files proceeds in `ask` and `accept-edits`,
except `.env` files (not `.env.example`), which ask as in opencode's own
defaults. Codex has no edits-only mode, so
`accept-edits` is its closest analogue: in-workspace edits already proceed under
workspace-write, and the model asks only to escalate.

`ask`, `accept-edits` and `auto` switch live, except from `auto` back to `ask` or
`accept-edits` on opencode 2.x, which reconnects (see above). Claude applies the change
immediately, even mid-turn, and so does Antigravity, once it confirms the
switch; Codex and opencode apply it from the next turn
(opencode sets the session's agent at once but runs each prompt under the
agent it started with). For example, `ask → auto next` means the running
Codex or opencode turn still uses `ask`. Codex steering
messages continue that same turn and do not apply the change. Wait for the turn
to finish, or press Esc and then send a new prompt to use the selected mode.
With opencode, a prompt sent while a switch made between turns is still
unconfirmed waits for opencode's answer, with a notice, so it runs under
the mode the header shows. If opencode does not confirm within 10 seconds,
the mode opencode runs is unknown: that prompt, and any sent before
opencode answers, is not sent, with an error saying so. A late answer
settles it and prompts run again; `/reconnect` resumes the session, with
its model, in the mode the header shows. Antigravity holds and refuses prompts
the same way, because it answers requests in no fixed order.
An already-open approval still needs your answer. A change Claude
refuses (for example, auto mode unavailable for the account) leaves the previous
mode in place with a notice; one Claude does not confirm within 10 seconds is
reported as unconfirmed, and a late confirmation is still applied. At connect
the header shows the mode the vendor reports, with a notice if it differs from
the one requested. `full-access` is never reached by Shift+Tab: type
`/mode full-access` on an idle session, which reconnects to the same vendor
session with all checks off. Leaving it reconnects again. A session that has
stopped can leave it, but not enter it.

### Antigravity

Antigravity runs as `agy acp`. It uses the Google account you signed in to with
`agy`; Octet never reads its credentials, and when Antigravity is signed out
the session stops with "Sign in to Antigravity first: run `agy`", followed by
Antigravity's own message. What the real CLI answers when signed out has not
been confirmed: Octet gives that hint when opening the session fails with
error code -32000, or with a message that mentions signing in, logging in or
authentication.

When the account's quota has run out, Antigravity answers a prompt with a
one-line notice as its reply ("⚠ Individual quota reached. Please upgrade
your subscription to increase your limits. Resets in …", seen with 1.5.21)
and ends the turn as usual; nothing else on the wire marks it. Octet still
shows the text, and fails the turn with it as the error, so `--print` exits 1
and `--rpc` sends an `error` before `finished` `failed`. Octet can go only by
the text, so the rule is narrow: the turn's whole reply must be one short
paragraph (at most 300 bytes) that starts with `⚠` and says "quota reached",
with no tool call in the turn. A reply that mentions a quota, or says more,
is an answer.

Octet starts `agy acp` with a settings folder of its own, `antigravity/review`
(`antigravity/proceed` for `full-access`) in the journal directory. Its
`settings.json` is built from your `~/.gemini/antigravity-cli/settings.json`,
read-only and up to 1 MiB, without the keys that would skip permission
requests (`agentMode`, `permissions.allow`) and with `toolPermission` set to
`request-review` (`always-proceed` for `full-access`); every other key stays (a
`permissions` that is not an object is dropped too, and so is any key, at the
top or inside `permissions`, whose name is not plain ASCII, since Antigravity
could read it as one of the keys Octet removes; a notice says how many). A file Octet cannot use is
left out with a notice, and the session runs without your own settings. Octet
never writes to your Antigravity settings, and a journal directory inside
`~/.gemini` is refused. Antigravity takes the folder's name relative to its
own data folder (`~/.gemini/antigravity-cli`), so Octet names it by climbing
to the root first: 32 `../`, then the folder's absolute path without its
leading `/`. Antigravity keeps its own `cache` and `log` folders inside the
settings folder of the mode in use (checked against Antigravity 1.5.5, 1.5.21
and 1.6.6 for `antigravity/review`). The model list is fetched in
a scratch home Octet makes under the journal directory and removes afterwards,
so listing models adds no session to Antigravity's history.

The modes mean this. `ask`: Antigravity asks before commands and edits.
`accept-edits`: edits run and commands ask. `auto`: Antigravity's own checker
decides, and Octet's check below does not cover it. `full-access`: no
permission checks. `/mode` shows each description. Octet has not checked
MCP tools: whether a tool from a trusted `.agents/mcp_config.json`, or from
an MCP server you set up for all workspaces, asks first in `ask` or
`accept-edits` is unknown, and the check below does not cover such a tool.
In `ask` and `accept-edits`, a subagent must ask for what the mode makes
Antigravity ask for. Depending on the Antigravity version, its request either
comes to Octet as an approval whose action starts "Subagent:" ("Subagent: Run
a shell command"), as on 1.5.21 and 1.6.6, or waits unseen and does not run,
as on 1.5.5. Octet says so once per turn when Antigravity starts a subagent.
On 1.5.21 (2026-12-19) and 1.6.6 (2026-12-31) this was checked for a
subagent's command in `ask` and `accept-edits` and for its edit in `ask`; in
`accept-edits` its edit ran without asking, as the mode allows, and
Antigravity reported no tool call for it, so Octet shows none. Octet answers a
subagent's request only while the turn runs. One that arrives after the turn
has ended is rejected, with a notice that Antigravity asked for a permission
outside the running turn; in every run checked, the turn waited for its
subagent.

Octet checks that Antigravity asks, and the check comes after the fact: once
a call has run without asking, Octet cancels the turn. This applies to a
command in `ask` or `accept-edits`, and to an edit (a delete and a move count)
in `ask`. Octet then says what ran ("Antigravity ran a
command without asking while Octet shows ask: …"), and sends nothing more in
that session: later prompts fail unsent and say to start a new session. What
ran cannot be undone. A call is judged by the loosest mode in force while it
ran, and a turn with more tool calls than Octet can track (1024) is stopped in
those modes. The check was made against `agy` 1.5.5, 1.5.21 and 1.6.6 (1.6.6 on
2026-12-30 and 2026-12-31); for another version Octet shows one notice the
first time it connects to that version, saying so and that it will still
cancel the turn if a command or an edit runs unasked. A
reconnect, `/new`, `/model`, `/trust` or `/resume` in the same Octet process
does not repeat it, so only the journal of the session that first connected
records the notice.

Antigravity has a `plan` mode of its own that Octet never selects. If
Antigravity moves itself to a mode other than Octet's, Octet says so ("Antigravity
moved to its plan mode. Octet sets ask back before the next prompt") and sets
its mode back once no turn runs; the header keeps Octet's mode throughout. A
move to a looser mode during a turn cancels the turn, and Octet sets its mode
back at once. If Antigravity does not go back, the session stops.

Antigravity loads a workspace's `.agents/` configuration: `hooks.json`,
`mcp_config.json` and the files under `plugins/`. A hook runs a command with
no approval request, so Octet starts Antigravity in a workspace with such files
only once you trust them. Without that, the session does not start and names
the files. Octet checks the folder it starts in and every folder above it up
to the repository's top (the nearest folder with a `.git`), or up to the
filesystem root outside a repository, since Antigravity may load a parent's
`.agents/` too (not verified with a real `agy`). A `.git` entry of any kind,
folder or file, ends the walk, so a submodule's or a linked worktree's top
is its own top. Outside a repository, a folder inside your home folder is
checked up to, but not including, the home folder, whose own `.agents/` is
yours, as long as the home folder is your own: owned by you, with no write
permission for its group or others (with `HOME=/tmp`, say, the walk goes
on to the root). Starting in the home folder itself checks it and walks on
to the root. A folder above whose configuration Octet cannot check (a
file it cannot read, or past the limits below) cannot be trusted, so
Antigravity does not start below it: the refusal names the folder and the
reason, and you start Octet in a folder outside it or bring that folder's
`.agents/` within the limits. Each folder is trusted on its own: a refusal
for a folder above names it, and you trust it by starting Octet in that
folder and typing `/trust` there; `--trust-workspace-config` covers every
checked folder as it was at the start. `/trust` records the workspace (its
path and a fingerprint of the
files) as trusted, in `antigravity/trusted-workspaces.json` beside the
journals, and reconnects; it is refused during a turn and for another
provider. `--trust-workspace-config` trusts, for one run (`--print` too), the
files as they were when Octet started, and records nothing; a workspace with
none at the start is trusted only while it has none. Octet checks the files
again before every prompt: if they changed since the session started, the
prompt is not sent, whatever was done before it. Every later connection of
that run is refused too while the files differ from the start, flag or not:
`/reconnect`, `/new`, `/model`, a mode change to or from `full-access`, any
`/mode` on a session that has stopped, and the phone's model change and `new`.
On a running Antigravity session a switch between `ask`, `accept-edits` and
`auto` does not reconnect, so it is not refused; the next prompt still is.
`/trust` is the only way to accept a later change (or quit and start Octet
again with the flag). A workspace without these files needs no trust. The phone cannot trust a
workspace.

Trust covers those configuration files, not the scripts or programs a hook or
an MCP entry runs: such a script outside `.agents/plugins/` can change
without Octet noticing, and in `accept-edits`, where edits proceed, an edited script
runs on the next prompt. Octet reads at most 2,000 entries under `plugins/`,
folders nested at most 16 deep, and 64 MiB of configuration in all. Past
those limits Octet cannot check the workspace, and Antigravity cannot start
in it, with `--trust-workspace-config` too: the check fails before the flag
is looked at.

Octet does not offer `/fork` for Antigravity or `/steer` (the text is queued as
the next prompt). Usage shows a token count, not a cost. Skills are
Antigravity's slash commands, and thinking levels come from the model
(`/effort`, above).

## Switch models and providers

```text
/model                         Pick a model with Up/Down; Enter switches to it
/model list                    Show model details and every provider's models
/model list 2                  Show the second page of the list
/model MODEL_NAME              Select a model; switches provider if another lists it
/model refresh                 Fetch the other providers' model lists again
/model codex MODEL_NAME        Select a Codex model
/model claude MODEL_NAME       Select a Claude model
/model claude/MODEL_NAME        Equivalent provider-qualified form
/model default                 Use the current provider's default model
/model codex                   Switch to Codex with its default model
```

Use a model name supported by your installed vendor CLI and account. Octet
passes the name to that CLI; it does not maintain a hard-coded catalog or guarantee
that every name is available. Vendor errors remain visible in the conversation.
A text that cannot be a model name is refused before any reconnect, by `/model`
and by `--model` alike: one that is empty, over 256 bytes, has spaces or control
characters, or starts with `/` (a mistyped command, as in `/model /bogus-id`)
or `-` (an option, as in `--model -v`).

Model changes require an idle session. Changing models within one provider
reconnects with the existing vendor session ID. Switching providers starts a new
vendor session, so Octet carries the conversation across: your next prompt goes
to the new provider with a transcript of the conversation shown so far, and a
notice says how much went ("Carried the earlier conversation to codex (3 turns,
2.1 KiB)"). You still see only what you typed.

The transcript holds your prompts, each reply labelled with the provider that
wrote it, one line per tool call and one line per `!` command (`$ cmd · exit 0`).
It leaves out Octet's own notices and errors, image bytes, and the full output of
tools and `!` commands. It is at most 64 KiB: the newest turns are kept, your
first prompt always stays, and a marker says how many turns between them were
dropped. It then lives in the new vendor's own history, so `/reconnect`,
`/effort`, `/fork` and `/compact` keep it. If the first send is refused, the next
prompt carries it instead. opencode never gets it with a slash command or
skill: opencode puts a command's text into the command's template and runs
every `` !`cmd` `` in the result through its shell before any permission check,
and the transcript holds replies and tool output. The command runs without it,
a note says so, and your next plain prompt carries it. A same-provider switch resumes the vendor session and
carries nothing; `/new` starts fresh, and `/resume N` reopens that session's own
history. Earlier messages and prompt history remain visible, and the previous
journal is retained; the new connection writes a new journal.
The header and sidebar show the provider-reported name and full ID where space
permits. Where two list entries share an ID (Claude's `default` and `opus`), they
name the one you chose. `/session` and `/model` print complete, scrollable details: requested
selection, catalog ID, confirmed session model ID, name and description. An alias
or default is marked unconfirmed until the runtime reports the active model. A
resumed session asked for no model runs on its own, which Claude names only with
the first turn: until then the header says "the resumed session's model".
Names unavailable in the catalog are explicitly marked as not reported.

`/model` lists every provider's models in one list, the current provider's
first; each entry names its provider and the line that selects it. A bare
`/model NAME` goes to the provider whose list holds NAME (`/model opus` from
Codex switches to Claude, carrying the conversation as any provider switch
does); a name in no list goes to the provider whose listed IDs share its
leading word (`gpt-5.5` to the provider listing `gpt-…` models), else to
the one listing it after a `sub/` part (`glm-5.3-flash-free` to opencode's
`opencode/glm-5.3-flash-free`), else stays with the current provider as a
custom ID. Antigravity also lists some Claude and GPT models: a bare name
another provider lists too goes to that provider, unless Antigravity is the
current one, and `/model antigravity NAME` or `/model antigravity/NAME`
picks Antigravity's copy. From another provider, Antigravity takes a name it
does not list by its leading word only for its own Gemini models
(`gemini-…`): with Claude's or Codex's list missing, `claude-…` or `gpt-…`
stays with the current provider rather than going to Antigravity. Nor does it
take a name the current provider lists after a `sub/` part
(`anthropic/claude-sonnet-4-6` on opencode). `default` is always the current
provider's, and the explicit forms (`/model codex X`, `claude/X`) work as
before. A model the provider refuses when the session connects (a typo, or
one opencode does not list) stops the session with an error naming the model
and the provider's reason, as `--model` does in `--print` and `--rpc` (exit
1): Octet never runs your prompts on the provider's default instead. Claude
and Codex take any model at connect and refuse it only when a turn uses it
("There's an issue with the selected model …", "The '…' model is not
supported when using Codex with …"); that refusal stops the session the same
way, reported once, as an error and not as the reply. Both stop it only
before the model has answered on the connection (for Claude a reply, a
streamed event or a tool's result; for Codex a completed turn): after that,
such a refusal fails that turn alone. A
local command such as `/context` does not confirm the model. Claude names the model it was asked for
before it tries it, so its `model_selected` event comes once Claude has
answered with that model, not before. When Codex's full model list, hidden
models included, does not hold the session's model, Octet says so
once at connect, naming the model and where it came from (`--model` or
`/model`, the model Codex resumed a thread on, or Codex's own config default
when none was given); the model is
still used, since Codex may take a model it does not list. Models Codex marks
hidden count as listed but, as in Codex's own picker, stay out of the model
picker.

On opencode 2.x, a model set in a session becomes the one opencode starts its
next new session with, in opencode itself too; opencode 1.x kept it to the
session. Octet sets one only when you chose it (`--model`, `/model`, the
phone's choice, a fleet step's `model`, or the model you had chosen for a
session you reopen with `/resume`) and the session is not on it already, never
to connect or to read the model list.

`/model` alone, or typing `/model ` (with the space), opens the model picker
above the prompt box: every provider's models, the current provider's first,
each as `name · provider · display name`, with the model in use marked `●`
and highlighted. Typing after `/model ` filters it (by the start of a
selection or full ID, or of what follows its `provider/` prefix, so
`nemotron-3.5-light` finds `opencode/nemotron-3.5-lightning-free`; or by any
part of the name). Up/Down move, Enter switches to the highlighted model at once (it
sends `/model <provider> <name>`, so the provider shown is the one used), Tab
puts the name in the draft (as `provider name` when the name alone would go to
another provider), and Esc closes the picker. Without the picker, Tab after
`/model ` completes from the current provider's names, and after
`/model PROVIDER ` from that provider's. While a turn runs,
Enter is refused with the usual hint and the picker stays open. A name typed
in full (one a list holds, what follows the `sub/` of a listed ID, or `default`)
is sent as typed and resolved like any `/model NAME`, so `default` stays the
current provider's and `gpt-5.5` goes to Codex by its `gpt-` prefix though the
picker shows opencode's `openai/gpt-5.5`; so is a name that matches nothing.
Once you move the highlight with Up/Down, Enter takes that line whatever is
typed. A partial name takes the highlighted line; to send a custom
name that begins like a listed one, press Esc, then Enter.

The current provider's list comes live from its CLI with each connection
(Codex's paginated `model/list`; Claude's initialization `models`, with
`resolvedModel` when supplied). Every other provider's list comes from a cache,
`models.json` in the journal directory (private, written atomically). When a
cached list is missing or more than 24 hours old, Octet fetches it in the
background once the session is ready, by starting that provider's CLI just far
enough to list its models: no vendor session (Codex opens no thread), no
prompt, no tokens, at most 20 seconds. It runs the CLI Octet runs for that
provider (a `--binary` override, else the one on PATH). Claude Code backs up
its own settings each time it starts (`~/.claude/backups/`), so a fetch of
Claude's list adds one such backup. `/model refresh` fetches every other list
now, and says which are already on their way, then notes each one as it comes
in ("Fetched claude's model list (12 models)") or fails; a provider whose fetch
failed is not tried again until then. A save keeps any list another window saved more
recently. The
list's header shows each provider's count and freshness (`live`,
`cached 2 h ago`, `probing…`, `unavailable: …`); `/model list <page>` pages
through 20 entries at a time. Lists are bounded to 256 entries per provider
and eight Codex pages, with a notice on partial results. A missing list does
not prevent entering a custom model ID.

Providers come from one table; adding a vendor CLI is one file and one row
([Adding a provider](rust/adding-a-provider.md)).

Existing `--binary` overrides are
remembered per provider for this TUI invocation; a newly selected provider otherwise
uses its CLI from PATH. If a CLI is unavailable or login fails, fix it and use
`/reconnect`, or switch back with `/model`.

## Check the Claude catalog

```sh
make rust-build
./target/release/octet --engine claude
```

Once connected, enter `/model`. The list opens at its beginning and reports its
entry count. Use PageDown/PageUp to read all names, full IDs, descriptions and
selection commands. `/model list 2` opens another page when there are more than
20 entries. `/session` shows the current model details.

From a Codex session, `/model claude` switches to Claude with fresh provider
context; then `/model` lists Claude's catalog. `/model claude opus` selects Opus.
Octet displays all entries returned by the installed Claude CLI (up to the
256-entry discovery bound), including multiple aliases for the same model. This
is its advertised picker catalog, not an exhaustive inventory of every historical
Anthropic API model. Full custom IDs are accepted even when absent from the list.
Update the vendor CLI separately with `claude update`, then `/reconnect` to refresh.

## Sign in to Claude with your own key

Claude can sign in two ways, chosen for each session: the subscription (the
`claude` login you already have, and the default) or a stored Anthropic key.
Octet never reads the subscription login. A key is the one credential it holds,
and only because you give it one.

```sh
octet auth set-key               # asks for the key (input hidden), or reads one line from stdin
octet auth use key               # new Claude sessions sign in with the key
octet auth set-workspace wrkspc_…  # bill the key's usage to this workspace
octet auth status                # the default sign-in, the key (redacted) and the workspace
octet auth use subscription      # back to the subscription
octet auth clear-key             # remove the stored key
```

- **Keys.** A key starts with `sk-ant-api` or `sk-ant-usr`. Both kinds are
  passed to `claude` as a bearer token. `octet auth set-workspace --clear` goes
  back to the key's default workspace; a key scoped to a workspace needs none.
- **Where it lives.** The key is kept in the OS keychain (the macOS Keychain,
  or the Linux Secret Service). Only when a machine has no keychain service
  does it go in an owner-only (0600) file in the data folder. Octet runs the
  keychain tool by its absolute path, never through `PATH`: macOS's
  `/usr/bin/security`, and Linux's `secret-tool` from the first of `/usr/bin`,
  `/bin`, `/usr/local/bin`, `/run/current-system/sw/bin`, then
  `/etc/profiles/per-user/<you>/bin` (your name looked up from your user id,
  not `$USER`) and `/nix/var/nix/profiles/default/bin`, those two only when
  root owns them and neither their group nor others may write in them. A
  `secret-tool` found in none of them counts as no keychain when the store
  is chosen; if the keychain was chosen before, Octet says `secret-tool` is
  in none of those folders and points to the
  `"key_store": "file"` setting below. It is shown
  only redacted, such as `sk-ant-usr…abcd`, and is masked in everything a
  session journals or sends. Octet hands it only to the `claude` process, in
  its environment. The commands, hooks and MCP servers Claude runs inherit
  that environment, key included, and Claude Code's own transcript files are
  not masked by Octet. A locked or refusing keychain is an error; Octet never
  falls back to the file then. A keychain that does not answer within 10
  seconds (it may be waiting for an unlock prompt nobody sees) is stopped and
  reported the same way, so a session never hangs on it.
- **Forcing the file on Linux.** When the Secret Service check itself fails
  (`octet auth set-key` reports an error instead of choosing a store), you can
  choose the file by hand: add `"key_store": "file"` to
  `settings.json` in the data folder, then run `octet auth set-key` again.
- **Where the key goes.** In key mode Octet removes the routing variables
  `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`
  and `CLAUDE_CODE_USE_FOUNDRY` from Claude's environment (a start notice
  names any of them that was set), along with the credential variables
  `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN` and
  `ANTHROPIC_CUSTOM_HEADERS`, which it sets itself. No other variable is
  removed: proxy and TLS settings in Octet's environment, such as
  `HTTPS_PROXY`, `NODE_EXTRA_CA_CERTS` and `NODE_TLS_REJECT_UNAUTHORIZED`,
  still apply to Claude Code, and so to the requests that carry the key. A
  proxy, or a certificate it is told to trust, can see the key.
- **Per session.** `--auth key` or `--auth subscription` (with
  `--engine claude` only) overrides the default for that run. In the interface,
  `/auth` shows the sign-in (`Claude sign-in: key (sk-ant-usr…abcd)`, or
  `subscription`); `/auth key` and `/auth subscription` switch it and reconnect
  to the same session. While Claude runs on the key, the header shows
  `· key` after the model, so the bill is never a surprise. A resumed session
  keeps the sign-in its journal recorded, however old the journal. When no
  journal records the session, it starts on the default, and a start notice
  says so (`No journal records this session's sign-in; using the default: key`).
  Coming to Claude from another provider (`/model claude`, a Claude skill)
  takes the stored default; when `settings.json` cannot be read or is not
  valid, the switch is refused with a note naming the file, and the model
  lists skip Claude with the same note, until the file is fixed or removed. Fleet profiles choose it with
  `auth:` (see [Fleet workflows](fleet/README.md)).
- **Subscription mode.** Octet passes its own environment to `claude`
  unchanged. If that environment sets `ANTHROPIC_AUTH_TOKEN` or
  `ANTHROPIC_API_KEY`, Claude Code uses it instead of your subscription, so a
  start notice names the variable (never its value); unset it to use the
  subscription. A value shaped like a key is masked like a stored key.
- **Billing.** In key mode the usage is billed to the key's account, and
  Claude Code's traffic needs prepaid API credits there, even when the same
  key works for plain API calls. The error "credit balance is too low" means
  exactly that: add credits, switch back with `/auth subscription`, or run
  Claude models on the key through opencode (below). A key mode that fails
  never uses the subscription instead.
- **Models.** Each sign-in has its own cached model list, so a key never shows
  the subscription's models, or the reverse.

### Your Anthropic key through opencode

The opencode engine can run Claude models on the same key. Checked on
2026-12-06 with an `sk-ant-usr` key on an account with no prepaid credits:
`--engine claude --auth key` failed with "credit balance is too low", while
`--engine opencode` answered on that key with `anthropic/claude-opus-5-5`,
`anthropic/claude-sonnet-5-5` and `anthropic/claude-haiku-5-5`.

Octet does not hand its stored key to opencode. Give opencode the key in its
environment when you start Octet (`read -s` keeps it out of your shell
history), or store it in opencode itself with `opencode auth login`:

```sh
read -rs ANTHROPIC_API_KEY && export ANTHROPIC_API_KEY
octet --engine opencode --model anthropic/claude-sonnet-5-5
```

- **Models.** Claude models appear in `/model` as `anthropic/<model id>`,
  such as `anthropic/claude-opus-5-5`, `anthropic/claude-sonnet-5-5` and
  `anthropic/claude-haiku-5-5`.
- **Billing.** Usage is billed to the key's account. A key scoped to a
  workspace bills that workspace; `octet auth set-workspace` applies only to
  the Claude engine.
- **Masking.** Octet masks only the key it stores, in Claude's key mode. A key
  given to opencode this way is opencode's to handle, like any other
  credential in its environment.
- **Modes.** opencode's permission modes apply as usual (see
  [Permission modes](#permission-modes)); print mode still denies approvals,
  so unattended runs that need shell commands use `--mode auto` or
  `--mode full-access`.

## Plugins and skills

Octet drives the vendors' own CLIs, so the vendor CLI is the plugin host.
Octet loads the plugins you already enabled there, shows the skills they
bring, and runs them.

| Launch | Claude | Codex |
|---|---|---|
| Default | Your enabled plugins load; their hooks run | `app-server` as always: its plugins load |
| `--no-plugin-hooks` | Plugins load; no hooks run (`disableAllHooks`) | `app-server --disable hooks` |
| `--no-plugins` | No plugins (as before this feature) | `app-server --disable plugins` |

- **Which Claude plugins:** the `enabledPlugins` maps in
  `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`),
  `<workspace>/.claude/settings.json` and
  `<workspace>/.claude/settings.local.json`, the later file winning for a
  name, as Claude reads them, except that the workspace's files can only turn
  a plugin off. A plugin's hooks run code, and a repository is not yours to
  vouch for, so a plugin that only the workspace turns on is not loaded: one
  notice at connect names those plugins and says to enable them in your own
  settings file. Only that map is read. A file that cannot be read is skipped
  with a one-line notice at connect.
- **opencode:** its plugins load by default. On 1.x both switches start it
  with none (`OPENCODE_PURE=1`). opencode 2.x has no such start (its
  `"plugins": ["-*"]` setting still runs each plugin's module), so with either
  switch Octet does not start a 2.x session, nor one whose version it cannot
  read, and the error names the switch. The model list Octet reads by itself,
  which sends no prompt, is plugin-free on 1.x and loads your plugins on 2.x.
- **What stays off on Claude:** the rest of your Claude settings (permission
  rules, settings hooks, default mode) and your MCP servers. Octet still
  answers the approvals a vendor asks for: in `ask` and `accept-edits` its
  dialog decides, in `auto` the vendor's reviewer does, and `full-access`
  asks nothing.
- **Hooks:** a plugin hook runs as it does in `claude`, and one that decides
  a tool approval does so before Octet is asked. Every hook run is journaled
  (record `hook`); the transcript shows one only when it failed, blocked
  something, or answered an approval ("Hook PreToolUse:Bash allowed the tool
  (Octet was not asked)"). Codex hooks are not shown. `--no-plugin-hooks` is
  the control; it also stops start-up bootstraps such as superpowers'.
- **Antigravity** has no switch to turn plugins or their hooks off, so a launch
  with `--no-plugins` or `--no-plugin-hooks` stops with a message saying so
  (the background model-list fetch ignores them). A workspace's `.agents`
  configuration (hooks, MCP servers, plugins) loads only once trusted (see
  [Antigravity](#antigravity)).
- The switches apply to every launch: the interface, `--print`, `--rpc` and
  the background model-list fetches. A background fetch loads the plugins
  for their skills but never runs their hooks, since nothing would show it.

### Skills

```text
/skills                Pick a skill from any provider: Enter puts it in the prompt
/skills FILTER         The picker, filtered by name, alias or description
/NAME [ARGS]           Run the current provider's skill NAME (or alias)
```

- **What is listed:** Claude reports its commands, so its list holds plugin
  skills (`superpowers:brainstorming`) and its built-in commands (`context`,
  `usage`). Your personal and project Claude skills (`~/.claude/skills`,
  `.claude/skills`) stay off with the rest of those settings. Codex lists the
  enabled skills of its plugins, `~/.agents/skills`, `.agents/skills` and its
  bundled ones. Antigravity's skills are the slash commands it lists for the
  session; `/NAME args` goes to it as a prompt, after the workspace's `.agents`
  configuration is checked.
- `/skills` lists the current provider's skills first (as its session
  reported them), then each other provider's, cached per workspace in
  `skills.json` beside `models.json` and fetched with the model lists (also
  when a workspace has none yet, or they are a day old). A list still being
  fetched shows the next time the picker opens; until then the picker says
  `opencode: still listing its skills…`. A provider whose fetch failed this
  run (it did not answer within 20 s, say) is named with the reason and
  `/model refresh tries again`, rather than shown as having no skills; one
  whose CLI could not be started at all (not installed) gets no line, as
  `/model list` already names it. A provider that listed its models but not
  its skills (opencode's and Antigravity's commands come after their session
  opens, and a fetch waits 2 s for them) is named the same way: nothing is
  cached for it, and it is not fetched again until `/model refresh` or the
  next start of Octet.
- Enter (or Tab) on a skill puts `/name ` in the prompt, and nothing runs
  until you send it; add arguments first if it takes any. Sending another
  provider's skill switches to that provider (its default model, the
  conversation carried as for any switch, except to opencode, where it waits
  for your next prompt), then runs the skill as the first turn, with its
  arguments. While the draft names only another provider's
  skill, the hint row turns amber: `Enter switches to {provider}, then runs
  /name`. If the switch fails, the skill is not run and a note says so.
  When both providers list the same name, the one you picked is the one that
  runs, for as long as the draft still starts with its `/name`; typed by
  hand (or recalled from history), the current provider's runs.
- Typing `/NAME args` runs a skill the current provider lists; typing
  another provider's skill switches to it on send, as a picked one does
  (during a turn the hint says `Finish the turn to switch to {provider}`
  and Enter refuses). An unknown name gets the usual error.
- Octet's own commands win a clash: `/model` is always Octet's. A skill
  named like an Octet command cannot run from Octet; picking one in
  `/skills` leaves the prompt as it was and the status line says so.
- A skill runs as a turn: it queues behind a running one and can be
  interrupted. Claude receives `/NAME args` as the prompt; Codex a skill
  input naming its `SKILL.md`. The transcript and journal show `/NAME args`.
- Not supported yet: Codex plugins that ask the user a question
  (`item/tool/requestUserInput`) or need MCP elicitation load but fail when
  they ask ("Request declined"). Installing and managing plugins stays with
  the vendors (`claude plugin`, `codex plugin`).

## Persistence and limits

### Goals

`/goal <objective>` begins a persistent multi-turn goal. After each successful
turn, Octet asks the same provider to continue. The goal completes only when
the assistant gives an evidence summary followed by
`[[OCTET_GOAL_COMPLETE]]` on its final line. The marker is Octet's own signal:
the conversation and `/copy` leave it out, and the journal keeps the reply as
sent. This is a model-reported audit,
not independent verification. `/goal` or `/goal status` shows state; `/goal pause`,
`/goal resume`, `/goal complete` (request an audit turn), and `/goal clear` manage
it. Esc/Ctrl+C pauses an active goal while interrupting its current turn. Failed
turns and the 200-turn guard also pause it, and so do three goal turns in a row
that end without the marker and in which no tool ran (a declined request is not
a tool that ran): Octet then says the goal made no progress, and `/goal resume`
gives it three more such turns. State is stored in a private goal
file per workspace alongside the preview journals. On restart, an active goal
loads paused and needs `/goal resume`; no inference starts automatically.
There is no token-budget option yet because the two drivers do not expose a
comparable, reliable per-turn token count.

See [the goal workflow guide](rust/goals.md).

`/session` shows the vendor session ID and journal path. `/reconnect` reopens that
vendor context; `--resume VENDOR_SESSION_ID` does the same on a later launch.
An ID that is empty, starts with `-`, or holds whitespace, a control character,
`;` or `#` is a usage error (exit 2), and no vendor is started.
`/sessions` lists up to 20 recent vendor sessions in this workspace, newest
first: provider, session ID, model, age and the session's first prompt (from its
oldest journal listed), then its latest prompt when that differs. `/resume N` reopens
entry N, switching provider when it belongs to the other vendor, in a fresh
view, with the model its journal names; when the provider refuses that model
(opencode's free models come and go), the session stops and says that
`/model PROVIDER MODEL` resumes the same session with another. The list comes from Octet's own journals (at most the first 64 KiB of
each, skipping a torn last line, and the last 256 KiB for the latest prompt,
which is left out when it is further back); reconnects of one session show as
one entry.
Reconnection does not load the earlier local transcript into the viewport yet.
`/new` starts fresh vendor context without deleting previous journals.

A reply's text is journaled as `text` records. Text that arrives in a burst
(deltas already waiting when Octet takes the vendor's next events) is joined into
fewer, larger records, up to 32 KiB each and never across another event, and the
interface, `--output json` and `--rpc` get the same joined texts. Each burst is
written to the journal with one write before any of it is shown (a turn's end
with a write of its own, so the text before it is not held for its sync), and
`--rpc` writes the lines of everything ready at once with one write.

Tool activity is journaled as `tool` records, `{id, name, target, phase,
detail}`, with `phase` one of `running`, `done` or `failed` (a declined call keeps
the phase its vendor reported: usually `failed`, but opencode 2.7.0 reports it
completed, so `done`), so a call's start and end share an `id`; a vendor frame that changes nothing a call shows (Antigravity
repeats a call's running state up to three times) is neither shown nor journaled
again. An `approval` record carries `id`, `detail` and a
`summary`, `{action, command, files, cwd, scope}`, the same facts the dialog
leads with. Claude ends a call when its tool result arrives, so a failure
shows as soon as the vendor reports it. Within one journal (one connection), a
`skills` record is written only when the list differs from the last one that
journal holds: vendors list their skills again on every mode change. Each
journal stands alone, so a reconnect's new journal records the list once, and an
export of several connections holds it once per connection.

Preview journals are separate append-only JSONL files under
`$XDG_DATA_HOME/octet/rust-preview`, or `~/.local/share/octet/rust-preview`
(the name dates from the Rust port's preview and is kept so existing journals
are still found).
Use `--journal-dir PATH` to choose another location. Files are created exclusively
with mode 0600. Completed turns and shutdown events are synced before they are
shown. On macOS that sync is an ordering barrier (`F_BARRIERFSYNC`): neither an
Octet crash nor a system crash can lose or reorder those records, but they are not
forced out of the drive's cache, so a power cut can lose the last of them. A volume
that refuses the barrier gets the full flush (`F_FULLFSYNC`). On Linux
it is `fdatasync`. `/export` writes a
new JSONL file and refuses to overwrite an existing file. Journals may contain
source code and tool output; keep them in a private directory.

The viewport retains at most 160 blocks / 512 KiB of text, with 64 KiB per block;
earlier content remains in the journal. Wrapping is cached by block and width.
Rendering is dirty-triggered and capped near 30 Hz, with no idle animation timer;
a typed key or a paste is painted at once, once for keys that arrive together.
Prompts are limited to 64 KiB, stdout frames to 8 MiB, queued raw frames to 16 MiB,
and each session journal to 64 MiB. A session that reaches the journal limit stops
with an error, and its journal still ends with that `error` record and `stopped`
(the last 16 KiB are kept for them, and for `finished`, `stopped` and an `error` of
up to 3 KiB, so a session that ends there is journaled, and shown, as it ended). Tool activity is a preview: each tool entry is
cut at 32 KiB, in the journal as well, and the vendor keeps the full output. A Codex
command shows what ran, its status and exit code, then the end of its output. Bounded
event queues never silently discard output. While the interface is briefly behind, Octet
stops reading the vendor (whose output waits in the pipe) rather than stopping the
session; an interface or output reader stalled for more than 2 seconds still stops
it, and the journal says why. A reply shows at most 2 MiB, and ends with a note where it is cut; the
journal holds the same cut text. A Claude subagent's messages (the Task tool) show
as tool activity, not as the reply. Escape sequences in vendor and command output
are removed (in the interface and in print mode's text output), including unterminated ones, which end at the line, and so are
invisible formatting characters (bidirectional controls, zero-width and tag
characters, the soft hyphen, the byte-order mark) except the joiners U+200C and
U+200D, which shape emoji and scripts; U+2028 and U+2029 break the line.

A turn may run for any length of time. The session is stopped only if the vendor
sends nothing for this session for 10 minutes inside a turn (time spent waiting on
your answer to an approval does not count), does not finish connecting
within 30 seconds, or does not end the turn within 10 seconds of an interrupt.
When a vendor fails or exits, the error shows the vendor's own message and the end
of its stderr, which usually names the cause (an unknown session ID, an expired
login, a usage limit). These capacities
are not a whole-process RSS guarantee. A crash may leave an incomplete journal
line; journals are never reopened for append. Abrupt termination is not a durable
v3 recovery implementation.

## Preview scope

Implemented: real multi-turn conversations, streamed responses, tool events,
per-request command/file approval with a configurable window and an alert,
four permission modes with live switching, cancellation, vendor context resume,
model selection and in-session switching, multiline editing, history,
scrollback that stays put, grouped tool activity with Ctrl+O details, a Task
sidebar, new sessions, journal export, terminal restoration, persistent
goals, phone-access checks (`/remote-control`), `@` file mentions, Tab
completion, `!` shell commands with attachments, an external editor (Ctrl+G),
`/copy`, a follow-up queue, steering, reasoning effort, fork, compaction,
images, a session browser, print/JSON/RPC modes, release archives, and an
offline demo.

Pending, each for a reason the [acceptance matrix](rust/parity-matrix.md)
gives: fleet orchestration and quota routing, managing the vendors' plugins
and their resource surfaces, Octet-owned history with branching and labels, and the
Python era's RPC envelope.
The earlier Python application was removed from the repository on 2026-10-04;
Python extensions remain the explicitly accepted compatibility break.

Claude launches with its setting sources off and strict MCP configuration,
plus the plugins you enabled (see [Plugins and skills](#plugins-and-skills));
Codex uses its vendor configuration. Skills work on both; arbitrary plugin
compatibility is not promised. The [acceptance matrix](rust/parity-matrix.md) tracks the remaining
migration, including comparative performance and long-session tests.

## Checks

```sh
make rust-check
scripts/rust-env.sh cargo test --release -p octet terminal_idle_diagnostic -- --ignored --nocapture
```

To check the real providers using their existing logins, run the live terminal
tests explicitly. They make inference calls and use your subscriptions:

```sh
scripts/rust-env.sh cargo test --release --locked -p octet --test terminal installed_providers_ -- --ignored --nocapture
```

These check a persistent file-creation goal and a shell attachment reaching the
provider, followed by copying its reply through OSC 52. Set `OCTET_LIVE_ENGINE`
to `claude` or `codex` to run just one provider. Optional
`OCTET_LIVE_CLAUDE_MODEL` and `OCTET_LIVE_CODEX_MODEL` select the models; otherwise
each CLI uses its default. Provider usage limits and login errors fail these
checks visibly.

Tests include real pseudoterminals, Unicode paste, approval responses, resize,
suspension, SIGTERM, terminal mode restoration, duplicate/stale events, cancellation
and non-overwriting journal export. Live CLI tests are separate from the offline
suite and require vendor authentication.

UI backend references: [Ratatui installation](https://ratatui.rs/installation/)
and [Crossterm events](https://docs.rs/crossterm/0.29.0/crossterm/event/index.html).

## Model discovery verification (2026-10-03)

The official [Codex app-server documentation](https://learn.chatgpt.com/docs/app-server)
requires using returned model metadata because availability depends on the client
and account. The [Claude model configuration documentation](https://code.claude.com/docs/en/model-config)
also distinguishes aliases, deployment-specific resolution, and organization
restrictions. Consequently Octet does not freeze a global list of latest IDs.

Read-only discovery on this development machine returned GPT-6-Astra,
GPT-5.6-Sol/Terra/Luna and GPT-5.5 from Codex. Claude returned Sonnet 5, Opus 5,
Fable 5.1 and Haiku 4.5, with full resolved IDs and descriptions. These are runtime
observations, not guaranteed availability for other accounts. The online Claude
docs describe newer Opus/Sonnet defaults than this installed CLI advertises;
Octet faithfully displays the installed CLI's metadata rather than claiming
that a documentation example is available to the current account. No model
inference request was made for these discovery checks.

### Octet mascot

Octet, the crimson octopus mascot, sits at the top left of the screen at every
size, in a banner modelled on Claude Code's. The banner is three rows tall:
the 9 × 3-cell mini Octet, drawn with coloured Unicode half blocks, sits beside
three lines:

- `Octet vX.Y.Z · preview`;
- the permission mode, then the engine and model. The mode leads its line so
  a long model name cannot push it off a narrow screen;
- the activity name, then the workspace path.

Under 30 rows the banner gives way to a one-row header with the same facts:
`◆ Octet · mode · engine / model  workspace   ● status · usage`. A long
workspace path is cut from its front (`…/repo`) so the engine and model stay
in view at any width.

Status and usage stay at the right edge, sized to their text so a narrow
terminal never cuts them. The usage is what the provider reports: Claude's
session cost; for Codex, the context the last request used, of the model's
window (`14.3k/272k context`), which drops after `/compact`; for opencode and
Antigravity, its token count (no cost). Below the banner, the conversation
area stays empty until the first message; the composer's placeholder says
what to type.

Octet's pose follows the shared provider events: idle, thinking, coding,
searching, delegating, approval, success, error and sleeping. Tool names
choose the activity pose, an open approval overrides it, and an error stays
visible after a provider disconnects. In the mini only the eyes and a small
accent change, so the activity name beside it carries the exact mode. Poses change on events only; there is no animation timer.

`NO_COLOR=1` replaces the mini with a `◇` text mark.

The full pixel-art reference for all nine poses is kept in
`docs/design/octet-agent-modes/` as design material; the app draws only the
mini, from the grids in `crates/octet-tui/src/mascot/art.rs`.
