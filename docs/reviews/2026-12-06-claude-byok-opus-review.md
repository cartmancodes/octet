# Claude BYOK review (Opus 5.5 through opencode) — 2026-12-06

Reviewer: `anthropic/claude-opus-5-5`, run as
`octet --engine opencode --mode ask -p …` on an Anthropic `sk-ant-usr` key,
read-only tools only (print mode denies approvals). Scope: master
027e9ce..ce97590 (66 files, +7494/−232), against
`docs/superpowers/specs/2026-12-06-claude-byok-design.md`.

Controller check of the Important findings against the code:
1 (panic hook) confirmed; 2 (diverging key prefix) confirmed; 3 (keychain
timeout) confirmed, already deferred as M3; 4 (400-journal resume window)
confirmed, the behaviour is ruling R14 and the missing notice is new. The
Minor and Unverified findings are recorded as the reviewer wrote them. None
are fixed in this commit.

---

## Review: Claude BYOK (027e9ce..ce97590)

I read the whole diff (all 12,888 lines, in chunks) and the spec, and opened source files where the diff wasn't enough (`octet-core/src/lib.rs` pump, `octet-tui/src/lib.rs` panic hook, `octet-fleet` ownership, recover and runner). I didn't modify anything. Line numbers point at the current tree.

## Findings

### 1. Important: a driver panic prints the raw key to stderr
- **Where:** `crates/octet-tui/src/lib.rs:244-253` (`restore_terminal_on_panic` calls `old(info)`), together with `crates/octet-engine/src/live/mod.rs` (`driver_failed`).
- **What's wrong:** `driver_failed` masks the panic text that goes into the final `Event::Error`. But the panic hook runs first, and it is Rust's default hook wrapped by the TUI's. It prints the panic message to stderr unmasked. The spec lists panics as something Octet masks.
- **Failing scenario:**
  - The env-echo tool output holds the key, and a bug slices that text off a char boundary.
  - Rust's `str` slice panic message contains up to 256 characters of the string ("…of `<text>`").
  - The hook writes that to stderr. For a hub-started session, stderr is the tmux pane and its scrollback.
- **Why the test misses it:** `a_driver_panic_is_masked` deliberately uses `resume_unwind`, which skips the hook. So it can't catch this.
- **Fix:** install a process-wide panic hook that masks the payload with the session key(s) before it prints. For example, keep a global `OnceLock`/`RwLock<Vec<Secret>>` that `prepare` fills, and have the hook run each `Redactor::line` over the payload. Alternatively, have the hook print a fixed message and leave the detail to the masked `Event::Error`. Add a test that panics through the real hook.

### 2. Important: a long start of the key is released unmasked when the stream diverges
- **Where:** `crates/octet-engine/src/live/redact.rs:47-60` (`Redactor::text`) and `:78-102` (`line`).
- **What's wrong:**
  - Streaming: `text()` holds back an end that could start the key. When the next chunk doesn't continue the key, everything held is released verbatim.
  - That contradicts `flush()`, which turns a held start of 12+ characters into the redacted form.
  - Non-streamed fields: `line()` masks a key start only at the text's end or just before `…` / the preview-cut marker.
- **Failing scenarios:**
  - Streaming: the deltas are `"x "` followed by the key's first 30 characters, then `"... [truncated]"`. All 30 key characters go to the journal, hub and phone.
  - Non-streamed: Claude Code's own tool-output truncation is likely to produce a key prefix followed by a different marker (`...`, `[N chars truncated]`). That leaks too. I haven't checked Claude Code's exact markers, so this part is Unverified.
- **Test gap:** `text_that_only_looks_like_the_start_is_released` only covers a 7-character prefix (`sk-ant-thing`).
- **Fix:** whenever held text of 12+ characters is released because the next chunk diverges, and whenever `line()` finds a key prefix of 12+ characters anywhere (not only at cuts), replace it with the redacted form. Add a property test: the key prefix of every length ≥ `CUT_SHOWN`, followed by arbitrary text, never shows a hidden character.

### 3. Important (Unverified): reading the keychain has no timeout and blocks a runtime worker
- **Where:**
  - `crates/octet-engine/src/auth/store.rs:297` (`run` waits on `wait_with_output` with no time limit).
  - It's called from `claude_auth::prepare` inside the async driver, before `Core::new` sets the connect deadline.
- **What's wrong:**
  - Linux: `secret-tool lookup` on a locked GNOME keyring can raise an unlock prompt and wait.
  - macOS: `security find-generic-password` with a locked login keychain in a GUI session can raise the SecurityAgent unlock dialog and wait.
  - In both cases, nothing ever times out.
- **Failing scenario:** a phone starts a key-mode session while nobody is at the machine. The session hangs forever on "connecting" instead of giving the "keychain is locked" error the spec requires. The same applies to `check_key_stored` in `--print`/`--rpc`.
- **Fix:** give `run()` a deadline (about 10 s) and kill the child on expiry, mapping that to `StoreError::Locked`. Read the key via `spawn_blocking` (as `/auth` already does) so a tokio worker isn't blocked.

### 4. Important: an older key-mode session can resume on the subscription without warning
- **Where:**
  - `crates/octet-core/src/sessions.rs:133` (`journaled_auth` scans only the 400 newest journals, `SCAN_LIMIT`).
  - `crates/octet/src/main.rs:305` (`resolve_auth` falls back to the stored default).
- **What's wrong:** the spec says a resumed session keeps its journaled sign-in. Past 400 journals, it takes the stored default instead.
- **Failing scenario:**
  - A user resumes a key-billed session after 400+ newer journals, or the phone resumes it through the hub.
  - The stored default is `subscription`.
  - The session continues on the subscription with no notice, and the reverse can also happen.
- **Fix:** don't cap this search, or index session → auth in a small file. Whenever the journal isn't found and the stored default is used, add a notice naming the sign-in chosen.

### 5. Minor: spec deviations around the store choice
- **Where:**
  - `crates/octet/src/auth.rs:221-245` (`set_key` reuses `settings.key_store` forever).
  - `docs/tui.md:749` (manual `"key_store": "file"`).
- **What's wrong:**
  - The spec says saving to a new store removes the key from the old one. That's never implemented. A Linux user who started on the file store and later gets a Secret Service keeps writing to the file until `clear-key`.
  - The docs tell users to force the file store when the Secret Service check fails. The spec says a keychain that refuses is "never a reason to fall back".
  - `set_key` writes the key before saving `settings.json`. If the settings save fails, the stored key is orphaned.
- **Fix:**
  - Either document the "picked once" behaviour in the spec, or re-pick on `set-key` and clear the old store.
  - Save the settings first, or roll back the key on failure.
  - Either get the doc'd override approved as a spec change or remove it.

### 6. Minor: unreadable settings silently mean the subscription in the TUI
- **Where:** `crates/octet-tui/src/reconnect.rs:228` (`stored_sign_in`), used by `/model claude` from another provider and by `sign_in_for_probes`.
- **What's wrong:** the CLI (`resolve_auth`) and fleet (`default_claude_auth`) deliberately treat unreadable settings as an error ("never a quiet subscription"). The TUI treats them as `Subscription`.
- **Scenario:** the user's default is `key` and `settings.json` is corrupt. `/model claude` from a Codex session opens Claude on the subscription.
- **Fix:** show a note naming the file, or refuse the switch.

### 7. Minor: `/new` keeps the session's sign-in instead of the stored default
- **Where:** `reconnect.rs` `Exit::New`; the test `every_same_session_reconnect_keeps_the_sign_in` asserts this.
- **What's wrong:** the spec says "The stored default applies only to new sessions." `/new` opens a new vendor session but keeps an `/auth` override. This may be intended, but it isn't specified.
- **Fix:** decide which is right and document it.

### 8. Minor: key mode removes only four routing variables (Unverified)
- **Where:** `crates/octet-engine/src/live/claude_auth.rs` `ROUTING_VARS`.
- **What's wrong:** other variables that change where requests go or how TLS is trusted pass through: `HTTPS_PROXY` together with `NODE_EXTRA_CA_CERTS` or `NODE_TLS_REJECT_UNAUTHORIZED=0`, and `ANTHROPIC_BEDROCK_BASE_URL`/`ANTHROPIC_VERTEX_BASE_URL`. These could deliver the bearer key to a non-Anthropic endpoint, which the "only to Anthropic's API" claim doesn't cover.
- **Fix:** also drop the TLS-weakening Node variables in key mode, or soften the documented claim.

### 9. Minor: the Linux "no service" check knows only two error strings (Unverified)
- **Where:** `crates/octet-engine/src/auth/store.rs` `classify`.
- **What's wrong:** only "was not provided by any .service files" and "Cannot autolaunch" count as "no keychain". Headless boxes often report other D-Bus errors, for example "Could not connect: No such file or directory" when `DBUS_SESSION_BUS_ADDRESS` points to a missing socket. Those become `Failed`, so `set-key` errors where the spec wants the file fallback.
- **Fix:** collect the real `secret-tool` messages on Ubuntu, Fedora and Debian over ssh, under systemd `--user`, and in containers, and widen the list.

### 10. Minor: the secret isn't wiped from memory
- **Where:** `Secret`, `read_hidden`'s line, and `ToolCall.stdin` (`format!` buffers holding the key).
- **What's wrong:** these are dropped without zeroing. That's low risk, but core dumps can contain the key.
- **Fix:** optionally use a zeroizing wrapper and avoid extra copies (`mac_write` builds a full command string).

### 11. Minor: test gaps
- **No end-to-end removal check:** `the_child_sees_the_token_and_no_api_key_variable` never sets `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_BASE_URL` in the parent, so the removal assertions can't fail. Only the `ProcessConfig` unit test and the `HOME` transport test cover removal. Spawn the fake child with those variables set in a parent wrapper script and assert they are gone.
- **Untested:** the panic-hook path (finding 1), a diverging stream prefix (finding 2), the keychain timeout (finding 3), and a resume outside the 400-journal window (finding 4).
- **Possible real-keychain access (Unverified):** any existing integration test that runs `octet --engine claude` without `--journal-dir` reads the developer's real `settings.json`. If the developer's default is `key` with the keychain store, that test reads the real keychain. Either make `--journal-dir` mandatory in those tests, or add the `auth_cli.rs` guard to them.

## Checked and found sound
- The key never appears in arguments: `security -i` stdin and `secret-tool` stdin, with Debug hiding stdin.
- `ProcessConfig`, `Prepared` and `ProcessInfo` Debug hide values.
- Files are written 0600 via a temporary file and rename, and the file store refuses a group- or world-readable file.
- Every engine event goes through `Core::emit`, so the journal pump, hub and `--print --output json` only see masked events.
- Stderr cut mid-key is masked, and the hint ordering is right.
- The workspace header is shape-checked, so a newline can't inject a header.
- `--auth` with another engine is exit 2.
- Fleet `auth` is validated, pinned in run state, and only Claude profiles change the trust hash.
- On macOS the fleet `ps -E` output never reaches pause details: `command_of` doesn't use `-E`.
- The credential guard's allow-list is exact and checked for staleness.
- The models cache is kept per sign-in and old caches still load.

## Overall
The design is careful and mostly matches the spec. Credential isolation, argv/env hygiene, the one-place redaction, and the resume, fork and fleet paths are well built and well tested. The gaps that matter are at the edges of the masking: the panic hook (1) and a partial key prefix (2). Two operational problems remain: a keychain read can hang with no time limit (3), and the 400-journal window can switch a resumed session's billing (4). I'd fix 1–4 before release. The rest are spec decisions or polish.
