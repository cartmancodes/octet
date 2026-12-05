# Claude BYOK Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the Claude provider run either on Claude Code's own subscription login or on the owner's Anthropic API key. The key is kept in the OS keychain and passed only to the `claude` process, and the choice is made per session.

**Architecture:**
- A new `octet_engine::auth` module holds the sign-in type, the key's secret type and shape check, `settings.json`, and the key store.
- The store runs `security` or `secret-tool`, with an owner-only file as the fallback.
- The Claude provider's `prepare` step reads the key in key mode. One allow-listed module, `live/claude_auth.rs`, turns it into launch variables. The driver adds those to the child and removes inherited credential variables.
- The driver masks the key in every event and error it emits.
- The sign-in rides on `Config.auth`. It is recorded in the journal header and resolved by the `octet` binary: explicit `--auth`, then the journal on resume, then the stored default. That covers the CLI, the hub and the phone at once.
- The TUI gets `/auth`, and fleet profiles get `auth:`.

**Tech Stack:** Rust 2024 workspace (`octet`, `octet-engine`, `octet-core`, `octet-store`, `octet-proc`, `octet-tui`, `octet-fleet`, `octet-testkit`), tokio, serde_json, crossterm. No new crates.

**Spec:** `docs/superpowers/specs/2026-12-06-claude-byok-design.md` (approved; amended 2026-12-06 while planning: the token variable is used for both key kinds, and a dummy-key test replaces the init-frame check). Read it before starting any task.

## Global Constraints

- **Dependencies and licences.** No new crates. `deny.toml` stays unchanged, and so does the guard test `no_keychain_crate_is_a_dependency`.
- **Gate.** Every task passes `make rust-check` (fmt, clippy `-D warnings`, doc, test). Cargo runs through `scripts/rust-env.sh`. If `cargo` isn't on PATH, use `scripts/rust-env.sh cargo …`.
- **Linux.** Linux must still build. All macOS-only code goes behind `#[cfg(target_os = "macos")]` and Linux-only code behind `#[cfg(target_os = "linux")]`.
- **Where the key may be named.** Only `crates/octet-engine/src/live/claude_auth.rs` may name `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_CUSTOM_HEADERS`. Only `crates/octet-engine/src/auth/store.rs` may contain the marker `find-generic-password`. Every other file under `crates/`, `scripts/` and `.github/`, including tests, must pass the guard unchanged.
- **Where the key may appear.** Never in argv, `Debug`/`Display` output, journals, events, error strings or log lines. It may appear only as stdin to `security`/`secret-tool`, in the `<data dir>/claude.key` fallback (mode 0600), and as the child's environment value.
- **Redacted form.** The first 10 characters, then `…`, then the last 4. For example `sk-ant-usr…abcd`.
- **Key shape.** It starts with `sk-ant-api` or `sk-ant-usr`. It is 40 to 256 bytes long. Every character is in `[A-Za-z0-9_-]`.
- **Workspace ID shape.** It starts with `wrkspc_`, followed by 1 to 64 characters from `[A-Za-z0-9]`.
- **Store service.** On macOS: service `dev.octet.claude-key`, account `octet`. On Linux: attributes `service dev.octet.claude-key account octet`.
- **Child environment.** Key mode always removes the four variables above. It sets `ANTHROPIC_AUTH_TOKEN=<key>` for both key kinds, and sets `ANTHROPIC_CUSTOM_HEADERS=anthropic-workspace-id: <id>` only when a workspace is stored. Subscription mode changes nothing.
- **Error text.**
  - No key stored: exactly `No key stored: run octet auth set-key, or use --auth subscription`.
  - `--auth` with another engine: exactly `--auth applies only to --engine claude`.
  - Both exit 2 from the CLI.
- **Repo rules.** Octet master is fixed forward, never reverted or force-pushed. Commit on `feat/claude-byok` and never push without the owner's say-so. Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- **Real keys stay out.** Never put a real key in a test, fixture, doc or commit. Tests use dummies such as `sk-ant-usr-` followed by `0123456789abcdefghijklmnopqrstuvwxyz`.

## Review Focus

1. **A key split across streamed text deltas.** Claude streams replies in pieces, so the key can arrive half in one delta and half in the next. Neither piece may reach the journal unmasked. Owner: Task 5, test `a_key_split_across_deltas_is_masked`.
2. **A key-mode session whose parent shell already exports a credential variable.** For example, a user with an `ANTHROPIC_API_KEY` set for opencode. The child must not see it. Owner: Task 4, test `key_mode_removes_inherited_credentials` (checks `env_remove`). Task 5 checks it end to end with the fake child.
3. **Resuming with no journal for the session.** For example, an ID typed by hand or a journal deleted. This falls back to the stored default and must not error. Owner: Task 6, test `journaled_auth_is_none_for_an_unknown_session`.
4. **A locked macOS keychain, or `secret-tool` present without a Secret Service.** The first is an error naming what to do, never a file fallback. The second counts as "no keychain service". Owner: Task 3, test `store_errors_are_classified`.
5. **Old run state and old journals with no `auth` field.** Recovered fleet runs and `/sessions` must still load them; a missing field reads as `subscription`. Owners: Task 6 (`a_header_without_auth_reads_as_none`) and Task 11 (`old_run_state_without_auth_loads`).

---

### Task 1: Child processes can have inherited variables removed, and `Debug` hides values

**Files:**
- Modify: `crates/octet-proc/src/lib.rs` (`ProcessConfig` ~line 30, spawn ~line 227)

**Interfaces:**
- Produces: `ProcessConfig.env_remove: Vec<OsString>`, applied with `Command::env_remove` before `envs`. A hand-written `impl Debug for ProcessConfig` prints env *names* only. `octet_engine::live::vendor_process` keeps its signature and sets `env_remove: Vec::new()`.

- [ ] **Step 1: Write failing tests** in `crates/octet-proc/src/lib.rs` tests:
  - `removed_variables_are_not_inherited`: with `std::env::var_os("HOME").is_some()` (skip otherwise), spawn `/usr/bin/env` with `env_remove = vec!["HOME".into()]` and collect stdout. Assert that no line starts with `HOME=`.
  - `debug_shows_env_names_not_values`: `format!("{config:?}")` with `env = vec![("X_TEST".into(), "s3cret-value".into())]` contains `X_TEST` and does not contain `s3cret-value`.
  - Use however the crate's existing spawn tests collect stdout. Read them first.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-proc removed_variables debug_shows`. Expected: compile error (no field).
- [ ] **Step 3: Implement the field, the removal and the `Debug` impl.** Add `env_remove: Vec::new()` at every existing `ProcessConfig { … }` literal (`grep -rn "ProcessConfig {" crates`).
- [ ] **Step 4: Run the tests to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Proc: a child can drop inherited variables; Debug hides values`.

### Task 2: Sign-in type, secret type and the settings file

**Files:**
- Create: `crates/octet-engine/src/auth/mod.rs`, `crates/octet-engine/src/auth/settings.rs`
- Modify: `crates/octet-engine/src/lib.rs` (add `pub mod auth;`), `crates/octet-engine/src/live/mod.rs` (`Config` ~line 385: add `pub auth: Auth`, default `Auth::Subscription` in `Config::new`)

**Interfaces:**
- Produces, in `octet_engine::auth`:
  - `enum Auth { Subscription, Key }`, deriving `Clone, Copy, Debug, Default (Subscription), PartialEq, Eq, Serialize, Deserialize` with `#[serde(rename_all = "lowercase")]`. Methods: `fn label(self) -> &'static str` (`"subscription"`/`"key"`) and `fn parse(&str) -> Option<Auth>`.
  - `struct Secret(String)`. Its `Debug` and `Display` print `redacted()`. `fn expose(&self) -> &str` and `fn redacted(&self) -> String` per Global Constraints. It derives `Clone, PartialEq, Eq` and does not implement `Serialize`.
  - `fn check_key(text: &str) -> Result<Secret, String>`. It trims one trailing `\n`/`\r\n` first. Error texts: `That doesn't look like an Anthropic key: it should start with sk-ant-api or sk-ant-usr` and `That key has characters or a length an Anthropic key doesn't`.
  - `fn check_workspace(text: &str) -> Result<String, String>`.
  - `enum StoreKind { Keychain, File }`, serde lowercase.
- Produces, in `octet_engine::auth::settings`:
  - `const FILE: &str = "settings.json"`.
  - `struct Settings { claude_auth: Auth, workspace: Option<String>, key_store: Option<StoreKind> }`. Every field is `#[serde(default)]`, and unknown fields are kept in a `#[serde(flatten)] other: serde_json::Map<String, Value>` so later settings survive.
  - `fn load(data_dir: &Path) -> Result<Settings, String>`. A missing file gives the default. A malformed file is an error naming the path.
  - `fn save(data_dir: &Path, &Settings) -> Result<(), String>`. Atomic: write a temp file at mode 0600 in the same directory, then rename.

- [ ] **Step 1: Write failing unit tests** in `auth/mod.rs` and `auth/settings.rs`:
  - `auth_labels_round_trip`: both values `parse(label())`, and `parse("Key")` is `None`.
  - `secret_never_prints_itself`: `format!("{s:?}")` and `format!("{s}")` both equal `"sk-ant-usr…wxyz"` for the dummy key.
  - `check_key_accepts_both_kinds_and_rejects_others`:
    - accepts the `sk-ant-usr-…` and `sk-ant-api03-…` dummies, and a dummy plus `"\n"`;
    - rejects `sk-proj-…`, a 39-byte key, a key with a space and a key with `$`.
  - `check_workspace_rejects_bad_ids`: accepts `wrkspc_01GpUkrzzqwEzhDNC4kqVigJ`; rejects `wrkspc_`, `ws_1` and `wrkspc_a b`.
  - `settings_round_trip_and_keep_unknown_fields`: save, then load gives equal settings. A file with `{"other":1}` keeps `other` after a load and save.
  - `missing_settings_are_default`.
  - `settings_file_is_owner_only`: the mode is `0o600`.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-engine auth::`.
- [ ] **Step 3: Implement.** Fix the `Config { … }` literals that don't use `..Config::new` (`grep -rn "Config {" crates --include=*.rs`).
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Engine: sign-in, secret and settings types for Claude keys`.

### Task 3: The key store (keychain, `secret-tool`, file fallback) and the guard's allow-list

**Files:**
- Create: `crates/octet-engine/src/auth/store.rs`
- Modify: `crates/octet/tests/credentials.rs` (allow-list mechanism, used again by Task 4)

**Interfaces:**
- Consumes: `Secret`, `StoreKind`, `check_key` (Task 2).
- Produces, in `octet_engine::auth::store`:
  - `enum StoreError { Unavailable, Locked(String), Failed(String) }`, with `Display` as user-facing text. `Locked` reads `The keychain is locked: unlock it (log in at the Mac) and try again`.
  - `trait KeyStore: Send + Sync { fn kind(&self) -> StoreKind; fn read(&self) -> Result<Option<Secret>, StoreError>; fn write(&self, key: &Secret) -> Result<(), StoreError>; fn clear(&self) -> Result<(), StoreError>; }`
  - `fn open(kind: StoreKind, data_dir: &Path) -> Box<dyn KeyStore>`.
  - `fn pick(data_dir: &Path) -> Box<dyn KeyStore>`: the keychain if `keychain_available()`, else the file store.
  - `fn keychain_available() -> bool`:
    - macOS: always true.
    - Linux: `secret-tool` is on PATH and a `secret-tool search service dev.octet.claude-key` exits without the "not provided" or "autolaunch" D-Bus errors.
    - Elsewhere: false.
  - Pure command builders, so tests can check them without a keychain: `struct ToolCall { program: &'static str, args: Vec<String>, stdin: Option<String> }`, plus `fn mac_write(key: &Secret) -> ToolCall`, `fn mac_read() -> ToolCall`, `fn mac_clear() -> ToolCall`, `fn linux_write(key: &Secret) -> ToolCall`, `fn linux_read() -> ToolCall`, `fn linux_clear() -> ToolCall`.
  - `fn classify(program: &str, status: i32, stderr: &str) -> StoreError`.
- Command shapes. The key is only ever on stdin:
  - **macOS write:** `/usr/bin/security -i`, with stdin `add-generic-password -U -s dev.octet.claude-key -a octet -w <key>\n`. The key's charset needs no quoting.
  - **macOS read:** `/usr/bin/security find-generic-password -s dev.octet.claude-key -a octet -w`. Exit 44 means no key: `Ok(None)`.
  - **macOS clear:** `delete-generic-password -s … -a octet`. Exit 44 is OK.
  - **Linux write:** `secret-tool store --label=Octet Claude key service dev.octet.claude-key account octet`, with stdin `<key>` and no newline.
  - **Linux read:** `secret-tool lookup service … account octet`. Exit 1 with empty output means `Ok(None)`.
  - **Linux clear:** `secret-tool clear …`.
- How errors are classified:
  - stderr containing `User interaction is not allowed` or `interaction` (macOS, exit 36 or 51) gives `Locked`.
  - Linux stderr containing `was not provided by any .service files`, `Cannot autolaunch` or `No such secret collection` gives `Unavailable`.
  - Anything else gives `Failed` with the first stderr line, after replacing the key if it appears.
- **File store** (`<data dir>/claude.key`):
  - Write: temp file at mode 0600, then rename; the content is the key with no newline.
  - Read: if the file is group- or world-readable, return `Failed("<path> must be readable only by you (chmod 600)")`.
  - Clear: removes it; a missing file is OK.
- **Guard mechanism** in `credentials.rs`:
  - `const ALLOWED: &[(&str, &[&str])]` maps a repo-relative path to the markers or secret names it may contain. Task 3 adds `("crates/octet-engine/src/auth/store.rs", &["find-generic-password"])`.
  - `violations_in(path, source)` drops only the allowed findings for that path.

- [ ] **Step 1: Write failing tests.**
  - In `store.rs`:
    - `key_is_never_an_argument`: for every builder, `args.join(" ")` doesn't contain the dummy key, and the write builders' stdin does.
    - `mac_read_and_clear_shapes`: exact argument vectors as above.
    - `store_errors_are_classified`: the stderr samples above give `Locked`, `Unavailable` or `Failed`, and a stderr containing the key comes back with the key replaced.
    - `file_store_round_trips_and_is_owner_only`: write, read, check mode 0600, clear, read gives `None`.
    - `file_store_refuses_a_readable_file`: chmod 0644, then read gives `Failed`.
  - In `credentials.rs`:
    - `allowed_findings_apply_only_to_their_file`: the sample `"find-generic-password"` passes under `crates/octet-engine/src/auth/store.rs` and fails under `crates/octet/src/main.rs`.
    - `every_allowed_path_exists`: every `ALLOWED` path is a file under the repo root.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-engine auth::store` and `scripts/rust-env.sh cargo test -p octet --test credentials`.
- [ ] **Step 3: Implement** the store (run tools with `std::process::Command`, stdin piped, stdout and stderr captured) and the guard mechanism. Update the guard file's top doc comment: "Octet never reads vendor credentials. It holds one key only when the owner gives it one (Claude BYOK), and the allow-list names the only files that may touch it."
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Engine: keep the Claude key in the keychain, secret-tool or an owner-only file`.

### Task 4: Key mode builds the Claude child's environment

**Files:**
- Create: `crates/octet-engine/src/live/claude_auth.rs` (the one allow-listed module)
- Modify:
  - `crates/octet-engine/src/live/mod.rs`: add `mod claude_auth;`; `Prepared` (~line 104) gains `pub env: Vec<(OsString, OsString)>`, `pub env_remove: Vec<OsString>` and `pub secret: Option<Secret>`.
  - `crates/octet-engine/src/live/claude.rs`: `PROVIDER.prepare` changes from `super::no_prepare` to `claude_auth::prepare`.
  - `crates/octet-engine/src/live/driver.rs` (~line 65-78): add `prepared.env` after `launch_env(&config)`, and set `process.env_remove = prepared.env_remove`.
  - `crates/octet/tests/credentials.rs`: `ALLOWED` gains `("crates/octet-engine/src/live/claude_auth.rs", &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_CUSTOM_HEADERS"])`.

**Interfaces:**
- Consumes: Tasks 1 to 3.
- Produces, in `claude_auth`:
  - `pub const TOKEN_VAR`, `API_KEY_VAR`, `OAUTH_VAR`, `HEADERS_VAR: &str`. These are `pub` re-exported as `octet_engine::live::claude_vars::{…}`, so tests elsewhere never spell the names.
  - `pub fn key_env(key: &Secret, workspace: Option<&str>) -> (Vec<(OsString, OsString)>, Vec<OsString>)`.
  - `pub(super) fn prepare(config: &Config) -> Result<Prepared, String>`. Subscription mode returns `Prepared::default()`. In key mode:
    - `config.data_dir` is `None`: error `Key mode needs Octet's data directory`.
    - Load the settings.
    - `key_store` is `None`, or the store reads `None`: the spec's "No key stored" text.
    - Otherwise fill `env`, `env_remove` and `secret`. Store errors surface by their `Display`.
  - `pub(crate) fn prepare_with(config: &Config, store: &dyn KeyStore, settings: &Settings) -> Result<Prepared, String>`. This is the testable core.

- [ ] **Step 1: Write failing tests** in `claude_auth.rs`, using an in-test `struct MemStore(Option<Secret>)`:
  - `both_key_kinds_use_the_token_variable`: for the usr and api dummies, `set` contains only `(TOKEN_VAR, key)` and never `API_KEY_VAR`.
  - `key_mode_removes_inherited_credentials`: `remove` equals all four names.
  - `a_workspace_adds_the_header`: `(HEADERS_VAR, "anthropic-workspace-id: wrkspc_abc")`. With no workspace there is no header.
  - `subscription_mode_prepares_nothing`: equals `Prepared::default()`.
  - `no_key_stored_says_what_to_run`: the exact Global Constraints text.
  - `missing_data_dir_is_an_error`.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-engine claude_auth`.
- [ ] **Step 3: Implement.** `Prepared` derives `Debug, PartialEq, Default`. Its `secret` prints redacted because of Task 2.
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`. The guard must pass with the new allow-list entry.
- [ ] **Step 5: Commit.** Message: `Engine: key mode hands the key to claude, and only to claude`.

### Task 5: Mask the key in everything the session emits, and add the hint line

**Files:**
- Create: `crates/octet-engine/src/live/redact.rs`
- Modify:
  - `crates/octet-engine/src/live/driver.rs`: `Core` holds `redactor: Option<Redactor>`, built from `prepared.secret`. All emission goes through it. The final `Result<(), String>` from `run` passes through `Redactor::line`, which covers the stderr tail.
  - `crates/octet-engine/src/live/claude.rs`: the hint, below.
  - `crates/octet-testkit/src/bin/protocol-child/claude.rs`: a new scenario.
  - The engine integration tests that drive the fake Claude child. Find them with `grep -rln "protocol-child" crates/*/tests`.

**Interfaces:**
- Consumes: `Prepared.secret` (Task 4) and `Secret::redacted`.
- Produces: `pub(crate) struct Redactor`, with:
  - `fn new(secret: &Secret) -> Self`;
  - `fn text(&mut self, chunk: String) -> String`, which streams;
  - `fn flush(&mut self) -> String`;
  - `fn line(&self, text: &str) -> String`, which replaces every whole occurrence;
  - `fn event(&mut self, event: Event) -> Vec<Event>`.
- **Algorithm for `text`.** Keep a pending buffer. Append the chunk, replace every whole occurrence of the key, then hold back the longest suffix of the buffer that is a proper prefix of the key. Return the rest. Before any event other than text, and when the turn ends, `event()` emits the flushed hold-back first, as its own `Event::Text`.
- `event()` applies `line` to every `String` field of every `Event` variant: text, tool name and detail, notices, errors, approval summaries and hook output. List the variants from `Event`'s definition.
- **Hint.** In key mode, the first time a turn fails or an `Event::Error` is emitted, emit once per session: `Event::Notice(format!("Signed in to Claude with your key ({}). To use the subscription: /auth subscription, or --auth subscription", key.redacted()))`.
- **Fake child scenario `env-echo`.** It prints every inherited variable whose name starts with `ANTHROPIC_` or `CLAUDE_CODE_`:
  - as `NAME=value` lines in one tool result;
  - as one assistant text, split into three stream deltas at fixed byte offsets 7 and 20 of the value.

- [ ] **Step 1: Write failing tests.**
  - In `redact.rs`:
    - `whole_occurrences_are_masked`.
    - `a_key_split_across_deltas_is_masked`: feed the key in three chunks inside surrounding text. The concatenated output contains `redacted()` and no 8-character window of the key's tail (after its first 10 characters).
    - `text_that_only_looks_like_the_start_is_released`: `"sk-ant-"` followed by a non-key flush is emitted unchanged.
    - `every_string_field_is_masked`: one event of each string-bearing variant.
  - Engine integration, with the fake child in `env-echo`, key mode, and a `MemStore`/file store holding the dummy:
    - `the_child_sees_the_token_and_no_api_key_variable`: the child's tool output shows a `TOKEN_VAR=` line with the value masked, and no `API_KEY_VAR=` line. Compare using the `claude_vars` constants. Removal of inherited variables is already proven by Task 1 and Task 4's `env_remove` test; this test doesn't set the parent's environment.
    - `no_event_or_journal_record_contains_the_key`: open through `octet_core::Session::open` in a temp dir, then read every journal line. None contains the key's last 16 characters.
    - `subscription_mode_child_sees_no_token`.
    - `a_failed_turn_in_key_mode_adds_one_hint`.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-engine redact` and the integration test file.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Engine: a key-mode session masks the key in all it says`.

### Task 6: Journal the sign-in, and find a resumed session's sign-in

**Files:**
- Modify:
  - `crates/octet-core/src/lib.rs` (`Session::open` header ~line 45): add `"auth": config.auth.label()` when `config.engine == Engine::CLAUDE`.
  - `crates/octet-store/src/lib.rs` (`JournalSummary` ~line 143, `read_summary` ~line 168): add `pub auth: Option<String>` from `data["auth"]`.
  - `crates/octet-core/src/sessions.rs`.

**Interfaces:**
- Consumes: `Auth` (Task 2).
- Produces:
  - `JournalSummary.auth: Option<String>`.
  - `pub async fn journaled_auth(directory: &Path, session: &str) -> Option<Auth>` in `octet_core::sessions`. It scans the newest journals (the same `SCAN_LIMIT` window as `newest_journals`) for the newest Claude journal whose summary `session` equals `session`, and parses its `auth`. A missing field gives `Some(Auth::Subscription)`. No such journal gives `None`.
  - Re-export `Auth` from `octet_core`.

- [ ] **Step 1: Write failing tests.**
  - `octet-store`: `a_header_with_auth_is_summarised` and `a_header_without_auth_reads_as_none`.
  - `octet-core` sessions:
    - `journaled_auth_finds_the_newest_journal_of_a_session`: two journals for one session, the older `subscription` and the newer `key`. Result: `Key`.
    - `journaled_auth_is_none_for_an_unknown_session`.
    - `an_old_claude_journal_reads_as_subscription`.
  - `octet-core` unit tests on an extracted `fn header(config: &Config) -> Value`:
    - `a_claude_header_records_its_sign_in`: `auth` is `"key"` for a Claude config in key mode.
    - `other_headers_have_no_auth`: a Codex config has no `auth` field.
- [ ] **Step 2: Run them to see them fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Core: journals record Claude's sign-in, and resumes can find it`.

### Task 7: `--auth`, and resolving the sign-in for every session the binary starts

**Files:**
- Modify:
  - `crates/octet/src/args.rs`: `Args.auth: Option<Auth>`; parse `--auth` near `--engine` (~line 293); `Args::config` sets `config.auth`.
  - `crates/octet/src/main.rs`: resolution happens after `data_dir`, ~line 246; `help()`.

**Interfaces:**
- Consumes: `Auth`, `settings::load` and `journaled_auth`.
- Produces: `async fn resolve_auth(explicit: Option<Auth>, engine: Engine, resume: Option<&str>, directory: &Path) -> Result<Auth, CliError>` in `main.rs`, with this order:
  1. a non-Claude engine gives `Subscription`;
  2. `explicit`;
  3. if resuming, `journaled_auth`;
  4. `settings::load(directory)?.claude_auth`.

  A malformed settings file is a `CliError::Run` naming it.
- Parse errors:
  - `--auth` with a non-Claude engine is a usage error with the exact Global Constraints text.
  - A bad value gives `--auth must be key or subscription`.
- Help: add `[--auth key|subscription]` to the `--engine` usage line, and `octet auth status|use|set-key|clear-key|set-workspace (Claude sign-in; octet auth --help)` to the command lines.
- The hub and phone need no change. `octet-hub/src/launch.rs` passes `--resume` and the binary resolves it. Add a comment there saying so.

- [ ] **Step 1: Write failing tests.**
  - In `args.rs` tests:
    - `auth_parses_for_claude`;
    - `auth_with_codex_is_a_usage_error`, with exact text and exit code 2;
    - `a_bad_auth_value_is_a_usage_error`.
  - In `main.rs` tests:
    - `explicit_auth_wins`;
    - `a_resume_keeps_the_journaled_auth`: temp data dir with a journal for `s1` in key mode and settings default subscription. Resolving with `resume = Some("s1")` gives `Key`.
    - `a_new_session_takes_the_stored_default`;
    - `other_engines_are_always_subscription`.
- [ ] **Step 2: Run them to see them fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `CLI: --auth, and every Claude session takes the right sign-in`.

### Task 8: `octet auth` subcommand

**Files:**
- Create: `crates/octet/src/auth.rs`
- Modify: `crates/octet/src/main.rs` (dispatch next to `hub`/`pair`, and `auth_help()`)
- Test: `crates/octet/tests/auth_cli.rs` (runs the built binary, like the other `crates/octet/tests`)

**Interfaces:**
- Consumes: Tasks 2 and 3.
- Produces these actions, all taking `[--journal-dir PATH]`:
  - `octet auth` or `octet auth status` prints three lines:
    ```
    Claude sign-in: subscription|key (default for new sessions)
    Key: none | sk-ant-usr…abcd (in the macOS keychain|in the Secret Service keyring|in <path>, owner-only)
    Workspace: none | wrkspc_…
    ```
  - `octet auth use key|subscription` saves the default and prints `New Claude sessions will use your key` or `…the subscription`. `use key` with no key stored still saves, and adds the line `No key stored yet: run octet auth set-key`.
  - `octet auth set-key`:
    - If stdin is a terminal, it prompts `Anthropic API key (input hidden): ` with echo off. Use crossterm raw mode: read until Enter, Backspace deletes, Ctrl+C aborts with exit 130.
    - If stdin isn't a terminal, it reads one line from stdin.
    - It runs `check_key`, then opens the store recorded in `key_store`. If none is recorded, it uses `store::pick` and records it. Then it writes the key.
    - It prints `Saved sk-ant-usr…abcd in the macOS keychain` (or the store's name). For the file store it adds `No keychain service was found, so the key is in <path> (owner-only)`.
    - Any argument after `set-key` is a usage error: `octet auth set-key takes no arguments: it asks for the key, or reads it from stdin`.
  - `octet auth clear-key` clears the recorded store and unsets `key_store`. It prints `Removed the key` or `No key was stored`.
  - `octet auth set-workspace ID` (checked) and `set-workspace --clear`.
- The `--journal-dir`/data dir resolution reuses `data_dir`.

- [ ] **Step 1: Write failing tests.** These run the binary with `--journal-dir <temp>` and a settings file preset to `"key_store":"file"`. Because the recorded store wins, the keychain is never touched.
  - `set_key_reads_stdin_and_never_echoes_it`: stdout and stderr don't contain the key, `claude.key` holds it, and its mode is 0600.
  - `set_key_rejects_an_argument`: exit 2, and the argument isn't echoed.
  - `set_key_rejects_a_bad_shape`.
  - `status_shows_redacted_key_and_workspace`.
  - `use_key_without_a_key_warns`.
  - `clear_key_removes_the_file`.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet --test auth_cli`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `CLI: octet auth stores the Claude key and the default sign-in`.

### Task 9: TUI `/auth`, the status marker, and resume carries the sign-in

**Files:**
- Modify:
  - `crates/octet-tui/src/registry.rs` (`COMMANDS` ~line 83: add `Cmd::Auth`, `"/auth"`, `"/auth [key|subscription]: Claude's sign-in for this session"`, `"Sign in to Claude"`)
  - `crates/octet-tui/src/commands.rs`: `auth_command`; `resume_command` (~line 573) adds `auth`.
  - `crates/octet-tui/src/lib.rs`: `Exit::Auth(Auth)`; `Exit::Resume` gains `auth: Option<Auth>`.
  - `crates/octet-tui/src/reconnect.rs`: plan `Exit::Auth` like `Exit::Effort` (~line 124), keeping the vendor session. `Exit::Resume` sets `config.auth = auth.unwrap_or(Subscription)` for Claude.
  - `crates/octet-tui/src/view.rs` (status line ~line 323)
  - `crates/octet-tui/src/models.rs` (`Prober` carries `auth`, and `Prober::config` sets it)

**Interfaces:**
- Consumes: `Config.auth`, and `JournalSummary.auth` (Task 6).
- Behaviour:
  - `/auth` with no argument notes `Claude sign-in: key (sk-ant-usr…abcd)` or `Claude sign-in: subscription`. The redacted key comes from the store only when in key mode; on a store error, it shows the error.
  - `/auth key` or `/auth subscription` while not idle: `Wait for the turn to finish, or interrupt it, then /auth`. Use the same idle check `/effort` uses.
  - On a non-Claude engine: `Only Claude has a sign-in choice`.
  - The same value as now: `Already signed in with <label>`.
  - Otherwise `Exit::Auth(value)` reconnects with the note `Claude sign-in → <label>. Reconnecting to the same session…`.
  - Status line: when `config.engine == CLAUDE && config.auth == Key`, the model segment shows ` · key` after the model.

- [ ] **Step 1: Write failing tests** in `crates/octet-tui/src/tests/slash.rs` and `reconnect.rs` tests:
  - `auth_switch_reconnects_the_same_session`;
  - `auth_is_refused_mid_turn`;
  - `auth_on_codex_says_only_claude`;
  - `resume_takes_the_journaled_auth`;
  - `status_line_marks_key_mode`;
  - `a_probe_uses_the_sessions_sign_in`.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-tui auth`.
- [ ] **Step 3: Implement.** Also add `/auth` to the help overlay text wherever `/effort` is listed.
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `TUI: /auth switches Claude's sign-in; resume keeps it`.

### Task 10: Separate models cache per sign-in

**Files:**
- Modify: `crates/octet-core/src/catalog.rs` (`Catalogs` keyed by engine ~line 35-60); its callers in `crates/octet-tui/src/models.rs`.

**Interfaces:**
- Produces: `Catalogs` is keyed by `(Engine, Auth)`. The JSON names are `"claude"` for subscription (so existing caches still load) and `"claude:key"` for key mode. Other engines are always `Subscription`. Accessors take an `Auth` argument. `Catalogs::load` must parse `name.split_once(':')`.

- [ ] **Step 1: Write failing tests** in `catalog.rs`:
  - `key_and_subscription_lists_are_kept_apart`;
  - `an_old_cache_loads_as_subscription`;
  - `an_unknown_suffix_is_skipped`.
- [ ] **Step 2: Run them to see them fail.**
- [ ] **Step 3: Implement.** Thread `auth` through `models.rs` from `Prober.auth` (Task 9).
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Core: the models cache keeps each Claude sign-in's list`.

### Task 11: Fleet profiles take `auth:`, fixed at run start

**Files:**
- Modify:
  - `crates/octet-fleet/src/definition.rs` (`Profile` ~line 75): add `#[serde(default)] pub auth: Option<String>`.
  - `crates/octet-fleet/src/validate.rs` (`resolve_profile` ~line 637, `ResolvedProfile` ~line 194, `Host` trait, `ValidationError`)
  - `crates/octet-fleet/src/step.rs` (~line 260)
  - The `Host` impl in `crates/octet/src/fleet.rs`
  - `docs/fleet/` reference, wherever profile keys are listed.

**Interfaces:**
- Consumes: `Auth`, `settings::load`.
- Produces:
  - `ResolvedProfile.auth: Option<String>`, `#[serde(default)]`. It is `Some(label)` for Claude profiles and `None` otherwise.
  - `ValidationError::BadAuth { profile: String, reason: String }`. Reasons: `auth applies only to engine claude`, and `auth must be key or subscription`.
  - `Host::default_claude_auth(&self) -> String`, which reads `settings.json` in the run's data dir. The validation tests' fake hosts return `"subscription"`.
  - In `step.rs`: `config.auth = profile.auth.as_deref().and_then(Auth::parse).unwrap_or_default()`.

- [ ] **Step 1: Write failing tests** in `validate.rs` and the fleet recovery tests:
  - `auth_on_a_codex_profile_is_rejected`;
  - `a_bad_auth_value_is_rejected`;
  - `a_claude_profile_without_auth_takes_the_default_at_validation`, with a fake host returning `"key"`;
  - `old_run_state_without_auth_loads`: deserialize a `ResolvedProfile` JSON without `auth`;
  - `a_recovered_run_keeps_its_recorded_auth`: the recorded `key` is kept when the host default later says `subscription`. Follow the existing recover tests' pattern.
- [ ] **Step 2: Run them to see them fail.** `scripts/rust-env.sh cargo test -p octet-fleet auth`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them to see them pass**, then `make rust-check`.
- [ ] **Step 5: Commit.** Message: `Fleet: profiles choose Claude's sign-in, fixed when a run starts`.

### Task 12: Docs, the no-fallback live test, and the pre-merge checks

**Files:**
- Create: `crates/octet/tests/claude_key_live.rs` (`#[ignore]`)
- Modify:
  - `README.md` (lines ~14-24, the credentials sentence)
  - `docs/tui.md`: line ~22 ("Octet does not read credentials"); a new section "Sign in to Claude with your own key"; `/auth` in the commands list.
  - `CONTRIBUTING.md` ("Never read vendor credentials" ground rule)
  - `CHANGELOG.md`

**Interfaces:**
- Consumes: everything above.
- The README sentence becomes, verbatim from the spec: "It never reads the vendors' own logins. If you choose to sign Claude in with your own API key, Octet keeps that key in your OS keychain and hands it only to the `claude` process."
- In `CONTRIBUTING.md`, append to the rule: "The one exception is a key the owner gives Octet for Claude (`octet auth set-key`). It lives in the OS keychain, only the files the guard's allow-list names may touch it, and it is masked in everything a session journals or sends."
- The `docs/tui.md` section covers:
  - `octet auth set-key`, `use`, `set-workspace` and `status`;
  - `--auth` and `/auth`;
  - that key-mode usage is billed to the key's account and needs API credits there; the "credit balance is too low" error means exactly that;
  - that resumed sessions keep their sign-in, and fleet `auth:`;
  - that both key kinds are passed as a bearer token.

- [ ] **Step 1: Write the ignored live test** `a_dummy_key_never_falls_back_to_the_subscription`:
  - Use a temp `--journal-dir` whose `settings.json` is `{"claude_auth":"key","key_store":"file"}`, with `claude.key` (0600) holding the dummy `sk-ant-usr-…` key.
  - Run the built `octet --engine claude --auth key -p "Reply with PONG"`, timeout 120 s.
  - Assert that the exit code is not 0, and that stdout does not contain `PONG`.
  - Doc comment: run before merging and after every Claude Code upgrade, with `scripts/rust-env.sh cargo test -p octet --test claude_key_live -- --ignored`. It needs `claude` installed and logged in.
- [ ] **Step 2: Run it.** Expected: PASS, meaning Claude Code fails with "Not logged in" or a 401. If it ever fails, stop and report: the token variable no longer wins over the subscription.
- [ ] **Step 3: Write the docs changes**, then `make rust-check`.
- [ ] **Step 4: Commit.** Message: `Docs: Claude BYOK; a live test that a dummy key never uses the subscription`.
- [ ] **Step 5: Pre-merge checks.** Report the results; nothing is merged or pushed here.
  - `make rust-check` passes.
  - The Linux CI parity run from the `linux-ci-parity` memory (rustup target or Docker `rust:1.98.1`) passes.
  - The live test passes.
  - The owner runs `octet auth set-key` by hand with their `sk-ant-usr` key, then `octet --engine claude --auth key -p hi`. Expected: the API's "credit balance is too low" plus the hint line, until credits are added.
  - `octet --engine claude -p hi` (subscription) still replies.
  - A one-prompt run on each of codex, opencode and antigravity still replies.
