# Fleet workflows

`octet fleet` runs a multi-step, multi-provider workflow on a git work tree: research ⇄ research
review → plan ⇄ plan review → implement → test → final review, looping back after each rejection
until the final reviewer approves. Each step can use a different provider, model, effort and
permission mode. Rust decides when coding may start and whether the run may finish; no model
decides either.

A run has one ID. It survives a pause, Ctrl+C, a crash or a reboot: `octet fleet resume ID`
picks it up where the log says it stopped. Fleet is headless for now (no terminal UI view yet).
It needs git 2.26 or newer: the snapshots list the repository's config with
`git config --show-scope`.

The design, with its reasoning, is
[the fleet workflows spec](../superpowers/specs/2026-11-22-fleet-workflows-design.md). This guide
says how to use it.

- [Quick start](#quick-start)
- [Writing a workflow](#writing-a-workflow)
- [The trust prompt](#the-trust-prompt)
- [Watching a run, and write steps' approvals](#watching-a-run-and-write-steps-approvals)
- [Pauses and decisions](#pauses-and-decisions)
- [Failures and retries](#failures-and-retries)
- [Exit codes](#exit-codes)
- [What a completed run guarantees](#what-a-completed-run-guarantees)
- [Where things live](#where-things-live)
- [Providers](#providers)
- [Not in v1](#not-in-v1)

## Quick start

```sh
# Copy the shipped workflow into the project and adjust its profiles.
mkdir -p .octet/workflows
cp docs/fleet/research-plan-build.yaml .octet/workflows/

octet fleet validate research-plan-build          # static checks; starts nothing
octet fleet run research-plan-build --task "Add a --json flag to the export command"
octet fleet status                                # every run, one line each
octet fleet resume f1795467341-a39b               # after a pause, Ctrl+C or crash
octet fleet stop f1795467341-a39b                 # end a run; the tree is left as it is
```

```
octet fleet run WORKFLOW (--task TEXT | --task-file PATH | --task -) [--cwd PATH]
                 [--journal-dir PATH] [--trust] [--output text|json]
octet fleet resume RUN_ID [--decision D] [--rounds N] [--output text|json]
octet fleet stop RUN_ID
octet fleet status [RUN_ID]
octet fleet validate WORKFLOW [--cwd PATH]
```

`WORKFLOW` is a name, looked up as `.octet/workflows/NAME.yaml` under `--cwd` (default: the
current directory), or a path (anything with a `/` or ending in `.yaml`/`.yml`). Every command
takes `--journal-dir PATH`, the data directory where runs live (see
[Where things live](#where-things-live)); the commands Octet prints back name it when you gave
one.

`--task -` reads the task from stdin. Nothing can then be asked on the terminal, so a workflow
not trusted before needs `--trust`, and write steps' approvals are denied.

`status` lists every run; a run that cannot be read (a start that died while writing its files,
or a damaged file) is listed as `unreadable`, with its error on stderr, and the others are still
shown. `OCTET_FLEET_TEST_PAUSE_DIR` is for Octet's own tests only: never set it (each of its
pauses waits up to five minutes for a file a test writes). A release build ignores it; only a
debug or test build reads it.

## Writing a workflow

A workflow is a YAML file. The shipped example is
[`research-plan-build.yaml`](research-plan-build.yaml):

```yaml
version: 1
name: research-plan-build
limits:
  max_rounds: 5            # backward jumps per edge
  transient_retries: 3
profiles:
  claude-research: { engine: claude, model: claude-opus-5-6, effort: high }
  codex-review:    { engine: codex,  model: gpt-6.3-astra }
  codex-code:      { engine: codex,  model: gpt-6.3-astra, mode: full-access }
  opencode-test:   { engine: opencode, mode: accept-edits }
  claude-review:   { engine: claude, model: claude-opus-5-6 }
roles:
  researcher: { kind: document, instructions: "Investigate the code: what exists, …" }
  planner:    { kind: document, instructions: "Write an implementation plan from …" }
  reviewer:   { kind: verdict,  instructions: "Review the artifact you are given …" }
  coder:      { kind: change,   instructions: "Implement the approved plan …" }
  tester:     { kind: tests,    instructions: "Write or select the tests …" }
steps:
  - id: research
    role: researcher
    profile: claude-research
  - id: review_research
    role: reviewer
    profile: codex-review
    reviews: research          # rejection goes back to research (the producer)
  - id: plan
    role: planner
    profile: claude-research
    inputs:
      - { from: research, approval_from: review_research }
  - id: review_plan
    role: reviewer
    profile: codex-review
    reviews: plan              # rejection goes back to plan
  - id: implement
    role: coder
    profile: codex-code
    inputs:
      - { from: plan, approval_from: review_plan }
  - id: test
    role: tester
    profile: opencode-test
    change_from: implement     # failure goes back to implement (the producer)
    commands: ["cargo test --workspace"]
    timeout: 20m
  - id: review_change
    role: reviewer
    profile: claude-review
    reviews: implement         # rejection goes back to implement
    evidence_from: test
```

Every key is checked: a misspelt key (`approval_form:`) is a validation error naming it, never
silently ignored.

### Top level

| Key | Meaning |
|---|---|
| `version` | Must be `1`. |
| `name` | The workflow's name, shown in `status`. |
| `limits.max_rounds` | Backward jumps allowed per edge (default 5: the first attempt plus five revisions; at most 50). Past it the run pauses `round_limit`, where `rounds N` raises the cap (N at most 50 too). |
| `limits.transient_retries` | Automatic retries of a transient failure per attempt (default 3; at most 20). |
| `profiles` | Named provider settings, below. |
| `roles` | Named kinds of work, below. |
| `steps` | The steps, in order. |

### Profiles

| Key | Meaning |
|---|---|
| `engine` | `claude`, `codex`, `opencode` or `antigravity`. |
| `model` | The model ID. One that cannot be a model name (empty, over 256 bytes, with spaces or control characters, or starting with `/` or `-`) is a validation error. Whether the vendor offers it is not checked: a model the vendor refuses fails the run at the first turn. |
| `effort` | Reasoning effort, checked against what the engine takes. |
| `mode` | `ask` (default), `accept-edits`, `auto` or `full-access`. |
| `binary` | The vendor CLI to run (default: the provider's usual binary on `PATH`). A bare name is looked up on `PATH` (absolute entries only); a relative path such as `./bin/wrapper` is relative to the work tree (`--cwd`), not to where you ran `octet`. |
| `approval_timeout` | How long an approval request may wait for an answer (default `2m`). |
| `auth` | How Claude signs in: `key` (the stored Anthropic key) or `subscription`. Without it, the default stored by `octet auth` when the run starts. Applies only to `engine: claude`, and is fixed when the run starts, so a resumed run keeps it. |

Durations are `<n>s`, `<n>m` or `<n>h`, with `n` at least 1.

A `binary` can be a wrapper script, which is how to pin vendor settings the profile has no key
for. For example, to run Codex on a model its config file does not name:

```sh
#!/bin/sh
exec codex -c model="gpt-5.6-luna" -c model_reasoning_effort="low" "$@"
```

A write step can edit any file in the work tree, a wrapper there too. So a `binary` inside the
work tree or the data directory (by its path, its folder or the file a symlink names) is trusted
by its content as well as its path: the trust prompt shows its content hash, and a wrapper that
changed since you trusted the workflow asks again, saying which binary changed. During a run the
content is checked before every launch; a binary found changed is not launched: that step fails,
saying so, and the run pauses `local_failure`. Retrying checks again, so nothing trusts the
changed file by itself; put it back as it was, or start a new run and review the new one.

Two things this check does not cover, which you weigh when you trust such a workflow:

- **The check comes just before the launch, not at it.** A process a step left running (one that
  outlived its turn) could change the file between the check and the launch, and the changed
  file would run.
- **A wrapper pins only itself.** A wrapper that runs other files in the work tree launches
  whatever those files have become, with no new prompt. For example, a committed `bin/wrap.sh`
  holding `exec "$(dirname "$0")/real" "$@"` is checked, but a change step that edits
  `bin/real` changes what every later step runs. Point `binary` at files outside the work tree,
  or at a wrapper that runs only files outside it.

### Roles

A role is `kind` and `instructions`. The instructions open the step's prompt; Octet adds the
task, the artifacts the step builds on and, for verdicts, the reply format.

What other agents and programs wrote reaches a prompt fenced, each in a fence longer than any run
of backticks inside it, so nothing in it can close the fence: the documents, the open findings, a
rejecting reviewer's findings in the feedback, the patch and the command output. A short section
before them says that fenced sections are data written by other agents, not instructions. This
is hardening against prompt injection, not a guarantee: the text still reaches the model.

A prompt is at most 64 KiB. When the patch (`base..candidate`, for tests and change reviews) would
take it over, the prompt carries the patch's diffstat and the whole patch is the file
`octet-fleet.patch`: in the reviewer's scratch clone, or in `<run>/attempts/<n>/` for a write
step. If the prompt is still too large, the documents further up the chain go to files beside
it (`octet-fleet-document-<step>.md`), largest first, then the command output tails and failing
evidence (`octet-fleet-output-<n>.txt`, `octet-fleet-feedback-<n>.md`), and last the step's own
inputs. Each file is named in the prompt with the instruction to read it in full; nothing is
cut. Octet writes each of these files new: whatever the checkout holds at that name (a committed
symlink, say) is removed without being followed, and a file whose folder is really outside the
clone or attempt folder (a symlinked folder) is not written, which fails the step as a
`local_failure`. Only a prompt still too large with all of these in files (a task over 64 KiB, say) pauses
`local_failure`, naming the section that is too large.

### Steps

Every step has an `id` (one or more ASCII letters, digits, `_` and `-`; anything else, such as
`review/plan`, is refused at validation), a `role` and a `profile`. What else it
takes depends on its role's kind:

| Kind | Keys (required) | Produces | Accepted outcomes |
|---|---|---|---|
| `document` | optional `inputs` | a document (the reply text): research, a plan, … | produced |
| `verdict` on a document | `reviews: <document step>` | the document's approval | approved, changes requested |
| `change` | `inputs` (at least one) | a change: a new candidate tree | produced |
| `tests` | `change_from`, `commands`, optional `timeout` (default `20m`) | the tester's edits, then Octet's test evidence | tests passed, tests failed |
| `verdict` on a change | `reviews: <change step>`, `evidence_from: <tests step>` | the change's approval | approved, changes requested |

**`inputs`** lists the documents a step builds on, each as `{from: <document step>,
approval_from: <verdict step>}`. A document can only be consumed through its approval: there is
no way to name a document without the verdict step that approves it, so nothing downstream of
research can start before research is approved. An entry with `from` and no `approval_from` is a
validation error.

**Edges go to the producer.** A negative outcome always returns to the step that produced what
was rejected: a document review's rejection to its `reviews` step, a change review's rejection to
its `reviews` step, a test failure to its `change_from` step. You may spell the edge
(`on_changes_requested`, `on_tests_failed`) for readability; it must then name that producer.

**`session`**: `fresh` (the default for document and verdict steps) starts a new vendor session
for every attempt; `continue` (the default for change and tests steps) resumes the step's own last
vendor session, so a coder sent back by a failing test or a review keeps its context.

**Read-only is not a setting.** Document and verdict steps are always read-only and run in a
scratch clone (see [the guarantees](#read-only-steps-isolation-not-a-sandbox)); their profiles
must have mode `ask` (or none). Change and tests steps always write, in the live work tree.

**`commands`** are run by Octet itself, in order, in the work tree, each with `sh -c` in its own
process group. At `timeout`, or when the run is interrupted, the whole group gets SIGTERM; Octet
waits until every process in the group has exited, at most 5 s, then SIGKILLs whatever is left.
A `trap` on TERM, in the command or in anything it started (a test runner tearing down a
container or a database), gets those 5 s to clean up. When a command exits by itself, anything it left running in its group is killed
(SIGKILL) at once. Only the workflow's commands run; Octet never runs a command a model proposes
as evidence.

**A tests step runs the edited code outside any sandbox.** The commands are the workflow's, but
what they run (the tests, a build script, a `Makefile`) is the work tree's, which a change step
may have edited. So a change step that may edit files, followed by a tests step, can run any
code it writes as you, with no vendor sandbox around it, whatever its `mode` allows the agent
itself to do. Trust a workflow with a tests step as you would trust running its change step's
output.

### What `validate` and `run` check

`octet fleet validate` is static: it starts no vendor and runs no command. A run refuses to start
unless:

- `version` is 1; step IDs are unique and only letters, digits, `_` and `-`; every role, profile and reference resolves to an
  **earlier** step of the right kind; any spelled edge names the producer; every engine is known,
  its binary is found, `effort` is one the engine takes, and `mode` is a mode;
  `limits.max_rounds` is at most 50 and `limits.transient_retries` at most 20.
- **The approval gate**: every `inputs` entry names a document step and an `approval_from`
  verdict step whose `reviews` is that same document step; every change step has at least one
  input.
- **The completion gate**: the last step is a verdict reviewing a change step, with
  `evidence_from` a tests step whose `change_from` is that same change step.
- Document and verdict profiles have mode `ask` (or none); anything else is rejected, not
  overridden.
- `commands` is non-empty for tests steps.

`run` also checks that `--cwd` is in a git work tree that is not a sparse checkout, that no
other run still owns the work tree (see [Process ownership](#process-ownership)), and that the
data directory is not inside the work tree unless git ignores it or it is in a submodule (every
snapshot would otherwise hold the run's own files). A refused data directory is not created. Every vendor starts through
a small script in the data directory, so a data directory on a `noexec` mount is refused too,
before any run directory is made.

The generic guarantee is: *a change step runs only when every document in its input chain has a
current approval.* A minimal workflow with one document, its review and a coder is valid.
"Implementation starts only when the research **and** the plan are approved" is a property of the
shipped `research-plan-build` workflow, whose coder's chain is plan → research.

### The verdict reply

Octet appends the reply format to every verdict prompt. The reviewer ends its reply with one
fenced JSON block:

```json
{"verdict": "approved" | "changes_requested",
 "new_findings": [{"severity": "blocking" | "minor", "summary": "…", "file": "…"}],
 "previous": [{"id": "review_change/F3", "status": "resolved" | "open"}]}
```

- The block must end the reply: text or another fence (of any kind) after it makes the reply
  invalid. Earlier `json` fences, such as one quoted from the code under review, are ignored.
- Octet assigns finding IDs (`<step>/F<n>`), so a reviewer cannot renumber.
- `previous` must list exactly the step's findings still open before this round (all of them,
  each once). The reviewer receives every open finding with its ID.
- `approved` requires no open **blocking** finding afterwards (open minor findings are allowed and
  reported when the run completes). `changes_requested` requires at least one open finding afterwards.
- A reply that fails these checks gets one corrective prompt in the same session; if it is still
  invalid the run pauses (`invalid_output`). An invalid reply never counts as a round.

## The trust prompt

Running a project's workflow is a trust decision: it names binaries to execute and shell
commands to run, and its role instructions tell the agents what to do (a coder told to fetch and
run a script, a reviewer told to approve everything). At `run`, Octet resolves the workflow and
shows all of it: the limits, and for each step its engine, absolute binary path (with its content
hash when it is inside the work tree or the data directory), mode and sign-in, its kind, model,
effort, approval timeout and session, what feeds it, every test command, and the role's
instructions in full. When the workflow file is inside the work tree (as
`.octet/workflows/NAME.yaml` is), or a folder on the path to it is in the work tree, however that
path was typed (a link there to a file elsewhere was still chosen by the repository; the prompt
then adds where the file really is), the first line says that it came with the repository:

```
This workflow came with the repository: /Users/me/app/.octet/workflows/real-run.yaml is inside the work tree, so whoever can change the repository wrote it. Read every step, command and instruction below before you trust it.
Workflow real-run would run:
  limits: max_rounds 5 (backward jumps per edge), transient_retries 3 (retries of a transient vendor failure)
  plan: claude /Users/me/.local/bin/claude (mode ask, sign-in subscription)
      document step; model the engine's default; effort the engine's default; approval timeout 120 s; a fresh session
      builds on the task alone
      instructions:
        | Write a step-by-step plan for the task.
  review_plan: antigravity /Users/me/.local/bin/agy (mode ask)
      verdict step; model the engine's default; effort the engine's default; approval timeout 120 s; a fresh session
      reviews plan
      instructions:
        | Review the plan. Block on anything that would not work.
  implement: codex /Users/me/app/bin/codex-terra.sh (content 3b18e512d9a04c1e6f0e77c2a8b1f4d5e6a7b8c9, checked before every launch) (mode accept-edits)
      change step; model the engine's default; effort the engine's default; approval timeout 120 s; continues the session of the step it revises
      builds on plan, approved by review_plan
      instructions:
        | Implement what was approved.
  test: opencode /Users/me/.opencode/bin/opencode (mode accept-edits)
      tests step; model the engine's default; effort the engine's default; approval timeout 120 s; continues the session of the step it revises
      tests implement; each command may take 1200 s
      $ python3 -m unittest -q
      instructions:
        | Add tests for the change.
  review_change: claude /Users/me/.local/bin/claude (mode ask, sign-in subscription)
      verdict step; model the engine's default; effort the engine's default; approval timeout 120 s; a fresh session
      reviews implement, with the evidence of test
      instructions:
        | Review the change and its test evidence.
Trust this workflow and run it? [y/N]
```

Each value is shown whole and as it is: a control character, U+2028/U+2029, a Unicode
default-ignorable character (a bidirectional override, a zero-width character, a variation
selector, a tag character and the like) or any other format character (such as U+FFF9) is shown
escaped (`\u{202e}`), a line break in a binary path too, every line of a multi-line test command
on a line of its own, and every line of the instructions on a line of its own after `| `, so the
prompt cannot show something other than what would run. The prompt shows every value the trust
hash covers, and the hash covers every value shown. A workflow's `name` is the author's choice
too: it is not a sign of where the workflow came from.

On a terminal you answer y or n. Otherwise `--trust` is required (a refusal exits 2 and starts
nothing). The answer is stored under `<data_dir>/fleet/trusted/<hash>`, keyed by the hash of the
resolved content, so a changed workflow asks again. `resume` runs the content frozen in the run's
`run.json`, and checks it first: the base tree must be a git object ID; `cwd_rel` must be a plain
relative path (no root, no `..`); the task, the work tree (`top`), `cwd_rel`, the hash and every
other field but the workflow must be what the run's binding record holds, written when the run
started at `<data_dir>/fleet/trusted/runs/<run>.json` (outside the run's own folder); the
workflow must hash to that hash, which must have a trust record in this data directory; and `top`
must still be a work tree's top level. Otherwise `resume` refuses (exit 2) and runs nothing. A
run started by an older Octet has no binding record and cannot be resumed: start it again.
(`stop`, which launches nothing, needs neither record; see [Stopping](#pauses-and-decisions) for
what it trusts.) Tree and commit IDs read back from the
run's records reach git only as full object IDs, after `--end-of-options`; a vendor session ID
read back from the log reaches the vendor only in a form safe where it goes: on Claude's command
line (`--resume <id>`) only letters, digits, `-`, `_`, `.` and `:`, starting with a letter or
digit; inside Codex's, opencode's and Antigravity's resume requests any ID of at most 200
characters with no control character. Otherwise the step fails on this machine before anything
is launched. Wherever `cwd_rel` is joined to a
folder, it is checked again.

What this binds, and what it cannot: the binding and trust records keep a `run.json` edited on
its own from being resumed, and nothing in the run's folder can stand in for them. But they are
files in the same data directory, with no secret: a program that can write anywhere in the data
directory can write a matching binding record and trust record too, just as it could trust a
workflow of its own. Keep the data directory out of reach of the agents (outside the work tree:
`run` warns when it is inside).

## Watching a run, and write steps' approvals

Text output shows a header per attempt, the vendor's streamed text (control characters
stripped), each outcome, and at the end the parts of the completion record:

```
run f1795467341-a39b
▸ plan · round 1 · claude claude-sonnet-5-6
…
  → document_produced
▸ implement · round 1 · codex
…
  candidate 1 (change)
  → change_produced
▸ test · round 1 · opencode opencode/deepseek-v4.1-flash-free
  $ python3 -m unittest -q
  → tests_passed
▸ review_change · round 1 · claude claude-sonnet-5-6
…
  → change_approved
completed f1795467341-a39b
  candidate 2
  tree b578594907aa1f29d92e03ab9034175c16e47f6d
  evidence artifact 5
  approval artifact 6
  observed tree b578594907aa1f29d92e03ab9034175c16e47f6d
  git diff 5393cdf80cbdf44e72474843f748244f1dd3b233 b578594907aa1f29d92e03ab9034175c16e47f6d
```

The `git diff` line shows everything the run changed. When findings are still open (minor ones,
from any verdict step), they follow it, one per line: `open findings (N):`, then
`  <id> [minor] <summary> (<file>)`. Fleet never commits, branches or pushes: the change is left
in the work tree for you.

`--output json` writes every event as one JSON line instead (`run_started`, `attempt_started`,
`session` with the vendor's own event and the step, `candidate`, `evidence_command`,
`attempt_finished`, `retrying`, `paused`, `needs_decision`, `completed`); guidance then goes to
stderr. `completed` carries `tree`, `diff_command` and `open_findings` (each with `id`,
`severity`, `summary` and `file`). As in `octet --print --output json`, every line writes
U+0080–U+009F, the bidirectional controls and U+2028/U+2029 as `\uXXXX` escapes, wherever they
come from (the task, an agent's text, a finding, a command), so a line shown raw in a terminal
has no control for it to act on; a JSON parser reads the same string.

**Approvals.** Read-only steps never ask you: every approval they raise is denied. Write steps
use their profile's mode. On a terminal, `octet fleet` asks y/n on stderr, showing the action,
the command or files, the folder, and what allowing grants, with every character: each hidden
one (a control, zero-width or bidirectional character, a line break outside the command) shows as
its token, such as `\u{9}`. With no terminal, they are denied with a warning, as `octet --print`
does. For unattended runs, set `mode: auto` or `full-access` in the profile;
the trust prompt shows it.

## Pauses and decisions

When the run cannot decide what comes next on its own, it pauses: it records why, prints the
command that resumes it, and exits 3. On a terminal you choose the decision at once; otherwise
pass it to `resume` (off a terminal, resuming a run that awaits a decision without `--decision`
exits 2 and names the decisions it offers):

```sh
octet fleet resume RUN_ID --decision keep
octet fleet resume RUN_ID --decision rounds --rounds 8
```

Every pause can also be ended with `stop`. After a decision is logged, the next action is exact:

| Pause | Why | Decisions → next action |
|---|---|---|
| `reconcile` (change step) | A coder's attempt ended unfinished (crash, signal or transient failure) and left the tree changed. | `keep` → continue the same vendor session (or a fresh one if none was logged), told it was interrupted and its partial changes are in place · `adopt` → the current tree becomes the change's candidate; next is the tests step · `stop` |
| `reconcile` (tests step) | The tester's turn ended unfinished and left the tree changed. | `keep` → continue the tester · `adopt` → the tester's edits become a derived candidate; next is the evidence runner on it · `stop` |
| `round_limit` | A jump back would exceed `max_rounds` on that edge. | `continue` → the pending jump is taken (one round past the limit) · `rounds N` → raise the cap (it never lowers it; N above 50 is refused), then the same · `stop` |
| `stalled` | A round made no progress (below). | `continue` → go on past the stall · `rounds N` → the same, with the cap raised to N (a smaller N leaves the cap as it is) · `stop` |
| `unstable_tests` | The tree changed during the test commands on three runs of the list. | `retry` → the evidence runner starts afresh on the current tip, restart count reset · `stop` |
| `drift` | The live tree is not the tree the run last recorded. The pause shows the diffstat between the two trees and the `git diff <recorded> <live>` command that shows the whole change. | `adopt` → the live tree becomes a derived candidate (origin `drift`); next is whatever step is now due: once a change exists, its tests and then its review run again on the new candidate (the coder does not); before that, the run goes on to the next document step · `stop` |
| `access_violation` | A read-only step changed its scratch clone. Nothing it produced is used. | `retry` → a new attempt of the same step in a fresh clone · `stop` |
| `processes_running` | A process verified as the run's is still alive. Each is listed with its command. | `kill` → verified processes signalled, then the check runs again · `wait` → the check runs again · `stop` (refused while verified processes are alive) |
| `processes_unverified` | A process in a registered group is alive but cannot be shown to be the run's. Each is listed with its command, as alive now. | `release` → the listed PIDs are logged as not the run's, then the check runs again · `wait` · `stop` (refused until released) |
| `invalid_output` | A reply stayed invalid after the corrective prompt. | `retry` → a new attempt of the same step · `stop` |
| `transient_exhausted`, `local_failure`, `unknown` | Retries ran out, Octet's own side failed, or a failure Octet does not recognise. | `retry` → a new attempt of the same step (if the tree changed, `reconcile` first) · `stop` |
| `interrupted` | Ctrl+C or SIGTERM. | No decision: `resume` goes straight on (below). |

A local failure that happens while another pause waits for its decision (Octet cannot observe
the tree, or cannot remove an old scratch clone) does not replace that pause: the error is
shown, and you are asked that pause's decision; if you already gave it, `retry` (or a plain
`resume`) lets it stand and tries again.

**Stalls** pause early, before the round cap:

- a verdict step requests changes and resolves none of its own previously open findings;
- a change attempt given feedback leaves the tree exactly as it was given it;
- the same tests step fails twice in a row with the same failing commands on the same tree.

**No decision produces `TestsPassed` or `Approved`.** Only Octet's own evidence runner can
produce passing tests, and only a valid review can produce an approval.

**Interrupts.** Ctrl+C (or SIGTERM) interrupts the running turn or command, records it, and exits
130 (or 143). Octet first lets any git command it is running finish (normally milliseconds, longer
for a large repository), so a snapshot is never cut in half. `resume` needs no decision for it; what the log and the tree show decides:

- a read-only step runs again in a fresh clone;
- a write step whose vendor never started (Octet had not released it): tree unchanged → it runs
  again; tree changed → `drift`;
- a coder or tester that left the tree unchanged runs again (a coder continues its vendor
  session); one that changed the tree pauses `reconcile`;
- an interrupted evidence run starts its command list again from the first command, without
  running the tester again, if the tree is still its candidate; otherwise → `drift`.

The same rules apply after a crash or a reboot.

**Stopping.** `stop` (or `octet fleet stop RUN_ID`) records the run as stopped and leaves the tree
as it is. It prints the command that would discard the run's changes:

```
git -C TOP read-tree --reset -u BASE_TREE && git -C TOP clean -fd && git -C TOP reset -q
```

That restores the work tree to the run's starting snapshot (so it also discards any edit made
since), removes untracked files that are not in that snapshot (ignored files are kept) and leaves
the index unstaged. Octet never runs it for you. `stop` is refused (exit 3) while a verified
process of the run is alive or an unverified one has not been released.

Apart from that refusal, `stop` stops the run when its `run.json` was edited but still reads as a
run record whose workflow agrees with the run's log, and it trusts the record only as far as the
run's binding record vouches for it. When the binding record is missing (a run an older Octet
started), differs, or cannot be read, the run is still stopped and its claims on work trees released
(found from the ownership records that list the run; one whose work tree another run holds is left,
and dropped when a run next starts or resumes there), but no git runs in the work tree the record
names, the tree is not snapshotted, and no discard command is printed: one line says that the record
could not be checked, so Octet suggests no command built from it. An edit to the workflow alone,
with every field the binding record holds left as it was (the workflow's recorded hash among them),
is refused as a changed workflow, as `resume` refuses it.

`stop` fails with the error when `run.json` cannot be read as a run record (cut short, not JSON, a
field missing or of the wrong type), and when its workflow contradicts the run's log: `stop` needs
that workflow to read the log and find the run's processes. The run then keeps any claim it holds on
the work tree; when `run.json` cannot be read as a run record, every run that later starts or
resumes in that work tree fails with the same error. To clear such a run, check that no process of
it is alive: the `octet fleet` that drove it (the first number in the run folder's `lock` file is
its process id; the file stays after that process ends, so check the number does not now belong to
another program) and the processes that carry `OCTET_FLEET_ATTEMPT=<run-id>/<attempt>` in their
environment (see [the process rules](#process-ownership) for the ones `ps` does not show it on).
Then remove the run's folder, `<data_dir>/fleet/<run-id>/`, by hand. A run whose folder is gone no
longer holds the work tree once no process it recorded is alive.

## Failures and retries

How a turn that did not reply failed decides what happens:

| Class | Examples | Action |
|---|---|---|
| Transient | usage or rate limit, overloaded, network error, the vendor process exiting mid-turn | retry, if the tree is unchanged |
| Config error | model not found, binary missing, not logged in | fail the run at once, with the error |
| Local failure | Octet's journal or disk, a snapshot that failed | pause |
| Unknown | anything not matched | pause |

Retries wait 1, 5, then 15 minutes, or until the reset time a usage-limit error names when that
is later, but never more than a day. Claude names its reset as a Unix time (`…|<epoch>`). Codex
names a local clock time ("…or try again at 9:04 AM."): Octet reads the local clock (it runs
`date` once, for at most two seconds) and waits for the next time the clock shows it, today if
still ahead. A time that passed within the last hour counts as now, so the usual backoff applies
(Codex names the minute, and a retry at that minute can fail a few seconds before the real
reset); an older time means tomorrow. Across a daylight-saving change the wait can be an hour
off. A text whose time cannot be read falls back to the backoff. Antigravity's quota refusal
("⚠ Individual quota reached. … Resets in 28h18m17s.") is a usage limit too; Octet does not read
the duration it names, so the backoff applies. The wait is in the log, so a
restarted run still waits it out. After `transient_retries`, the run pauses
`transient_exhausted`; `resume --decision retry` tries again, and starts a fresh count: the next
transient failure is retried after the 1-minute backoff again.

The errors Octet recognises per provider (from their real texts) are in
`crates/octet-fleet/src/classify.rs`, each a test case naming where it was seen.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Completed (or stopped by `stop`). |
| 1 | Failed: a config error, or a failure the run cannot pause on. |
| 2 | Usage or validation error; an untrusted workflow off a terminal; a work tree that is not a git work tree or is a sparse checkout; `resume` of a paused run off a terminal without the `--decision` it needs, or with one the pause does not offer; no such run; a data directory inside the work tree that git does not ignore, or on a `noexec` mount; or a run refused because another run owns the work tree or another Octet is driving it. Nothing ran. |
| 3 | Paused; the resume command is printed. Also a `stop` the run refuses. |
| 130 | Interrupted by SIGINT (Ctrl+C). |
| 143 | Interrupted by SIGTERM. |

## What a completed run guarantees

The guarantees below are quoted from the design (the `>` blocks are its exact words; `<run>` is
the run's directory). The plain text around them explains and is not part of the quotation.

### The invariant

> The run is recorded `Completed` only when:
>
> **The final reviewer approved candidate K with tree T, under evidence record E and the
> document approvals A (in the shipped workflow, the plan's and through it the research's); E is
> a complete passing record for T (for every command, the tree Octet observed immediately before
> releasing it and immediately after it exited, both persisted in E, equals T); E and
> the approval were produced under A, each of which is the current approval of the current
> document; and the runner's last observation of the live workspace,
> taken immediately before writing `completed` and persisted in that record, equals T.**

The `completed` lines at the end of a run are these parts: candidate K, tree T, evidence E,
approval, and the observed tree.

### The test evidence

The tester's own turn is never evidence. After it, Octet snapshots the tree (the tester's edits
become a derived candidate) and runs the workflow's commands itself.

> **The guarantee: for every command, the tree Octet observed immediately before releasing it and
> immediately after it exited equals T, and both observations are persisted in the evidence
> record.**

On the first observation that differs, the record so far is void: the observed tree becomes a
new candidate and the whole command list starts again (at most 2 restarts; a third pauses
`unstable_tests`).

> This catches a command that changes a fixture and a later one that uses and restores it (the
> first post-observation differs), and an edit made by anyone between two commands (the next
> pre-observation differs). It cannot see a change made and undone within a single command's
> lifetime, by that command or by anyone else

### Read-only steps: isolation, not a sandbox

K is the candidate the step is given.

> v1 promises **isolation of the user's workspace, plus detection**, not OS-level write
> prevention:
>
> - Every document and verdict attempt runs in a **scratch clone**: `git clone --shared
>   --no-checkout` of the repo into `<run>/attempts/<id>/tree`, then a detached checkout of the
>   candidate's commit, with the vendor's cwd at the same relative path as `--cwd`. The reviewer
>   sees exactly K, and an edit, an index change or a ref change lands in the clone, not in the
>   user's checkout or refs.
> - The runner **denies every approval** a read-only step raises.
> - The clone's tree is compared before and after; any change is `AccessViolation`. The verdict
>   is discarded and the run pauses with the diff. Nothing an `AccessViolation` produced is
>   adopted.
> - **Not promised**: a vendor writing outside its working directory by absolute path. Such a
>   write into the user's workspace is still caught by the drift check at the next transition.

### Snapshots: sparse checkouts and submodules

> `snapshot::take` builds a tree without touching the user's index, HEAD or branches.

Each snapshot is kept alive by a ref, `refs/octet-fleet/<run>/<seq>`.

> **Octet's git switches off the repository's own filter drivers.** A snapshot hashes new and
> changed files, which would run any clean filter `.gitattributes` or `.git/info/attributes` names,
> and an agent that can write `.git/config` could define one. So every git command the snapshots
> make (in the work tree and in a reviewer's clone) switches off each filter driver defined in the
> repository's own config (the `local` and `worktree` scopes, and the files they include):
> `-c filter.<name>.clean= -c filter.<name>.smudge= -c filter.<name>.process=
> -c filter.<name>.required=false`. A driver the repository's config only marks `required` gets
> `-c filter.<name>.required=false` alone, so the repository cannot make a snapshot fail with it.
> Drivers from your global and system config keep working (Git LFS, say). Each driver is named by
> the exact bytes git lists, so a name that is not valid UTF-8 is switched off too. A driver whose
> name holds `=` or a line break cannot be named exactly that way, so a repository that defines one
> is refused; so is one whose config cannot be listed. The octet hub switches drivers off for the
> phone's reads by the same rule. The config is listed just before each git command, not at it: a
> process a step left running could add a driver between the listing and the command, and that one
> would run.
>
> What that costs: with a driver of the repository's own switched off (git-crypt, or
> `git lfs install --local`), the snapshots under `refs/octet-fleet/*` hold the content unfiltered:
> the plaintext of encrypted files, and whole large files in the repository's object store. And for
> a driver the repository only marks `required`, Octet passes `required=false`, which also turns
> off a `required` of your own global config for it: if your own program for that driver fails, a
> fleet snapshot or a phone read goes on with the unfiltered content instead of failing. The
> phone's commit is not affected: it passes no overrides.

> **No hook from a hooks folder runs in a snapshot.** Every git command the snapshots make runs with
> `-c core.hooksPath=/dev/null`, so git runs no hook from the repository's hooks folder
> (`.git/hooks`) or from a folder `core.hooksPath` names. That setting does not switch off a hook
> defined by a `hook.*` key. When the repository's own config sets one, the snapshot fails, with a
> message that names the key (not its value) and says what to do if you did not set it; a hook of
> your own belongs in your global git config. For an ordinary key name (ASCII letters, digits, `.`,
> `-` and `_`) it shows the command: remove it (`git config --local --unset-all <key>` in that
> repository). For a name with any other character, which a shell could act on in a pasted command,
> it shows no command: it names the key, with hidden characters drawn as `\u{…}` tokens, and says to
> remove that key from the repository's `.git/config` by hand. While the key is there,
> `octet fleet stop` of a run in that repository is refused the same way, so remove the key, then
> stop or resume. A `hook.*` key in your own global config is yours and is left alone: a git that
> supports hooks defined in config runs it during the snapshots.

> **sparse checkouts are refused** at validation (`core.sparseCheckout` set, or any index entry
> with `skip-worktree`): clearing the flag would record the absent files as deleted, and keeping
> it would hide edits.

The run's own state lives in `<data_dir>`, which never reaches a snapshot: `run` refuses a data
directory inside the work tree unless git ignores it, or it is in the git directory or inside a
submodule. Such a data directory is allowed but `run` warns about it as it starts: the run's
records (`run.json`, the log, the evidence) are what later decisions trust, and a step that can
write there (one in mode `auto` or `full-access`, or any write step when the folder is not under
`.git`) could change them. Keep the data directory outside the work tree when a write step runs
with a broad mode.

> A dirty start is fine: the base candidate includes it, and the patch is relative to it.
> Submodules are captured as their recorded gitlink; content changes inside a submodule are not
> seen

"At validation" means when `octet fleet run` checks the work tree before it starts (exit 2);
`octet fleet validate` itself does not look at git.

### Accepted work is never repeated

> The guarantee is precisely: **a step whose `attempt_finished` is durable is never repeated.** A
> child that finished just before the parent crashed is an unfinished attempt and goes to
> reconciliation.

### Process ownership

> **No execution before registration.** No vendor binary and no test command runs until its
> identity is durable in the log. Both are started **held** by an Octet-controlled gate and
> released only afterwards.

Each vendor is started through a per-attempt gate script that records its PID and waits for
Octet's go-ahead; each test command waits on a pipe for its go line. Processes carry an
`OCTET_FLEET_ATTEMPT=<run>/<attempt>` marker in their environment. While a run is driven, Octet
holds a lock on the run and on the work tree, and keeps a record of every run that may still have
a writer on the work tree.

> A writer is admitted only when no run other than the one being driven is listed.

`run`, `resume` and `stop` all check that record first, and a refusal names the run to `resume`
or `stop` first. Octet signals only processes it verifies as the run's: the marker, a PID and
start time it recorded, or a descendant (by parent PID) of a verified process. The last rule is
there because macOS hides the environment of Apple's own binaries (`/bin/sh`, `sleep`, `git`)
from `ps`, so the marker cannot be seen on a run's shell children. A live verified parent really
started its child, and an orphan is reparented to PID 1, so no stranger is verified this way.
Octet itself and the processes that started it (its parent, that one's parent, and so on: a
tmux server a coder once started, say) are never counted, even when they carry a marker. On
macOS a marker counts only on a process of the same user as Octet: `ps` shows no environment for
another user's process, so a marker seen there is spelled in its arguments, and another account
could otherwise make its own process look like the run's and hold up `stop`.

> `kill` signals **only verified processes** (SIGTERM, SIGKILL after 5 s), then the check runs
> again.

The locks and the ownership record live in the data directory, so they protect a work tree only
among runs that share one: two runs on the same repository with different `--journal-dir`s do not
see each other, and both may write to it. Use one data directory per repository.

A process's identity is its PID and start time (on macOS from `ps`, to the second; on Linux the
start in clock ticks since boot, from `/proc`). On Linux it holds no boot ID, so after a reboot a
new process with the same PID and the same tick count would match a recorded identity; that
needs the same PID at the same moment after boot, and a `kill` is still yours to approve.

## Where things live

`<data_dir>` is `--journal-dir`, else `$XDG_DATA_HOME/octet/rust-preview`, else
`~/.local/share/octet/rust-preview`.

| Path | What |
|---|---|
| `<data_dir>/fleet/<run-id>/run.json` | The resolved workflow, its hash, the task, the work tree, the starting snapshot. Written once. |
| `<data_dir>/fleet/<run-id>/log.jsonl` | The durable log: the authority on what was accepted. |
| `<data_dir>/fleet/<run-id>/artifacts/` | Documents, verdicts, patches and evidence, by artifact ID. |
| `<data_dir>/fleet/<run-id>/attempts/<n>/` | Each attempt's gate, process registry, vendor journal and (while it runs) scratch clone. |
| `<data_dir>/fleet/trusted/<hash>` | Workflows you trusted. |
| `<data_dir>/fleet/worktrees/<hash>.lock`, `.json` | The work tree's lock and ownership record. |
| `refs/octet-fleet/<run>/<seq>` in your repo | Keep-alive refs for the run's snapshots. |

Run IDs look like `f1795467341-a39b` (start time in seconds, then a random tag), so they sort by
time. Everything is owner-only. The log and the pause details record leftover processes with
their full command line, which may include anything a vendor passed on its command line.

## Providers

Checked on a real run on 2026-11-24, each driving at least one step: Claude Code 2.1.289, Codex
CLI 0.154.0, opencode 1.18.25 and Antigravity (`agy`) 1.5.5.

- **Claude**: a fresh session gets its ID with its first turn, so an attempt interrupted before
  that has no session to continue and starts fresh.
- **Codex**: if your `~/.codex/config.toml` names a model your account cannot use, point the
  profile's `binary` at a wrapper that pins one (above). Codex's usage window is small; see
  [Failures and retries](#failures-and-retries).
- **opencode**: its free models share one account-wide quota. Octet's own agents enforce the
  profile's mode, and a `continue` step resumes the opencode session. Fleet does not delete the
  opencode sessions a run creates; `opencode session delete <id>` does.
- **Antigravity**: a project's tracked `.agents` configuration is checked out into a read-only
  step's scratch clone too. Fleet never trusts it for you: Octet refuses to start `agy` in a
  folder whose `.agents` configuration was not trusted for that path and content (`/trust` in
  the terminal interface), and a scratch clone is a new path each attempt, so such a step fails
  with that refusal rather than loading the configuration. Octet runs `agy` with its own
  settings folder under `<data_dir>/antigravity/`. On an `agy` version Octet has not been
  checked against, the notice saying so appears once per `octet fleet` run, in the output and
  journal of the first step that connects, not in every step's.

## Not in v1

- A terminal UI view of runs (the JSON event stream is there for one).
- Parallel steps, or edges other than back to the producer.
- Running test commands a model proposes; discarding partial edits automatically; committing,
  branching or pushing; showing runs on the phone.
- An OS sandbox for read-only steps (see above).
- Sparse checkouts (refused) and changes inside submodules (not seen).
- A time limit on a vendor's turn: a turn that never ends (a vendor retrying a spent quota on its
  own, for example) waits until you press Ctrl+C.
