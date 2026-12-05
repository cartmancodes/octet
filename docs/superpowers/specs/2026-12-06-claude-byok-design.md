# Claude: subscription or your own key (BYOK)

Status: draft for the owner's approval, 2026-12-06. Builder check done; open questions answered.

## Intent

The Claude provider in Octet gets two ways to sign in, chosen per session:

- **Subscription**: what Octet does today. Claude Code uses its own login (the claude.ai
  subscription); Octet never sees a credential.
- **Key (BYOK)**: the owner's own Anthropic API key, `sk-ant-api…` or a user key `sk-ant-usr…`,
  with an optional workspace ID. Usage is billed to that key's account and workspace instead
  of the subscription.

Either way it is the same engine, Claude Code, with the same tools, approvals, skills, resume
and journals. Only the credential changes. The owner wants this so a session can be billed to a
key they bring (their own workspace, a team's, a client's) without signing Claude Code out of the
subscription.

## What we verified (2026-12-03 to 12-06, Claude Code 2.1.289)

- Claude Code ignores a `sk-ant-usr…` key in `ANTHROPIC_API_KEY` (it reports "Not logged in"
  with no other login). In `ANTHROPIC_AUTH_TOKEN` it is accepted and sent as `Authorization:
  Bearer`, and the Messages API takes such a key either way.
- `ANTHROPIC_AUTH_TOKEN` wins over Claude Code's stored subscription login: with the login
  present, a run with the token set used the key (it got the key's billing error, not a reply).
  So key mode keeps the user's Claude Code folder, settings and plugins, and still never falls
  back to the subscription.
- A key that is not scoped to a workspace needs an `anthropic-workspace-id` header on every
  request. Claude Code sends extra headers from `ANTHROPIC_CUSTOM_HEADERS` ("Name: value" lines).
  A workspace-scoped key needs none (the owner's test key is one).
- Anthropic bills Claude Code traffic on a key (every request carries the
  `claude-code-20250219` beta) against the account's prepaid API credits. An account without
  credits gets HTTP 400 "Your credit balance is too low…" even though plain Messages API calls on
  the same key succeed. This is the account's billing, not an Octet error, and Octet must never
  strip or alter Claude Code's headers to get round it.
- Octet launches `claude` with `--setting-sources=`, so environment variables, not Claude's
  settings files, are the way to pass the credential.

## Goals

1. Per-session choice of `subscription` or `key` for the Claude provider, in every place a Claude
   session starts: the command line (interactive and `--print`/`--rpc`), the terminal UI, fleet
   workflow profiles, sessions the phone starts through the hub, and the catalog probe.
2. The key is kept in the OS keychain, saved once with a hidden prompt, and read only when a
   key-mode Claude session starts.
3. Octet passes the key to Claude Code the way Claude Code accepts it, plus the workspace header
   when a workspace ID is set.
4. Key mode never silently uses the subscription, and subscription mode never uses the key.
5. The key never appears in Octet's output, journals, logs, events sent to the phone, error
   text, process arguments or files Octet writes (apart from the fallback store below).

## Non-goals

- BYOK for Codex, opencode or Antigravity. They keep "each CLI uses its own login".
- Several stored keys or named key profiles. There is one key and one optional workspace ID.
- Choosing the sign-in from the phone app's UI. Phone-started sessions use the stored default.
- Running Claude models on the key through anything other than Claude Code (for example
  opencode). That was option B, which the owner turned down.
- Checking credit balance or usage, or working around the API's billing rules.

## Anti-goals (a failure even if it works)

- The key on the command line, in shell history, in `ps` output, in a journal or in a log line.
- A key-mode session that quietly runs on the subscription, or a subscription session that
  picks up a key from somewhere and bills it.
- Weakening the credential guard for the rest of the codebase: only the one module that hands
  the key over may name these variables.

## Approaches considered

- **A. Claude Code with the key swapped in** (chosen by the owner). Same engine and features;
  needs API credits on the key's account.
- **B. opencode running `anthropic/claude-…` on the key.** Works on the owner's key today with no
  credits, but it is a different agent (tools, approvals) and shows as opencode. Turned down: BYOK
  should be the same Claude experience on a different bill.
- **C. Both, falling back from A to B.** Turned down along with B. It would also hide a billing
  problem behind a provider switch.

Storage (the owner took the proposals):

- **OS keychain** (chosen). One `octet auth set-key` with a hidden prompt; works for the
  background hub service, which never sees the user's shell environment.
- **An environment variable the user sets.** Rejected: it has to be set in every shell and for
  the hub service, and it is easy to leak through shell history.

## Design

### Choosing the sign-in

- A setting `claude_auth` with the values `subscription` (the default) and `key`.
- **Command line:** `octet --engine claude --auth key|subscription`. Without `--auth`, the stored
  default applies. `--auth` with another engine is a usage error (exit 2) naming the engines
  that take it.
- **Stored default:** `octet auth use key|subscription` sets it; `octet auth status` shows it.
- **Terminal UI:** `/auth` shows the current sign-in. `/auth key` and `/auth subscription`
  switch it for this session. A switch needs an idle session and reconnects the same vendor
  session ID with the new credential, like a model change within one provider. The status line
  shows `key` beside the model while in key mode; subscription mode shows nothing new.
- **Fleet YAML:** a profile may set `auth: key` or `auth: subscription` (Claude profiles only;
  validation rejects it on others). Without it, the stored default applies.
- **Hub and phone:** sessions the hub starts use the stored default. The phone shows nothing
  new.
- **Catalog probe:** runs with the sign-in the session would use, so the model list matches the
  account.

### Storing the key

- `octet auth set-key` reads the key from a hidden terminal prompt, or from stdin when stdin is
  not a terminal (for scripts). It never takes the key as an argument.
- Before saving, it checks the key's shape (`sk-ant-api` or `sk-ant-usr` prefix, a sane length,
  no whitespace) and rejects anything else. It never prints the key; confirmations show the
  prefix and the last 4 characters at most.
- `octet auth set-workspace <wrkspc_…>` and `octet auth set-workspace --clear` store the
  workspace ID. It is not a secret, so it lives in a new settings file, `<data dir>/settings.json`
  (Octet has none yet; only the `models.json` cache is there). That file also holds the default
  sign-in and which store holds the key.
- `octet auth clear-key` removes the key.
- `octet auth status` shows the default sign-in, whether a key is stored (prefix and last 4),
  the workspace ID and which store holds the key.
- **Store:** the OS keychain. On macOS that is the login keychain, a generic password with
  service `dev.octet.claude-key`. On Linux it is the Secret Service (GNOME Keyring or KWallet over
  D-Bus).
- **No keychain crate (decided by the designer).** The guard test
  `no_keychain_crate_is_a_dependency` stays as it is. The store runs the OS tools instead:
  `/usr/bin/security` on macOS and `secret-tool` on Linux. The secret goes to them on stdin,
  never as an argument, so it can't show in `ps`. This is how Claude Code keeps its own login
  (the `Claude Code-credentials` item). It adds no dependency, licence or cross-build risk.
- **No prompt (decided by the owner).** On macOS the item is saved through `security`, so later
  reads through `security` never raise an "Allow" dialog. That lets key mode work for sessions
  started from the phone, the hub or a fleet run, with nobody at the Mac. The owner accepted the
  trade-off: any program running as the user can read the key, just as it can read Claude
  Code's own login. A locked keychain is an error naming what to do.
- **Fallback (decided by the designer):** the plain file is used only when no keychain service
  exists at all, for example a headless Linux box with no `secret-tool` or no Secret Service on
  D-Bus. The key then goes in `<data dir>/claude.key`, created owner-only (0600) like `hub.key`.
  - A keychain that exists but is locked or refuses is an error that says what to do, never a
    reason to fall back.
  - `set-key` picks the store once and records it in `settings.json`. Reads use only the
    recorded store, never probe, and never look in the other one. Saving to a new store removes
    the key from the old one.
  - `set-key` says when it saves to the file, and `status` names the store in use.

### Passing the key to Claude Code

At session start, in key mode only, the Claude launcher:

1. Reads the key from the store. If there is none, the session does not start; the error says
   `No key stored: run octet auth set-key, or use --auth subscription`.
2. Clears from the child's environment every credential variable it may have inherited:
   `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN` and
   `ANTHROPIC_CUSTOM_HEADERS`.
3. Sets the key, whatever its prefix, in `ANTHROPIC_AUTH_TOKEN`. `ANTHROPIC_API_KEY` is never
   set.
4. With a workspace ID, sets `ANTHROPIC_CUSTOM_HEADERS` to `anthropic-workspace-id: <id>`.

**Amended 2026-12-06 while planning, from a probe of Claude Code 2.1.289 with dummy keys:**
- **The API-key variable silently uses the subscription.** With `ANTHROPIC_API_KEY` set to a
  dummy `sk-ant-api…` key in `--print` mode, Claude Code ignored it and answered on the
  subscription. That is exactly the main anti-goal, so the variable is never used.
- **The token variable doesn't fall back.** With `ANTHROPIC_AUTH_TOKEN` set to a dummy key,
  Claude Code failed with "Not logged in". So the token variable is used for both key kinds,
  as the design already said to do if this happened.
- **Unverified:** whether the API takes an `sk-ant-api` key as a bearer token. If it doesn't,
  that key fails with the API's own error. It is never billed to the subscription.
- **The start-up check is dropped.** The init frame's `apiKeySource` reads `none` in every case
  (no key, token, API key), so it can't confirm anything. A no-fallback check replaces it: a
  test that runs key mode with a dummy key against the real `claude` and passes only if the
  session fails without a reply. It is skipped by default. Run it before merging and after
  every Claude Code upgrade.

`octet-proc` can only add variables to a child today, so it gains a way to remove them. The
models cache (`models.json`) is keyed by engine and sign-in, so the two accounts' lists don't mix.

Subscription mode sets none of these and passes the parent environment through as today (no
behaviour change). A key-mode child's environment is never logged. The journal records
`auth: key` or `auth: subscription` for the session, never the key.

**Masking the key in output (decided by the owner):** commands Claude Code runs (Bash, hooks,
stdio MCP servers) inherit its environment, so a command that prints the environment would
print the key.
- In key mode, Octet replaces every occurrence of the exact key with its redacted form
  (`sk-ant-usr…abcd`) in everything it writes to the journal and everything it sends to the hub
  or the phone. That covers tool output, messages and errors.
- The replacement happens in one place, on the session's way out, so the key doesn't spread
  through the code. The model can still see the key in a tool result; that only reaches
  Anthropic, which issued it.
- Claude Code's `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` is not used. In 2.1.289 it forces the
  permission mode back to default, so key mode would lose the modes that skip approvals.
- Test: a fake child that echoes the key in tool output. Neither the journal nor the hub events
  contain it.

**Which sign-in applies (decided by the designer):**
- The stored default applies only to new sessions.
- A resumed session, from the terminal, `/resume` or the phone, keeps the sign-in in its
  journal, as `/resume` already keeps the journaled model. An explicit `--auth` overrides it.
- A fleet run resolves the default once at run start and records it in the run's state.
  Recovered runs use the recorded value, so a run's billing never switches halfway.

### Errors the user sees

- No key stored, or the key's shape is wrong: the session does not start, and the message says
  what to run.
- The API's own errors ("credit balance is too low", 401 invalid key, the workspace-header 400)
  show as Claude Code reports them. In key mode, Octet adds one hint line naming the sign-in
  ("Signed in with your key (sk-ant-usr…abcd); use /auth subscription to switch"), so a billing
  error is never mistaken for a subscription problem.

### The credential guard and the README

- `crates/octet/tests/credentials.rs` keeps every marker and suffix check for every file except
  one allow-listed module (for example `crates/octet-engine/src/live/claude_auth.rs`). That
  module may name exactly these four variables. It holds the environment
  building.
- The keychain access lives in a second small module that may name its store but no variable.
  Because it runs `security`, it is allow-listed for the `find-generic-password` marker alone.
- New guard tests:
  - A sample with the four variables passes in the allow-listed path and fails anywhere else.
  - An allow-list entry that no longer exists fails the test, so the list cannot go stale.
- The README sentence becomes: "It never reads the vendors' own logins. If you choose to sign
  Claude in with your own API key, Octet keeps that key in your OS keychain and hands it only to
  the `claude` process." docs/tui.md gets a "Sign in to Claude with your own key" section. The
  CHANGELOG notes the change.

## Testing expectations

- Unit tests:
  - both key kinds go in the token variable, and the API-key variable is never set;
  - environment building clears inherited credentials in key mode and changes nothing in
    subscription mode;
  - the workspace header line;
  - the shape check;
  - redaction, with the prefix and last 4 at most.
- Engine tests with the fake Claude child from octet-testkit: the child sees the right
  variables in key mode and none of them in subscription mode, and the key does not appear in
  any event or journal record.
- Command tests: `--auth` with a non-Claude engine is a usage error, and `octet auth set-key`
  reads stdin and never echoes the key. Keychain tests use an in-memory or temporary store; CI
  never touches the real keychain.
- A guard test pass, as above.
- A live check before merge, on the owner's machine and run by hand: key mode with the owner's
  workspace-scoped `sk-ant-usr` key. It is expected to show the credit-balance error until the
  account has credits, and to reply once it has them. Subscription mode still works unchanged.
  Per the repo's rule, all four providers are verified before merging.

## Left to the builder

- How the store tests stay off the real keychain (for example, a store trait with a temporary
  file-backed fake).
- The exact key names in `settings.json`.
- The exact words of the hint line and of the `status` output, kept short and in the repo's
  voice.
- Whether `/auth` has a picker like `/model` or only the arguments.
