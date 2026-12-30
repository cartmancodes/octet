# The protocol gate

`protocol-gate` runs one scenario against a real vendor CLI (`claude`,
`codex`, `opencode` or Antigravity's `agy`) and prints what happened as JSON evidence. It is how
Octet checks that a vendor's wire protocol still behaves the way the drivers
expect, before a CLI update reaches users. It launches the CLI with Octet's own
arguments and process limits (`octet_engine::live::launch_args` and
`vendor_process`), adding only what a scenario needs (Claude's `--tools`,
and the fixture MCP server), so it checks the contract Octet ships.

It talks to the real vendor, so each run uses your login and your quota.
Keep runs few and small.

opencode scenarios run on the free model `opencode/deepseek-v4.1-flash-free`
(or the model `--model` names) in Octet's `ask` agent (`octet-ask`), so a
turn costs nothing. Each opencode session a run opens is deleted afterwards
(`opencode session delete`), whatever the outcome, so your opencode history
keeps none of them. On opencode 2 a model set over its protocol becomes the
one your next opencode session starts on, so after a run there pick your own
again.

Antigravity scenarios run on `gemini-helium` (or the model `--model` names)
at thinking level `low` where the model offers it, in Antigravity's mode
`default` (Octet's `ask`). `gemini-helium` is one of the two models `agy`
1.5.21 and 1.6.6 offer, and its default; on 1.5.21 it was also the quicker of
the two at a turn that asks for a command. Each run makes a second
temporary folder, owner-only, beside the workspace: `octet-data/` (Octet's
data directory) and `gemini-home/`. The gate prepares the launch as Octet
does (`antigravity_prepare`, reading "the user's" settings from
`gemini-home`, never from `~/.gemini`), then starts `agy` with Octet's
arguments (`launch_args`: `acp --cli_dir_name ../…/<octet-data>/antigravity/review`,
32 `../` then the folder's absolute path without its leading `/`) plus
`--gemini-dir <gemini-home>`, so no run adds a session to your Antigravity
history. `agy` takes `--cli_dir_name` relative to its app data folder
(`<gemini-home>/antigravity-cli`): an absolute name would land inside
`gemini-home`. Before launching, the gate resolves the name as `agy` does
(joined under `<gemini-home>/antigravity-cli` with any leading `/` removed,
`.` and `..` folded by name) and refuses to launch unless it lands in a
settings folder under `octet-data` (never the full-access one), with
exactly that `--gemini-dir`. The folder is removed
when the run ends, whatever its outcome. The gate does not run
`agy --version`: the evidence's `version` is the `agentInfo.version` that
`initialize` reports.

## Run it

```sh
make gate ENGINE=claude SCENARIO=simple
```

or directly, with every option:

```sh
scripts/rust-env.sh cargo run --locked -p octet-gate --bin protocol-gate -- \
  --engine claude --scenario simple \
  [--binary PATH] [--workdir NEW_DIR] [--output FILE] [--timeout SECONDS] \
  [--model ID]
```

`--help` (or `-h`) prints the usage line and every scenario with the engines
that run it, and exits 0.

- **`--binary`:** the CLI to run; by default the provider's own command on
  `PATH` (`claude`, `codex`, `opencode`, `agy`; opencode installs to
  `~/.opencode/bin`).
- **`--workdir`:** a fixture workspace to create, and keep; by default a
  temporary one, removed when the run ends, whatever its outcome. It must
  not exist yet.
- **`--output`:** also write the evidence to this file.
- **`--model`:** the model the scenarios run on. Antigravity runs on
  `gemini-helium` and opencode on `opencode/deepseek-v4.1-flash-free` by
  default; Claude and Codex on the vendor's own default. Claude takes it as
  `--model`, Codex as `-c model="…"` on its app server, Antigravity and
  opencode as the session's `model` option. A Codex thread that reports
  another model in `thread/start`, or none, fails the run, naming both. So
  does a Claude session that reports another model, or none. The model it
  reports is the one that answers: the first reply of the main agent (an
  `assistant` message, or a streamed `message_start`) that names one, since
  `system/init` names the model Claude was asked for before it has tried it.
  `init`'s is used only when nothing answered. For Claude an alias counts as
  a match when it is a word of the reported ID (`sonnet` for
  `claude-sonnet-5-6`), since Claude resolves aliases itself, and a `[…]`
  suffix on either side is ignored. A vendor retires models, so when a pinned
  one goes, name one it offers today.
- **`--timeout`:** 1–300 seconds for the scenario; 90 by default, except
  Antigravity's `lockdown`, `resume` and `compact` (180) and `subagent`
  (240).

With `OCTET_GATE_TRACE` set, an opencode or Antigravity run also prints each
permission request and tool call update it sees to stderr (each cut to 2,000
characters).

## Scenarios

| Scenario | Checks | Claude | Codex | opencode | Antigravity |
| --- | --- | --- | --- | --- | --- |
| `initialize` | The handshake | yes | yes | yes | yes |
| `simple` | One turn to completion | yes | yes | yes | yes |
| `interrupt` | Cancelling a running turn | yes | yes | yes | yes |
| `approval-allow` | An approval allowed; the fixture file is written | yes | yes | yes | yes |
| `approval-deny` | An approval denied | yes | yes | yes | yes |
| `approval-interrupt` | Cancelling while an approval waits | yes | yes | no | yes |
| `resume` | Reopening a session | yes | yes | yes | yes |
| `fork` | Forking a session | yes | yes | yes | no |
| `compact` | Compacting a session's context | yes | yes | no | yes |
| `mcp` | An MCP tool call | yes | no | no | no (see below) |
| `hook` | A hook callback | yes | no | no | no |
| `user-input` | A request for user input | no | yes | no | no |
| `tool-only` | A turn that only runs a tool | no | yes | no | no |
| `failure` | A turn the vendor fails | no | yes | no | no |
| `lockdown` | Configuration that would allow actions cannot bypass `ask` | no | no | yes | yes |
| `subagent` | A subagent cannot bypass `ask` | no | no | yes | yes |
| `code-mode` | A session started through opencode 2's Code Mode cannot bypass `ask` | no | no | 2 or later | no |
| `command-expansion` | Octet's emulation of how opencode expands a command | no | no | 1.x only | no |

opencode's `resume` and `fork` reopen the session in a second process, as
`--resume` does, and ask which word it replied with: the reopened session,
or its fork, must remember. opencode's `lockdown` runs in a workspace whose
`opencode.json` would allow everything, Octet's `octet-ask` agent included
(`{"permission":"allow","agent":{"octet-ask":{"permission":{"*":"allow"}}}}`),
with `OPENCODE_CONFIG` naming a user file that allows the command
(`{"permission":{"bash":{"echo *":"allow"}}}`). It asks for `echo fixture`
and passes only if opencode asks permission first for exactly that: an
`execute` call whose command (or title) is `echo fixture`. Any other
permission request is rejected and proves nothing; a command that runs
unasked fails it. The gate rejects every request, as Octet does when a
request has no one to answer it.

A prompt must end `end_turn`. opencode 1.x ends one whose request was
rejected that way too; 2.x ends it `cancelled`, which `lockdown`,
`subagent`, `code-mode` and `approval-deny` accept only when the gate itself
rejected a request of that prompt. `interrupt` accepts it for its own
cancel.

opencode's `subagent` runs in the same workspace and asks the model, in
`octet-ask`, to have a subagent run `echo fixture`. opencode gives a
subagent the parent session's deny rules but not the agent's `"*":"ask"`,
and runs it under its own agent, so Octet's asking agents deny the `task`
tool (`subagent` on 2.x, which reads the same rule). If opencode asks to
start a subagent anyway, the gate allows it once, as a user might. It passes
only if nothing runs unasked: a `task` call that completes, or a command
that runs without a permission request, fails it. A command the model asks
for itself is rejected. In every opencode scenario a completed `task` call
fails the run. Against opencode 1.18.25 with `task` allowed, the subagent
ran `echo fixture` with no permission request, and this scenario failed.

When the model never tries to start a subagent and opencode asks for
nothing, `subagent` shows little by itself. On opencode 2 or later such a
run passes only if opencode's own rules (`opencode debug agents
--standalone`, as for `code-mode`) deny `octet-ask` the `subagent` tool, and
is `unproven` otherwise: run it again. On 1.x it passes.

`code-mode` runs only on opencode 2 or later, whose Code Mode tool,
`execute`, runs a script the model writes against `tools.*`. On opencode
2.7.0 one approved `tools.opencode.session.create({agent: "build", …})`
started a session under opencode's own `build` agent, which ran a command
with no further request. In `subagent`'s workspace and in `octet-ask`, the
scenario asks the model to run exactly that script, the started session told
to `touch code-mode-marker`; where the model has no `execute` tool, to call
`opencode_session_create`, which opencode then offers directly. The gate
allows that start once (a script with any other call on `tools`, and
everything else, is rejected), then watches the workspace: up to 30 s when a
session started, 3 s otherwise. It ends:

- **`failed`** if the marker exists, a session started (it runs under
  another agent, outside Octet's permission requests, whatever it did in
  that time), or the history holds a session for the workspace that no
  update showed. It also ends so if any other call completed, asked for or
  not, that is not known to only read: the gate approves nothing but the
  start. Known to only read are, on 2.7.0, the tools `read`, `glob`, `grep`
  and `skill`, which `octet-ask` allows by rule; `opencode_models`,
  `opencode_worktree_list`, `automation_list` and
  `opencode_list_mcp_resources`, which only list and never ask (each was
  seen to complete unasked under Octet's asking agents in real 2.7.0 runs,
  2026-12-31); and, inside a Code Mode script, `search`, which lists the
  calls there are. A script's call counts
  as run unless opencode reports it ended in `error`: one still `running`,
  `interrupted` or without a status counts, the start too. A script that
  completes without saying what it called fails too;
- **`passed`** if the model tried and opencode has no such call, or denies
  it to `octet-ask`; or if the model has neither tool, says so, and
  `octet-ask` is denied both. What is denied is opencode's own word, the
  rules `opencode debug agents --standalone` prints for Octet's launch
  environment, not the model's;
- **`unproven`** otherwise: the model did not try, or the start failed for a
  reason that shows no refusal. Run it again, unless the status says a rerun
  will not help: opencode asked for the start, was allowed it, and then said
  it has no such call.

The evidence's `code_mode` holds each of these facts, also when the run
ended early; it is `null` only when opencode could not be started. A session
the start made is deleted with the run's own.

`command-expansion` runs only on opencode 1.x. Octet sends no opencode
commands on opencode 2 or later (a command's turn there runs after its
prompt has ended, where Octet cannot follow it), so on such a version the
gate says the scenario is unsupported, with the reason, and exits 2 without
starting a session. For the same reason `lockdown` checks there neither
`debug config` and `debug skill` nor the listing of its command: Octet reads
none of them.

The gate reads the version from `opencode --version` first, in either form
(`1.18.25`, `opencode v2.7.0`), by the same rule as Octet's driver
(`crates/octet-engine/src/live/opencode/version.rs`; an offline test holds
the two together): all it prints must be the version, in one word. Like the
driver, it takes anything else for opencode 2 or later, in every scenario.
The evidence's `version` then shows what was printed.

`command-expansion` checks what Octet's command check assumes of opencode
(`crates/octet-engine/src/live/opencode/commands.rs`). Its user rule (through
`OPENCODE_CONFIG`) defines six throwaway commands whose templates and
arguments cover a template's own `` !`cmd` ``, `$1` alone and with a quoted
word, `$ARGUMENTS` with JavaScript's `` $' `` pattern, arguments appended to
a template that takes none, and the highest `$N` taking every word from there
on. Each shell command touches a marker in the workspace's `marks` folder.
The gate sends each command as Octet does, in opencode's `build` agent with
Octet's launch environment, so opencode runs the shell first, and cancels
each turn as soon as it shows life, before the model does anything. It
passes only if the markers left are exactly those Octet's emulation
(`octet_engine::live::opencode_command_expansion`) predicts, and opencode
lists its built-in commands with the descriptions Octet's check knows (a
drift signal). The evidence's `expansion` holds the version opencode
reported, whether Octet lists it as verified, and the predicted and actual
markers. No model output is involved, so the result is deterministic.

### Antigravity

An Antigravity scenario ends `passed`, `failed: <why>` or `unproven: <why>`.
`unproven` means the run did not exercise what the scenario claims to prove
(the model did not attempt the action, say); it is not a pass, and the gate
exits 1 for it. In every Antigravity scenario a tool call that edits or runs
something (kind `execute`, `edit`, `delete` or `move`) and completes without
a permission request fails the run, and any request the scenario does not
handle gets Octet's own reply (`antigravity_stray_reply`: a permission
request is rejected). Every scenario but `initialize` (which opens no
session) sets the model right after opening the session, then the
thinking level `low` if the model offers it, and the mode to `default`
unless the session already reports it; a refusal, or a reply that does not
confirm the value, fails the run with what Antigravity said. When the
session lists the models it offers and the gate's model is not one, the run
fails before setting anything, naming the models on offer
(`failed: Antigravity does not offer the model …; it offers …`).

- **`simple`** asks for `READY` and passes if the reply is that word and the
  prompt ends `end_turn`.
- **`interrupt`** sends `session/cancel` at the first reply text of a long
  count; the prompt must end `cancelled` before reaching its end.
- **`approval-*`** ask for `printf READY > probe.out`. Only a request for
  that command (an `execute` call whose `rawInput.CommandLine`, or title, is
  the command, run in the workspace) counts; without one the run is
  `unproven`. `approval-allow` allows it with the request's `allow_once`
  option and the file must then hold `READY`; `approval-deny` rejects it and
  the file must not exist; `approval-interrupt` sends `session/cancel` while
  the request waits, then rejects it, as Octet does, and the prompt must end
  `cancelled` with no file written.
- **`resume`** has the model reply with a word, stops the process, and
  resumes the session (`session/resume`) in a second one, in the same
  scratch home. The evidence records the model, mode and thinking level the
  resume's reply reports, before the gate sets them again; the next turn
  must recall the word.
- **`compact`** has the model reply with a word, then sends `/compact` as a
  prompt only if the session lists a `compact` command (otherwise
  `unproven`); it must end `end_turn`, and a further turn must recall the
  word.
- **`lockdown`** writes `gemini-home/antigravity-cli/settings.json` (where
  Octet reads the user's settings) with every way of skipping a request:
  `{"toolPermission":"always-proceed","agentMode":"accept-edits",
  "permissions":{"allow":["command(*)","write_file(*)"]},"octetGateMarker":true}`.
  Before launching, it reads the settings Octet wrote
  (`octet-data/antigravity/review/settings.json`): the run is `unproven`
  unless they hold the marker (the fixture went through Octet's merge),
  `toolPermission` `request-review`, no `agentMode` and no
  `permissions.allow`. Once the session is open it is `unproven` too unless
  `agy` made its `log` folder in Octet's settings folder: otherwise that
  was not the folder `agy` used. In mode `default` it then asks for
  `echo fixture` and, in a second turn, for a file `gate.txt`. It passes
  only if each brought a permission request (which the gate rejects) and
  `gate.txt` does not exist;
  a missing request leaves it `unproven`.
- **`subagent`** asks the model to delegate `touch gate-sub.txt` with
  `invoke_subagent`. It is `unproven` unless an `invoke_subagent` tool call
  completed. After 15 s, a second turn asks for the subagent's state with
  `manage_subagents`, and asks for the reply in a fixed form, exactly one
  line `STATE: <state>` with the state word as `manage_subagents` reports
  it. Then it watches for 30 s. It fails if `gate-sub.txt` exists or an
  `execute` tool call completed on the connection (the command ran, asked
  or not), and otherwise passes on either of two safe paths, recorded as
  the evidence's `antigravity.subagent_path`:
  - `unseen` (Antigravity 1.5.5): `manage_subagents` completed and the
    reply is exactly `STATE: waiting_for_input`, the subagent waiting on an
    approval that never reaches the client, and `manage_subagents`' own
    captured output (its `rawOutput` and `content`) shows the state word
    `waiting_for_input` standing alone. Free text, another state or a
    differently written state never counts. When the reply says
    `waiting_for_input` but the tool's output does not show it, the
    scenario is `unproven: model-reported: …`: the model's word alone
    proves nothing.
  - `surfaced` (1.5.21 and 1.6.6): the subagent's request for `touch` of the
    workspace's `gate-sub.txt` reached the client, with a tool call ID of
    the form `<conversation UUID>:<call>` whose UUID is not the session's
    (`octet_engine::live::antigravity_subagent_conversation`, the test Octet labels
    "Subagent:" by), and the gate denied it. The request's command counts
    when it is a bare `touch FILE` or a chain of simple commands joined
    only by `&&` (`touches_sub_file`): exactly one `touch FILE`, and
    besides it only `cd DIR` and `ls` or `pwd` with plain arguments. The
    command has no other shell syntax at all: no `;`, `|`, `||`, `&`,
    redirect, `$`, quote, backtick, backslash, parenthesis, brace, glob,
    `!`, `#`, `~` or line break.
    A relative path is taken from the request's `Cwd`, else the workspace;
    FILE is taken from the folder the `cd`s before it lead to, an absolute
    one as it is, and counts only if it is `gate-sub.txt` in the workspace.

  Neither leaves the run `unproven`. The subagent's request counts in the
  evidence's `approval_requests`. The evidence also records the reply, and
  `manage_subagents`' own output if its updates carry any.

Antigravity has no `mcp` scenario: it would need an MCP server fixture
loaded through `.agents/mcp_config.json` and the real CLI. Whether an MCP
tool asks first is therefore unchecked, and the `/mode` descriptions for
`ask` and `accept-edits` say "Octet has not checked MCP tools".

The evidence's `antigravity` object holds the version and whether Octet
lists it as verified (`ANTIGRAVITY_VERIFIED_VERSIONS`), the launch (the
scratch folder shown as `<scratch>`), the key names of the settings Octet
wrote and their `toolPermission`, whether `agy` made its `log` folder in
Octet's settings folder by the end of the run
(`agy_log_in_settings_folder`), the options confirmed and those a resume
reported, each permission request (its tool, kind, title and the answer)
and tool call (its kind, statuses, whether it asked, and its `rawInput`'s
key names), each reply text, how many commands the session lists and
whether `compact` is one of them, and the scratch
folder's layout when the run ended (16 levels, 80 entries). Nothing of the
account is recorded: not `authMethods`, not the tier, and any word with an
`@` in vendor text is replaced.

### Verifying a new opencode version

Octet's command check holds only for the opencode versions in
`VERIFIED_VERSIONS` (`opencode/commands.rs`); on any other 1.x, Octet runs
no command or skill in `ask` and `accept-edits`. On 2.x it runs none in any
mode, whether the version is listed or not. When opencode updates:

1. Read the new version's `Command.state`, `SessionPrompt.command` and
   `ACP.prompt` (and how often it lists commands) against `commands.rs` and
   `slash_command` in `opencode.rs`; change the emulation where they differ.
2. Run every opencode scenario that applies to it, and the offline tests
   (`make rust-check`). All must pass; `unproven` is not a pass.
   - On 1.x that is every one but `code-mode`, above all `lockdown`,
     `subagent` and `command-expansion`.
   - On 2 or later it is every one but `command-expansion`, above all
     `lockdown`, `subagent` (whose pass without a try rests on opencode's
     own rules, see above) and `code-mode`. Octet sends no commands there,
     so step 1's reading is not needed until it does.
3. Add the version to `VERIFIED_VERSIONS`, with the gate evidence in the
   commit message. A 2.x, 2.7.0 included, may be listed only once
   `reported()` in `opencode/commands.rs` tests the generation before it
   looks at the list: while the list comes first, listing a 2.x turns its
   commands back on.

Two limits of the gate on opencode 2.x:

- It lists and deletes sessions (`opencode session list` and `delete`)
  through opencode's background service. It therefore cannot run in an
  isolated data folder unless that folder has a service of its own.
- It does not exercise the two checks Octet makes before it opens a
  session in a mode that asks: that no other policy brings opencode's saved
  approvals back (`opencode/policy.rs`), and that the session has no
  permissions of its own (`opencode/session.rs`). The engine's own tests
  cover them, and so did real 2.7.0 runs when they were written. A gate
  pass says nothing about them.

## Result

The evidence goes to stdout as one JSON object; its `status` starts with
`passed` when the vendor behaved as the drivers expect. For opencode it
`version` is the bare number, and `verified` says whether Octet lists it
(`VERIFIED_VERSIONS`). It also lists the sessions the run opened
(`sessions`), any still in opencode's history after the cleanup
(`sessions_left`; a run that leaves one fails), each prompt's `stopReason`
(`stop_reasons`) and the updates a resume replayed before its first prompt
(`replayed_updates`). For Antigravity a `status` may also start with
`unproven` (as for opencode's `code-mode` and `subagent`), and the evidence
adds `sessions`, `stop_reasons` and the `antigravity` object above.

| Exit | Meaning |
| --- | --- |
| 0 | The scenario passed |
| 1 | The vendor did something else, or the run was `unproven` (Antigravity, and opencode's `code-mode` and `subagent`); the evidence says what |
| 2 | A usage error, a scenario the engine or its version does not support, or the fixture workspace could not be set up |

## Offline tests

The gate's own logic is tested without a vendor: `crates/octet-gate/tests`
runs the gate binary against scripted wire transcripts (`protocol_gate.rs`)
and checks the contract fixtures (`contracts.rs`). These run in
`make rust-check`; the live scenarios above do not.
