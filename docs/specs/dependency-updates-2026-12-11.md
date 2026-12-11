# Dependency updates for December 11, 2026, and the lost Linear sign-in

Status: draft, 2026-12-11. Factory run run-1797030727, spec stage.
Linear ticket OO-11.

## Problem

The owner asked for three things:

1. **A dependency bump focused on security.** Update every lockfile the
   security audit checks, and clear any advisory that has a reachable fix.
2. **A bump of the Zed crates** ("zed creates" in the request). harness-app
   pins about 50 crates from `zed-industries/zed` at rev
   `d62d34e7670e83f6972ce583a54530bab66e8d9e` (tag v1.31.0, pinned
   2026-12-03 in a338910). Zed released v1.32.0 on 2026-12-09
   (`53049128656d3c46bf910399794d78b2ae83c10e`).
3. **A fix for "Linear integration isn't working"**, plus regression
   testing of the whole change.

### What the audit shows today

| Lockfile | Tool | Result on 2026-12-11 |
|---|---|---|
| `Cargo.lock` (root workspace) | cargo audit | 0 vulnerabilities; 1 allowed warning (unsafe-libyaml, unmaintained) |
| `crates/harness-app/Cargo.lock` | cargo audit (with `.cargo/audit.toml`) | 0 un-ignored vulnerabilities; 13 allowed warnings (unmaintained or unsound crates in the Zed cone, including RUSTSEC-2026-0253 lru 0.16.4) |
| `script/android-grpc-gen/Cargo.lock` | cargo audit | clean |
| `script/windows/fxc-shim/Cargo.lock` | cargo audit | clean |
| `pi-ext/package-lock.json` | npm audit | 0 vulnerabilities |
| `web/remote/pnpm-lock.yaml` | pnpm@12.21.0 audit | no known vulnerabilities |

Nothing fails the security-audit workflow today. So the security goal is
to keep it that way after the Zed bump, to retire ignore entries that the
bump makes unnecessary, and to pick up semver-compatible patch releases.

### What happened to Linear

The owner gave no symptom. This is what the evidence shows:

- On Dec 6 the integration worked. OO-9 and OO-10 were picked in New Task
  and attached to their tasks, and the factory posted comments on OO-10
  (last one 2026-12-06 23:43 UTC).
- Today the release app (1.13.0) started at 18:08:33 local time. OO-11 was
  created in Linear at 18:10:52. This task was created at 18:12 with the
  ticket's text pasted as a plain brief, and with no ticket attached.
- At 18:12 to 18:14, triage found **no saved Linear sign-in** in the
  Keychain (`openorchestra-linear:https://mcp.linear.app/mcp`).
- The Keychain entry was **created again at 18:14:32** (its `cdat` and
  `mdat`). The owner signed in again right after giving up on the picker.

When the app has no saved sign-in, `linear.signed_in` is `false`. New Task
then does not search Linear at all, so OO-11 could not be picked. The
user-visible failure was "my Linear sign-in vanished, and the picker
didn't find my ticket". Sign-in itself still works, because the owner
signed in again.

Only two code paths delete the saved sign-in. One is **Sign out**, a
deliberate click. The other is `linear_signed_out`, which any call that
comes back `LinearError::SignedOut` triggers. That error is too broad:

- Zed's `McpOAuthTokenProvider::try_refresh` returns `Ok(false)` for
  every failed refresh: a network error, a 5xx, a malformed body or a real
  `invalid_grant` alike (`context_server/src/oauth.rs`, it only logs a
  warning). The transport then records the 401 challenge, and the app's
  `signed_out()` is just `challenge.is_some()`. So **any failed token
  refresh deletes the saved sign-in**.
- **Several refreshes can race on the same refresh token.** Each
  `connect` loads the session from the Keychain and builds its own token
  provider. `linear_flush` spawns one connect per queued comment when no
  connection is kept. A pick can race a search, and `linear_enrich` runs
  calls on a shared connection whose provider refreshes concurrently.
  Linear's MCP server (`mcp.linear.app`, an OAuth 2.1 server that rotates
  refresh tokens, see Decisions A4) can reject the loser. Then the app
  saves whichever refreshed session arrives last, possibly the one Linear
  has already invalidated.
- **Two app instances share the one Keychain entry** (the Dev and release
  apps share state). Each keeps its own copy of the session in memory. One
  instance rotates the refresh token; the other's next refresh then fails
  and **deletes the entry both of them use**.
- `load_session` turns "no entry", "Keychain read failed" and "the JSON
  no longer parses" into the same `None`, so Settings can say "signed out"
  when the entry is only unreadable.
- Nothing records why the sign-in ended. The app logs only to stderr, so
  the cause of today's loss cannot be recovered. The fix must make the
  next one visible.

Ruled out: Linear's discovery endpoints, the five tools' arguments and the
`list_issues` response shape (triage). Zed's `context_server` crate did not
change between v1.31.0 and v1.32.0, and neither did the toolchain. Today's
1.13.0 changes (Agent picker, factory record) and Dec 9's `lsp_http.rs`
don't touch the Linear client or the credential calls.

## Behavior

### Dependencies

Nothing changes for the user except what Zed v1.32.0 changes in the
editor, terminal and language-server views that harness-app embeds. Every
screen must look and work as it did on 1.13.0 (see Validation).

### Linear

- **A sign-in survives a failed call.** If Linear can't be reached, times
  out or answers with a server error, the user stays signed in. The
  picker's note says what went wrong and that they can try again, for
  example: "Couldn't reach Linear (timed out). Try again." Settings →
  Factory still shows them signed in.
- **Only Linear ending the sign-in signs the user out.** That happens when
  the refresh token is refused (`invalid_grant`, or Linear no longer knows
  the client: `invalid_client`, `unauthorized_client`). The same holds
  when Linear still answers 401 to a freshly refreshed token, or the
  session has no refresh token and the access token is refused. Then the
  saved sign-in is removed, unless another instance already replaced it
  (next point).
- **Another instance's newer sign-in wins.** Before the app refreshes, and
  again before it deletes anything, it re-reads the Keychain. If the saved
  session differs from the one in memory (another instance refreshed or
  signed in), the app adopts it and retries once instead of deleting it.
- **One refresh at a time.** All Linear connections in one app share one
  token provider. Concurrent callers wait for a refresh already under way
  instead of starting their own with the same refresh token.
- **The reason is shown.** When the app does sign the user out, Settings →
  Factory says why, under the Sign in button, until they sign in again.
  For example: "Linear ended the sign-in (invalid_grant). Sign in again."
  New Task, with Linear signed out and a saved reason, shows the same
  line where the Linear results would be. It does not silently show only
  GitHub. The reason is also logged with `log::warn!`.
- **An unreadable Keychain entry is not "signed out".** If the entry
  exists but can't be read or parsed, Settings says "Couldn't read the
  Linear sign-in from the Keychain (…)". Signing in again replaces it. The
  app never deletes an entry it couldn't read.
- **Sign out stays as is**: it deletes the entry, and no refresh begun
  before it is saved after it (the existing `SignInEpoch` guarantee).

Edge cases:

- A refresh fails with a network error and a later call succeeds. The
  user never sees a sign-out, and the refreshed tokens are saved once.
- Two factory events queue comments while no connection is kept. Exactly
  one connect and at most one refresh happen, and both comments post.
- Instance A refreshes and saves; instance B then refreshes with the old
  token and Linear refuses it. B adopts A's saved session and retries. B
  deletes nothing, and the user stays signed in in both.
- The user clicks Sign out while a refresh is under way. The refresh's
  result is not saved, the entry stays deleted, and no "Linear ended the
  sign-in" reason is shown (a deliberate sign-out has no reason).
- The user signs in while an old connection's call fails with a sign-out.
  The old connection's epoch has ended, so its failure neither deletes the
  new sign-in nor sets a reason.

## Approach

### 1. Linear sign-in (harness-app)

Files: `crates/harness-app/src/workspace/linear.rs`, a new
`crates/harness-app/src/workspace/linear_auth.rs` if `linear.rs` gets too
long, `crates/harness-app/src/workspace/ui/settings.rs`,
`crates/harness-app/src/workspace/ui/new_task.rs`, and possibly
`crates/linear/src/lib.rs` for pure helpers (error classification).

- **The app's own token provider.** Implement
  `context_server::oauth::OAuthTokenProvider` in the app (`LinearTokens`)
  instead of using `McpOAuthTokenProvider`. It holds the session and does
  the refresh itself with `oauth::refresh_tokens` (public), guarded by an
  async mutex so only one refresh runs at a time. A caller that waited
  sees the new token and does not refresh again. Its `try_refresh`:
  1. re-reads the Keychain. If the saved session has a different refresh
     token than the one in memory, it adopts that session and returns
     `Ok(true)` without calling Linear;
  2. otherwise it calls `refresh_tokens`, and on success saves the new
     session (still gated on `SignInEpoch`) and returns `Ok(true)`;
  3. on failure it records the failure's kind in the provider and returns
     `Ok(false)`. `Rejected(code)` is a
     `context_server::oauth::OAuthTokenError` (downcast the `anyhow::Error`)
     whose `error` is `invalid_grant`, `invalid_client` or
     `unauthorized_client`. `Transient(message)` is everything else.
- **One provider per sign-in.** `LinearState` keeps the provider (with its
  epoch) and hands it to every `connect`. A new sign-in or a sign-out
  replaces it. `connect` loads the session only when no provider exists
  for the current epoch.
- **Single-flight connect.** `conn_or_connect` shares one in-flight
  connect: a `Shared` future kept in `LinearState` while it runs. So the
  picker, enrichment and `linear_flush` never open two connections at
  once. `linear_flush` connects once per flush, not once per event.
- **Classify failures by cause, not by challenge.** Replace
  `signed_out(challenge)` with a function that takes the challenge and the
  provider's last refresh failure. The result is `SignedOut` only for a
  `Rejected` refresh, or a 401 with no refresh token, or a 401 right after
  a successful refresh. A challenge with a `Transient` refresh failure is
  `LinearError::Call("couldn't renew the Linear sign-in (…); try again")`.
  Keep the function pure and unit-tested.
- **Delete only what was rejected.** `linear_signed_out` takes the session
  that was rejected (its refresh token, never logged). Before deleting, it
  re-reads the Keychain and deletes only if the saved session still has
  that refresh token, and only if the epoch is still current. Otherwise it
  adopts the saved session (signed in) and leaves it.
- **Say why.** `LinearState` gains `signed_out_reason: Option<String>`,
  set by `linear_signed_out` and cleared by a successful sign-in or by
  Sign out. Settings → Factory shows it under the Linear row. New Task
  shows it in the ticket area when Linear is signed out and a reason is
  set. Follow the app text style: no em-dashes and no Oxford commas.
- **Keychain read errors.** `load_session` returns
  `Result<Option<OAuthSession>, String>`. `Err` means the read or parse
  failed. `linear_check_signed_in` shows that as a note and leaves
  `signed_in` at `Some(false)`, without deleting anything.

Tests (in `workspace/linear.rs`, next to the existing fakes):

- the failure classifier, one case per row of the classification above;
- `LinearTokens` with a fake HTTP client: a network error is `Transient`,
  `{"error":"invalid_grant"}` is `Rejected`, and two concurrent
  `try_refresh` calls make one token request;
- adopting a newer saved session instead of refreshing (credentials read
  through an injectable trait or closure, so no Keychain is needed);
- `linear_signed_out` deletes only when the saved refresh token matches
  the rejected one;
- the existing `a_refresh_from_before_sign_out_is_not_saved` and
  `an_invalid_token_signs_out` tests still pass, adapted to the new types.

### 2. Zed v1.32.0 (harness-app)

Files: `crates/harness-app/Cargo.toml`, `crates/harness-app/Cargo.lock`,
`crates/harness-app/rust-toolchain.toml` (expected unchanged: v1.32.0
still declares 1.100.0), `crates/harness-app/.cargo/audit.toml`,
`docs/architecture.md` (it names the pin), and whatever source the API
changes touch. The last bump needed fixes in `link_routing/platform.rs`
and `workspace_host.rs`.

- Replace every `rev = "d62d34e7…"` with
  `53049128656d3c46bf910399794d78b2ae83c10e`, and keep the `# tag v1.32.0`
  comment style of the last bump. Then `cargo update` from
  `crates/harness-app` so the cone and its semver-compatible transitive
  crates resolve together.
- Build, clippy and test **from `crates/harness-app`**. The root workspace
  excludes it, so a root build passes without building it. Do **not** run
  `cargo fmt` there.
- Fix API breaks with the smallest change. Don't refactor around them.
- Re-verify every `audit.toml` entry against the new lockfile, as its
  header requires. Update the "VALID ONLY FOR" rev and date. Drop an
  entry whose crate is gone or fixed. Keep one that still applies with
  its reachability note re-checked. Add a new entry only with the same
  kind of reachability argument; never to silence a reachable advisory.
- Check the unmaintained and unsound warnings, including lru
  RUSTSEC-2026-0253. If a fixed version is reachable with a
  semver-compatible `cargo update -p`, take it; otherwise leave it as a
  warning (warnings don't fail the job).

### 3. The other lockfiles

- Root `Cargo.lock`: `cargo update` (semver-compatible only), then
  clippy and test the workspace.
- `script/android-grpc-gen` and `script/windows/fxc-shim`: `cargo update`
  in each. fxc-shim is Windows-only and CI checks it. Cross-clippy it from
  the Mac only if the toolchain target is installed.
- `pi-ext`: `npm update` within the ranges in `package.json`, then
  `npm test`.
- `web/remote`: `pnpm update` within ranges (pnpm@12.21.0), then its
  build. Major-version bumps of npm or pnpm packages are out of scope
  unless one fixes an advisory.

### 4. Changelog and docs

One `CHANGELOG.md` line under Unreleased per user-visible commit: the
Linear sign-in fix, and "Built on Zed v1.32.0" with the dependency
updates. Update `docs/architecture.md` where it names the Zed pin.

## Decisions

Assumptions are marked; the owner did not decide them.

- **A1 (assumption): the Linear bug is the lost sign-in.** The Keychain
  timeline shows the sign-in was gone at 18:12 and re-created at 18:14.
  The fix makes the app keep a sign-in through transient and concurrent
  failures, and say why when it does drop one. If the owner saw something
  else (an error note, a sign-in that fails), that is an open question,
  and the fix may need more.
- **A2 (assumption): target Zed tag v1.32.0** (`53049128`), pinned by
  rev like the last bump, not the moving `v1.32.x` branch head. A tag is
  a released, reproducible point, and the last bump pinned a tag too.
- **A3 (assumption): semver-compatible updates only**, except where a
  major bump is the only fix for an advisory. The request is
  security-focused, and no advisory needs a major bump today.
- **A4 (assumption): Linear rotates refresh tokens.** `mcp.linear.app`
  advertises an OAuth 2.1 server with `refresh_token` grants. The spec
  doesn't depend on whether reuse of an old refresh token is refused. The
  single-flight refresh and re-read-before-delete are correct either way.
  Don't test rotation against the owner's real session.
- **A5 (assumption): no log file.** The reason a sign-in ended is shown in
  the app and logged to stderr. Adding a log file is a separate change.
- **A6 (assumption): own token provider, not a Zed patch.** The
  classification lives in the app, because `McpOAuthTokenProvider`
  swallows the refresh error and Zed is consumed by rev.
- **A7 (recommended, open): two pull requests.** PR 1 is the Linear
  sign-in fix on the current Zed pin, small and shippable on its own.
  PR 2 is the Zed v1.32.0 bump and the lockfile updates. A regression in
  PR 2 then can't hide or be confused with the Linear fix, and the owner
  gets Linear working without waiting for the bump. Hence `next: plan`.
- **A8 (assumption): the security audit stays strict.** No new ignore
  entry for a reachable advisory. If one appears after the bump with no
  fix, stop and ask.

## Validation

Machine-checkable (the implementer runs these):

- [ ] `cargo audit --file Cargo.lock` passes in the root, in
      `crates/harness-app` (with its `audit.toml`), in
      `script/android-grpc-gen` and in `script/windows/fxc-shim`.
- [ ] `npm audit` passes in `pi-ext`, and `npx --yes pnpm@12.21.0 audit`
      passes in `web/remote`.
- [ ] Every `rev =` for zed in `crates/harness-app/Cargo.toml` is
      `53049128656d3c46bf910399794d78b2ae83c10e`, and the lockfile has no
      other zed rev (`grep -c d62d34e7 crates/harness-app/Cargo.lock` is 0).
- [ ] `audit.toml` names the new rev and date, and each remaining entry's
      note is re-verified (`cargo tree -i <crate> --target all -e all`).
- [ ] In `crates/harness-app`: `cargo build`, `cargo clippy --all-targets
      -- -D warnings` and `cargo test` pass.
- [ ] In the root: `cargo clippy --all-targets -- -D warnings` and
      `cargo test --no-fail-fast` pass.
- [ ] `pi-ext`: `npm ci && npm test` pass. `web/remote`: install and
      build pass.
- [ ] The new Linear unit tests listed in Approach §1 exist and pass, and
      the existing Linear tests still pass.
- [ ] No source file in `crates/harness-app` is reformatted beyond the
      lines the change needs (no `cargo fmt`).
- [ ] CI is green, including the Windows jobs, which can't be checked
      locally.

Regression (visual, in an isolated scratch app: own `.app` copy, own
`HOME`, short `TMUX_TMPDIR`, `TMUX` unset; never the owner's running app):

- [ ] The app launches on Zed v1.32.0, and the sidebar, task list, New
      Task, Settings and factory views render as on 1.13.0.
- [ ] An agent pane opens a shell; typing, scrollback and resize work.
- [ ] The editor and diff viewer open a file and a diff; markdown preview
      renders.
- [ ] A language server starts for a Rust or TypeScript file (Dec 9's
      `lsp_http` path).
- [ ] Settings → Factory shows Linear signed out (a scratch `HOME` has no
      Keychain sign-in) with no error, and New Task opens without one.

Owner-run (needs the real Keychain and a browser; listed in the PR):

- [ ] Signed in, New Task lists the `factory` tickets and picks one.
- [ ] With the network off, a pick fails with a "couldn't reach Linear"
      note, and after reconnecting the next search works without signing
      in again.
- [ ] After a day or more, the app is still signed in, so a refresh
      worked.
