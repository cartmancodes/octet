//! The fake vendor's scripts, named once for `protocol-child` and the tests
//! that drive it. A prompt with one of these texts (or, where noted, a
//! `--model` value or launch argument) runs that script.

/// Codex, Claude, opencode and Antigravity: hold the turn open until interrupted.
pub const HOLD: &str = "hold";
/// Codex: hold the turn, after a text marker that the turn is named.
pub const HOLD_MARKED: &str = "hold-marked";
/// Codex: name the turn late, so steers are held and cancels wait.
pub const LATE_START: &str = "late-start";
/// Codex: refuse `turn/start` after a pause.
pub const REFUSE_START: &str = "refuse-start";
/// Codex: hold the turn and exit when asked to interrupt it.
pub const DIE_ON_INTERRUPT: &str = "die-on-interrupt";
/// Codex, Claude, opencode and Antigravity: ask for one approval and echo the answer.
pub const APPROVAL: &str = "approval";
/// Codex, Claude, opencode and Antigravity: ask for nine approvals at once.
pub const APPROVALS_9: &str = "approvals-9";
/// Codex: a file change starts, then asks for approval.
pub const FILE_APPROVAL: &str = "file-approval";
/// Claude: ask for an approval, then cancel the request.
pub const APPROVAL_CANCEL: &str = "approval-cancel";
/// Codex and Claude: a failed turn that says the session's model is not
/// supported (Claude's comes as the API error reply `model_not_found`).
pub const MODEL_REFUSED: &str = "model-refused";
/// Codex: a tool with large output.
pub const BIGTOOL: &str = "bigtool";
/// Codex: a tool with large output in lines, some quoted, as real command
/// output is: escaped in the frame.
pub const BIGTOOL_ESCAPED: &str = "bigtool-escaped";
/// Codex: output for another thread that must not show, and no turn end.
/// opencode: the same, for another session.
pub const CHATTER: &str = "chatter";
/// Codex: a failed turn (usage limit). opencode and Antigravity: an error reply
/// to the prompt.
pub const FAIL: &str = "fail";
/// Codex: a failed turn whose message is nested JSON.
pub const FAIL_NESTED: &str = "fail-nested";
/// Codex: three agent messages, "First." (in two deltas) and "Second." (only
/// completed) back to back, then a command and "Third.".
pub const MESSAGES: &str = "messages";
/// Codex: the skills change mid-turn (`skills/changed`), then a normal reply.
pub const SKILLS_CHANGED: &str = "skills-changed";
/// Codex: a slow turn of dots.
pub const SLOW: &str = "slow";
/// Codex: echo the thread and turn parameters received. opencode: echo the
/// launch arguments, environment, model, modes and how the session was opened.
/// Antigravity: echo the launch arguments, its settings file, how the session
/// was opened, the options set so far and the prompts before this one.
pub const PARAMS: &str = "params";
/// Claude: one tool use.
pub const TOOL: &str = "tool";
/// Codex, Claude, opencode and Antigravity: one tool whose result is an error.
pub const TOOL_FAIL: &str = "tool-fail";
/// Codex: an MCP call whose elicitation Octet declines completes all the same.
pub const MCP_DECLINED_DONE: &str = "mcp-declined-done";
/// Codex: [`MCP_DECLINED_DONE`], then a second call to that server, which asks
/// nothing, runs and fails.
pub const MCP_DECLINED_DONE_THEN_FAILED: &str = "mcp-declined-done-then-failed";
/// Claude: a command that asks first, naming its call. Denied, its result is
/// the refusal; allowed, it runs and fails.
pub const TOOL_ASKED: &str = "tool-asked";
/// Claude: the request ID of the `TOOL_ASKED` script's permission request.
pub const TOOL_ASKED_ID: &str = "perm-3";
/// Claude: a turn that ends with a background task running; when the task
/// finishes, Claude starts a turn of its own that replies
/// [`BACKGROUND_REPLY`].
pub const BACKGROUND: &str = "background";
/// Claude: like [`BACKGROUND`], but no turn follows the task's end.
pub const BACKGROUND_QUIET: &str = "background-quiet";
/// The reply of the turn Claude starts after [`BACKGROUND`]'s task.
pub const BACKGROUND_REPLY: &str = "saw BGDONE";
/// Claude: a failed result with error details.
pub const ERRORS: &str = "errors";
/// Claude: echo the launch arguments.
pub const ARGV: &str = "argv";
/// Claude: echo the permission modes requested so far.
pub const MODES: &str = "modes";
/// Claude: answer held mode switches (with `HANG_MODE`).
pub const FLUSH: &str = "flush";
/// Claude: a result without `is_error`.
pub const NO_IS_ERROR: &str = "no-is-error";
/// Claude: 200 one-character deltas, then the result.
pub const DELTA_BURST: &str = "delta-burst";
/// Claude: 3000 deltas of 100 characters in one burst, which Octet joins
/// into fewer, larger texts.
pub const DELTA_FLOOD: &str = "delta-flood";
/// Claude: 3000 tool calls in one burst, each an event of its own, far more
/// than a stalled reader can take.
pub const TOOL_FLOOD: &str = "tool-flood";
/// Claude: a main reply, then a subagent's (Task tool) messages.
pub const SUBAGENT: &str = "subagent";
/// Claude: a result whose session ID holds an escape sequence.
pub const ODD_SESSION: &str = "odd-session";
/// Claude: a reply tagged with an API error other than a refused model, in
/// a turn that succeeds.
pub const API_ERROR_REPLY: &str = "api-error-reply";
/// Claude: a local command's output, then its reply, whose model is the
/// placeholder `<synthetic>`.
pub const SYNTHETIC: &str = "synthetic";
/// Claude: show every inherited variable whose name starts with
/// `ANTHROPIC_` or `CLAUDE_CODE_`, as `NAME=value` lines in name order: in
/// one tool result, then as one reply streamed in three deltas, cut 7 and 20
/// bytes into the value of the first line holding an Anthropic key (else the
/// first line's).
pub const ENV_ECHO: &str = "env-echo";
/// Codex: a huge unknown server request, then a huge unknown turn status.
pub const ODD_STRINGS: &str = "odd-strings";
/// Codex: hold the turn and acknowledge interrupts without ending it.
pub const IGNORE_INTERRUPT: &str = "ignore-interrupt";

/// Claude launch argument (`--model`): exit at the handshake with stderr.
pub const DIE_STDERR: &str = "die-stderr";
/// Claude launch argument: report `auto` at the handshake.
pub const REPORT_AUTO: &str = "report-auto";
/// Claude launch argument: report `plan` at the handshake.
pub const REPORT_PLAN: &str = "report-plan";
/// Claude launch argument: hold mode switches until `FLUSH`.
pub const HANG_MODE: &str = "hang-mode";
/// Claude launch argument: confirm every switch as `plan`.
pub const ODD_MODE: &str = "odd-mode";
/// Claude launch argument: confirm switches after 2.5 seconds.
pub const LATE_MODE: &str = "late-mode";
/// Claude launch argument: refuse every switch.
pub const REJECT_MODE: &str = "reject-mode";
/// Claude launch argument: run a `SessionStart` hook before the handshake's
/// reply, whose frames name the session, as Claude does with a plugin's hook.
pub const START_HOOK: &str = "start-hook";
/// Claude launch argument: run a slow `SessionStart` hook whose frames, which
/// name the session, come after the handshake's reply and before any turn.
pub const SLOW_START_HOOK: &str = "slow-start-hook";

/// Claude `--model`: a model Claude does not know. Like Claude Code 2.1, it
/// names it in `init` and refuses it with the turn's first reply, an API
/// error message (`error: "model_not_found"`), then a failed result.
pub const CLAUDE_UNKNOWN_MODEL: &str = "claude-unknown-fixture";
/// Codex `--model`: a model this account cannot use. Like Codex, it opens
/// the thread on it and fails each turn, saying the model "is not
/// supported" for the account.
pub const CODEX_UNSUPPORTED_MODEL: &str = "gpt-unsupported-fixture";

/// Codex `--model`: refuse to open the thread.
pub const REFUSE_THREAD: &str = "refuse-thread";
/// Codex `--model`: refuse to start a compaction.
pub const REFUSE_COMPACT: &str = "refuse-compact";
/// Codex `--model`: refuse `thread/settings/update`, as a Codex without that
/// (experimental) method does.
pub const REFUSE_SETTINGS: &str = "refuse-settings";
/// Codex `--model`: report a stricter policy than asked for.
pub const REPORT_STRICTER: &str = "report-stricter";
/// A model the fake Codex lists only when asked for hidden models too, as
/// Codex can list one that its picker leaves out but it still accepts.
pub const CODEX_HIDDEN_MODEL: &str = "gpt-hidden-fixture";
/// The effort the fake Codex's model refuses, as `gpt-5.6-terra` refused
/// `minimal` while Codex offered it: Codex takes it on the thread with the
/// turn, then fails that turn, and every compaction after it, until another
/// level is set.
pub const CODEX_REFUSED_EFFORT: &str = "minimal";

/// The reply the fake Codex gives a prompt with no script.
pub const CODEX_REPLY: &str = "Hello fixture";
/// The reply the fake Claude gives a prompt with no script.
pub const CLAUDE_REPLY: &str = "Hello Claude";
/// The reply the fake opencode gives a prompt with no script.
pub const OPENCODE_REPLY: &str = "Hello opencode";

/// The reply the fake Antigravity gives a prompt with no script.
pub const AGY_REPLY: &str = "Hello Antigravity";
/// Antigravity: the name of the skill the fake lists as a slash command.
pub const AGY_SKILL: &str = "fixture-agy-skill";
/// Antigravity: resuming this session ID fails ("Failed to read session
/// missing-session").
pub const AGY_MISSING_SESSION: &str = "missing-session";
/// Antigravity: write `fixture.txt`; it asks only in mode `default`.
pub const AGY_EDIT: &str = "agy-edit";
/// Antigravity: a command that never asks, whatever the mode. A
/// `session/cancel` during the turn, or within 300 ms of the command's
/// `completed` frame, ends it `cancelled` with no text; otherwise the text
/// `ran unasked` and `end_turn`. A cancel while no turn runs is ignored.
pub const AGY_UNASKED: &str = "agy-unasked";
/// Antigravity: an edit starts, then waits for the next
/// `session/set_config_option` before it completes without asking.
pub const AGY_SLOW_EDIT: &str = "agy-slow-edit";
/// Antigravity: the agent switches itself to mode `plan`, then replies.
pub const AGY_TO_PLAN: &str = "agy-to-plan";
/// Antigravity: the agent switches itself to mode `auto`, then holds until a
/// cancel; it then waits for a `session/set_config_option`, answers it, says
/// `late` and only then ends the turn `cancelled`.
pub const AGY_TO_AUTO: &str = "agy-to-auto";
/// Antigravity: the agent switches itself to model `claude-fixture`, then replies.
pub const AGY_NEW_MODEL: &str = "agy-new-model";
/// Antigravity: an `invoke_subagent` tool call, then a reply.
pub const AGY_SUBAGENT: &str = "agy-subagent";
/// Antigravity: a normal reply, then, once the turn has ended, the agent
/// switches itself to mode `plan`.
pub const AGY_IDLE_PLAN: &str = "agy-idle-plan";
/// Antigravity: waits for a `session/set_config_option`, answers it, then runs
/// [`AGY_UNASKED`], cancel window included; a cancel before the
/// `set_config_option` ends the turn `cancelled`.
pub const AGY_LATE_COMMAND: &str = "agy-late-command";
/// Antigravity: 1,025 `read` tool calls, then a reply. A `session/cancel`
/// while they stream, or within 300 ms of the last one's `completed` frame
/// (`call-1025`), ends the turn `cancelled` with no text. A cancel while no
/// turn runs is ignored.
pub const AGY_FLOOD: &str = "agy-flood";
/// Antigravity: a command starts and the turn holds; a cancel makes the agent
/// ask for permission. A rejection (`deny`) fails the tool call; any other
/// answer completes it and says `allowed on cancel`. Either way the turn then
/// ends `cancelled`.
pub const AGY_ASK_ON_CANCEL: &str = "agy-ask-on-cancel";

/// Antigravity: the reply is [`AGY_QUOTA_REPLY`] alone and the turn ends
/// `end_turn` with no token count, as `agy` 1.5.21 answered on 2026-12-24
/// once the account's quota had run out.
pub const AGY_QUOTA: &str = "agy-quota";
/// What `agy` 1.5.21 replied, exactly, when the account's quota had run out
/// (its own log called it `RESOURCE_EXHAUSTED (code 429)`).
pub const AGY_QUOTA_REPLY: &str = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 28h18m17s.\n";

/// opencode model value: once set, every later mode switch is refused with
/// "unknown agent" (the first one, right after the model, still succeeds).
pub const OPENCODE_REJECT_MODE: &str = "reject-mode";
/// opencode model value: offers the same effort levels as the free model,
/// and each `effort` or `mode` request writes `asked-<option>` in the
/// working directory, then waits for `release-<option>` there before its
/// reply, so a test can act while the request is in flight.
pub const OPENCODE_GATED: &str = "gated-options";
/// opencode model value: refused, as opencode 1.18.25 refuses a model it
/// does not list ("Invalid params: model not found").
pub const OPENCODE_UNKNOWN_MODEL: &str = "opencode/unknown-model";
/// opencode: hold the turn while another session asks for a permission;
/// the answer is echoed and ends the turn.
pub const OPENCODE_OTHER_PERMISSION: &str = "other-permission";
/// opencode: hold the turn, and ask for a permission when it is cancelled;
/// the answer is echoed and ends the turn.
pub const OPENCODE_PERMISSION_ON_CANCEL: &str = "permission-on-cancel";
/// opencode: ask to edit `fixture.txt`; once allowed, ask Octet to write the
/// file with `fs/write_text_file`, as opencode 1.18.25 does although Octet
/// offers no file system, then echo that reply's error code and end the turn.
pub const OPENCODE_EDIT: &str = "opencode-edit";
/// opencode: read `/w/.env`, asking first as opencode 1.18.25 does: the tool
/// call names the file, the permission request that follows names none.
/// The answer is echoed and ends the turn.
pub const OPENCODE_READ_ENV: &str = "opencode-read-env";
/// opencode 2.x: followed by a tool's name, ask to use that tool, as
/// opencode 2.7.0 does (the request names the tool in `name`); the answer is
/// echoed and ends the turn, except that a rejection ends it `cancelled`,
/// with no text.
pub const OPENCODE_TOOL_ASKS: &str = "opencode-tool-asks ";
/// opencode 2.x: followed by a tool's name, the model calls that tool
/// although opencode does not offer it: the three frames opencode 2.7.0 sends,
/// the last a failure saying so; then the turn ends with a reply.
pub const OPENCODE_UNAVAILABLE: &str = "opencode-unavailable ";
/// opencode 2.x: followed by an ending, a subagent starts although the agent
/// denies it, announced as opencode 2.7.0 announces one it then refuses; then
/// it completes (`completes`), shows some output (`reports`), or nothing more
/// comes (`silent`; `silent-late` when the model takes 2.5 s to write the
/// call; `unwritten` when it never finishes writing it). The turn is held
/// until it is cancelled. With `refused-late` the model takes 2.5 s to write
/// the call, and opencode then refuses it as in [`OPENCODE_UNAVAILABLE`].
pub const OPENCODE_SUBAGENT: &str = "opencode-subagent ";
/// opencode: end the turn `cancelled` although nobody cancelled it.
pub const OPENCODE_ENDS_CANCELLED: &str = "opencode-ends-cancelled";
/// opencode: run `ls` in `sub`, asking first as opencode 1.18.25 does: the
/// tool call's update names the folder (`workdir`), the permission request
/// that follows names none. The answer is echoed and ends the turn.
pub const OPENCODE_WORKDIR: &str = "opencode-workdir";
/// opencode: a slash command the fake lists that runs as a subagent, as a
/// command with `subtask: true` does in opencode 1.18.25: its `task` tool
/// call starts, then nothing comes (the subagent's approval requests never
/// reach the client) until the turn is cancelled.
pub const OPENCODE_SUBTASK: &str = "fixture-subtask";
/// opencode: the name of the skill the fake lists as a slash command.
pub const OPENCODE_SKILL: &str = "fixture-opencode-skill";
/// opencode: list the commands again, adding `OPENCODE_LATE`, as opencode
/// does when its commands change, then end the turn.
pub const OPENCODE_RELIST: &str = "opencode-relist";
/// opencode: the command `OPENCODE_RELIST` adds to the list.
pub const OPENCODE_LATE: &str = "fixture-late";

/// Goal objective (`/goal …`): one step, then completion with evidence.
pub const GOAL: &str = "fixture-goal";
/// Goal objective: hold each goal turn open until interrupted.
pub const GOAL_HOLD: &str = "fixture-hold";
/// Goal objective: fail each goal turn.
pub const GOAL_FAIL: &str = "fixture-fail";
/// Goal objective: Codex and Claude answer every goal turn without the
/// completion marker and run no tool.
pub const GOAL_STALL: &str = "fixture-stall";
/// Goal objective: Codex answers as for [`GOAL_STALL`], but the goal's second
/// turn runs a command.
pub const GOAL_STALL_TOOL: &str = "fixture-stall-tool";
/// Goal objective: Codex answers as for [`GOAL_STALL`], and every turn tries
/// two MCP calls whose elicitations Octet declines and a command that Codex's
/// own review declines.
pub const GOAL_STALL_DECLINED: &str = "fixture-stall-declined";
/// Goal objective: Codex answers as for [`GOAL_STALL`], but the goal's second
/// to fifth turns each complete one item of a kind Octet does not show: a web
/// search, an image view, a dynamic tool call and a subagent call.
pub const GOAL_STALL_UNSHOWN: &str = "fixture-stall-unshown";
/// Goal objective: opencode never writes the completion marker, and every turn
/// asks for a call it ends as completed even when it was rejected, as opencode
/// 2.7.0 does for its `execute` tool.
pub const GOAL_STALL_REJECTED: &str = "fixture-stall-rejected";
/// How every goal prompt starts; `octet_core::goal::PROMPT_PREFIX` must
/// match (a test in octet-core pins it).
pub const GOAL_PROMPT_PREFIX: &str = "Octet active goal: ";

/// Whether `text` is the goal prompt for `objective`.
pub fn is_goal_prompt(text: &str, objective: &str) -> bool {
    text.strip_prefix(GOAL_PROMPT_PREFIX)
        .and_then(|rest| rest.strip_prefix(objective))
        .is_some_and(|rest| rest.starts_with('\n'))
}

/// Claude: the request ID of the `APPROVAL` script's permission request.
pub const APPROVAL_ID: &str = "perm-1";
/// Claude: the request ID `APPROVAL_CANCEL` asks for and then cancels.
pub const CANCELLED_APPROVAL_ID: &str = "perm-2";
/// Codex and Claude: `APPROVALS_9` numbers its requests `cap-1` … `cap-9`.
pub const CAP_PREFIX: &str = "cap-";

/// The environment variable that names a fleet script (JSON) for
/// `protocol-child`. Set, and with a prompt whose first line is an
/// `[octet-fleet ` header, the Codex and Claude fakes perform that header's
/// scripted turn (see the `fleet` module of `protocol-child`) instead of
/// choosing a scenario by the prompt's text. Unset, nothing changes.
pub const FLEET_SCRIPT_ENV: &str = "OCTET_FLEET_SCRIPT";
