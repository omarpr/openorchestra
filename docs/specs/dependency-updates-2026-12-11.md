# Dependency updates for December 11, 2026, and the lost Linear sign-in

Status: revision 2, 2026-12-11. Factory run run-1797030727, spec stage.
Revised with the owner's answers: Linear was signed out with no
indication; one PR; Zed tag v1.32.0.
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
   testing of the whole change. The owner confirmed the symptom: "Linear
   was signed out and I had no indication. Fix it." So the fix has two
   parts: the app must **say so** whenever the Linear sign-in is gone,
   however it went, and it must stop **dropping** a sign-in on failures
   that don't mean Linear ended it.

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

The owner's words: "Linear was signed out and I had no indication." The
evidence agrees:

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
then does not search Linear at all, so OO-11 could not be picked. Sign-in
itself still works, because the owner signed in again.

**Why there was no indication.** Every path is silent today:

- At launch, `linear_check_signed_in` (`workspace/construct.rs:419`, the
  only caller) reads the Keychain and sets `signed_in = Some(false)` when
  there is no entry. Nothing says a sign-in that existed before is gone.
  It runs only at launch, so an entry deleted mid-session (by the other
  app instance, say) is noticed only by the next failing call.
- New Task's Ticket section (`render_new_task_ticket`) returns `None`
  when `ticket_sources()` (`workspace/github_issues.rs:311`) is false,
  that is when Linear is signed out and `gh` isn't ready. The section and
  any note in it disappear. When `gh` is ready, the picker silently lists
  only GitHub issues.
- When a picker call signs the app out (`linear_failed`), the note goes
  into `linear.note`, which shows only inside that same picker, and only
  if the Ticket section is still drawn.
- Only `linear_flush` raises a toast ("Signed out of Linear; … didn't get
  its comment.").
- Settings → Factory says "Not signed in", the same words as for someone
  who never signed in.

We can't tell from today's evidence **why** the entry vanished. It may
have been this app's own `linear_signed_out` after a failed refresh, the
other instance (Dev and release share the entry), or an older build.
So the indication must not depend on the cause.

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
  next one visible, and say why when the app knows.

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

### Linear: say when the sign-in is gone (the owner's complaint)

The app remembers that the user signed in to Linear, in a small record
(see Approach §1). With that record it can tell "never signed in" from
"was signed in, and the sign-in is gone".

- **The moment the app signs the user out**, it raises a failure toast:
  "Signed out of Linear (reason). Sign in again in Settings → Factory."
  This happens in `linear_signed_out` itself, so no caller can be silent.
  The flush path keeps its extra line naming the ticket that didn't get
  its comment.
- **At launch, and each time New Task opens**, the app re-reads the
  Keychain (off the UI thread). If the record says the user was signed in
  and there is no entry, the sign-in is gone. The app then shows the same
  toast once, with the reason it saved or, if none, "Your Linear sign-in
  is gone. Sign in again in Settings → Factory." It also writes that into
  the record, so the toast is not repeated on every launch while the
  warning line below stays.
- **New Task** shows a warning line in the Ticket section while the
  sign-in is gone: "Signed out of Linear (reason)." with a **Sign in with
  Linear** button that starts the same browser flow as Settings. The
  Ticket section is drawn for this even when `gh` isn't ready, so it never
  disappears and takes the warning with it. GitHub issues still list
  under it when `gh` is ready.
- **Settings → Factory** says "Signed out of Linear (reason)" with the
  time, under the Linear row, instead of "Not signed in", while the
  sign-in is gone.
- **Signing in again** clears the warning everywhere.
- **Sign out** (the button) clears the record, so a deliberate sign-out
  shows no warning anywhere, in either instance.
- **Someone who never signed in** sees no change: no record, no warning.
- **An existing sign-in** (entry, no record yet, as after this update) is
  recorded quietly at launch, with no toast.

The four states at launch or New Task:

| Record says signed in | Keychain entry | What the app does |
|---|---|---|
| yes | present | signed in, no warning |
| yes | missing | sign-in is gone: toast once, warning in New Task and Settings |
| no | present | signed in; write the record quietly |
| no | missing | signed out, no warning (never signed in, or signed out on purpose) |

An entry that exists but can't be read or parsed is neither: see below.

### Linear: keep the sign-in through failures that don't end it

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
  (next point), and the user sees the warning above.
- **Another instance's newer sign-in wins.** Before the app refreshes, and
  again before it deletes anything, it re-reads the Keychain. If the saved
  session differs from the one in memory (another instance refreshed or
  signed in), the app adopts it and retries once instead of deleting it.
  If the re-read finds **no entry**, another instance signed out or the
  entry was removed elsewhere. The app does not refresh or save anything,
  ends its epoch and treats it as the table above says: a warning if the
  record still says signed in, none if the record was cleared by a
  deliberate Sign out.
- **One refresh at a time.** All Linear connections in one app share one
  token provider. Concurrent callers wait for a refresh already under way
  instead of starting their own with the same refresh token.
- **The reason is specific.** For example "Linear ended the sign-in
  (invalid_grant)" or "the Keychain entry was removed outside this app".
  The reason is also logged with `log::warn!`. Tokens are never logged or
  shown.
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
  result is not saved, the entry stays deleted, and no warning is shown (a
  deliberate sign-out clears the record).
- The user clicks Sign out in the Dev app while the release app is
  running. The release app's next call or New Task finds no entry and no
  record, so it shows signed out with no warning, and deletes nothing.
- An older build (1.13.0 or the other instance before it updates) deletes
  the entry after a failed refresh. This app's record still says signed
  in, so at the next launch or New Task it shows the warning with "the
  Keychain entry was removed outside this app".
- The user signs in while an old connection's call fails with a sign-out.
  The old connection's epoch has ended, so its failure neither deletes the
  new sign-in nor sets a reason.

## Approach

### 1. Linear sign-in (harness-app)

Files: `crates/harness-app/src/workspace/linear.rs`, a new
`crates/harness-app/src/workspace/linear_auth.rs` if `linear.rs` gets too
long, `crates/harness-app/src/workspace/ui/settings.rs`,
`crates/harness-app/src/workspace/ui/new_task.rs`,
`crates/harness-app/src/workspace/actions/tasks.rs` (New Task opening),
and possibly `crates/linear/src/lib.rs` for pure helpers (error
classification, the record's state table).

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
- **The sign-in record.** A new file `~/.openorchestra/linear-sign-in.json`
  (resolved like `prefs.json` in `workspace/prefs.rs`), not a field in
  `prefs.json`: Dev and release share `~/.openorchestra`, and an older
  build rewrites `prefs.json` without fields it doesn't know. Shape:
  `{"signed_in": bool, "ended": {"reason": String, "at": RFC 3339,
  "announced": bool} | null}`. No tokens, no account details. Written
  atomically (temp file and rename). A missing or unparsable file means
  "no record". Sign in writes `signed_in: true, ended: null`. Sign out
  writes `signed_in: false, ended: null`. `linear_signed_out` and the
  "entry missing" check write `ended`, keeping `signed_in: true`. The
  pure decision (record, Keychain result) → state goes in a function
  with unit tests for every row of the table in Behavior.
- **`linear_signed_out` raises the indication.** It takes the reason,
  writes `ended` to the record, sets `LinearState::signed_out_reason`,
  logs it and raises the failure toast with `set_error_note`. Every path
  that signs the user out goes through it.
- **Check on launch and on New Task.** `linear_check_signed_in` (launch,
  `construct.rs`) also runs when New Task opens
  (`workspace/actions/tasks.rs`, next to its `linear_search`). It reads
  the record and the Keychain, applies the table, raises the toast once
  per ending (`announced`) and sets `signed_out_reason`.
- **Don't hide the Ticket section.** In `render_new_task_ticket`
  (`workspace/ui/new_task.rs`), draw the section when `ticket_sources()`
  is true **or** `signed_out_reason` is set. When the reason is set,
  the first line is the warning with a **Sign in with Linear** button
  calling `linear_sign_in`. Keep `ticket_sources()` itself unchanged,
  since other code reads it to decide whether to search.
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
- **Say why.** `LinearState` gains `signed_out_reason: Option<String>`
  (with the time), set by `linear_signed_out` and by the launch or New
  Task check, and cleared by a successful sign-in or by Sign out.
  Settings → Factory shows it under the Linear row in place of "Not
  signed in". Follow the app text style: no em-dashes and no Oxford
  commas.
- **Keychain read errors.** `load_session` returns
  `Result<Option<OAuthSession>, String>`. `Err` means the read or parse
  failed. `linear_check_signed_in` shows that as a note and leaves
  `signed_in` at `Some(false)`, without deleting anything.

Tests (in `workspace/linear.rs`, next to the existing fakes):

- the record and Keychain state table, one case per row, plus an
  unreadable entry and a missing or corrupt record file;
- the record file round-trips, and is written atomically into a temp
  `HOME`-like dir;
- `linear_signed_out`'s reason text and that a deliberate Sign out clears
  the record (pure parts; no Keychain);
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

#### Code review fixes

The first review found races the in-process epoch couldn't cover. The fixes:

- **One lock for every change to the saved sign-in.** A file lock,
  `~/.openorchestra/linear-sign-in.lock` (`std::fs::File::try_lock`, waited
  for on a timer, given up after about 20 seconds), is taken by sign-in
  (entry and record), Sign out (entry and record), the cleanup after a
  rejection (compare and delete), saving a renewal (compare and save) and
  the launch or New Task check (entry read and record write). Each holder
  opens the file itself, so tasks of one process exclude each other too.
  Builds from before it don't take it. This lock is never held across a call
  to Linear or the browser; the renewal lock below is.
- **A renewal is saved only over the sign-in it renewed.** Anything else
  saved there (another instance's renewal or sign-in) is taken instead; no
  entry means signed out elsewhere, so nothing is saved and the provider is
  retired. A renewal that couldn't be saved is kept in memory, and the older
  saved one isn't mistaken for another instance's.
- **Failures are classified by the bearer Linear refused.** The transport's
  HTTP client is wrapped so each 401 tells the provider which bearer it
  refused. Only a 401 to a token Linear's token endpoint just issued to this
  provider (still its current one) signs out after a renewal. A 401 to a
  starting or adopted token, or to a request with none, is "try again". An
  adopted session that has expired is renewed in the same step.
- **A token-endpoint error is a rejection only on a 4xx.** The status is
  kept (Zed's helper drops it). The reason names the status and a checked
  OAuth code, never the body, the description or a token.
- **Each call first checks the saved sign-in**, and so does a connect that
  reuses the provider. None: nothing is sent, the provider is retired and
  the user is told. Another one: it is used.
- **`tools/list` and the label colors** classify a 401 like any call.
- **Factory comments** refused with a 401 wait for the cleanup under way
  (every one that sign-out stopped, not just the first). Each is sent again
  once if the sign-in turns out to be fine, else named as lost. The cleanup
  holds the lock until the record is written.
- **Sign out never deletes an entry it can't read**, and Settings offers
  Sign out beside the warning only for a sign-in that ended.

Limits: the check before a call can't be atomic with Linear's answer, and a
401 is tied to its bearer, not to its call, so two calls on one connection
can still see each other's 401.

#### Second code review fixes

The second review found five more races. The fixes reverse two things the
first round said:

- **Renewals take a lock across instances.** `~/.openorchestra/linear-renew.lock`
  is held from the renewal's read of the saved sign-in through saving what
  Linear issued, so two instances never send Linear the same refresh token.
  The second waits, then takes the first's renewal. This lock *is* held
  across the token request, which is bounded at 30 seconds, like any call
  to Linear (a renewal waiting longer than 20 seconds for the lock is only
  "try again"). It is always taken before the credential lock, never
  after. Sign-in, Sign out and the cleanup don't take it, so they never wait
  on Linear: a sign-out or new sign-in during a renewal still wins, as the
  renewal's compare-and-save then finds another entry or none. Failing to
  get it is "try again", never a sign-out. New limit: the token request had
  no deadline before; a renewal that gives up after 30 seconds, after Linear
  rotated the token, loses the sign-in.
- **A session is identified by all its credentials.** `SessionKey` is a
  SHA-256 digest of the client registration, access token and refresh
  token, so a new bearer with the same refresh token is another session for
  adoption, compare-and-save and compare-and-delete.
- **A comment is sent again only if Linear provably didn't take it.** Zed's
  client fails every call waiting on the connection when one request gets a
  final 401, so a call's own error doesn't say whether Linear took it. The
  wrapped HTTP client now also records, for each watched tool call (matched
  by its `params` as sent), the last status of each JSON-RPC request that
  carried it. Only a call no request carried (never sent), or whose every
  request got a 401, is resent. It fails closed: a request body that can't
  be read, or a tool call that matches no watch, makes every watched call
  "unsure". Any other is never resent and is named
  ("MIN-5 may not have got its comment."). This reverses the first round's
  "a 401 is tied to its bearer, not its call" for comments: delivery is now
  per call. Whether the sign-in ended is still decided per connection.
- **A sign-in ending from a replaced search or pick is still handled.** The
  picker drops a stale answer, but not a `SignedOut` in it.
- **A refused session the Keychain wouldn't delete stays ended.** The
  cleanup reports the failed removal. The record keeps the refused session's
  digest (never a token) in its ending, so the standing check doesn't take
  that entry for a sign-in. It tries the removal again. Any other entry (a
  new sign-in, from any build) clears the ending.
- **One ending is recorded and toasted once.** An ending already recorded
  for the same sign-in (by another instance, or by the standing check)
  keeps its reason and time; the toast isn't raised again, and a lost
  comment is said on its own.
- OAuth error codes are shown only from the RFC 6749 and 6750 list.

Not covered by these tests: the comment and renewal tests drive the wrapped
HTTP client and the provider with fakes, not Zed's real `HttpTransport` and
client, as harness-app has no gpui test support.

#### Third code review fixes

The third review found four ways the sign-in could still end silently, or
be used after it ended:

- **An ending is said even when no call waits for it.** Zed's 30-second
  call timer starts when a call is queued, so a slow 401 and a slow token
  request could outlast the call, and the connection is dropped once the
  call fails. Each renewal now runs on its own task (`Detached`), so
  neither stops it halfway. The provider says a refused refresh token, a
  session with none, or a saved sign-in that went to one workspace-wide
  listener, which handles it as a call's sign-out would be
  (`linear_signed_out`). A transport wrapper (`Reporting`) says a 401 to a
  token Linear had just issued when the connection gives up. The epoch
  check makes every repeat a no-op, and the record keeps the toast to one.
  A 401 to a token Linear just issued is final only where the transport
  gives up; the fourth review fixes below keep that send running when the
  connection is dropped first.
- **Nothing is sent after the app signs out or in again.** Each provider
  belongs to its sign-in's epoch. Once that ends, it offers no token and
  renews nothing, and the wrapped HTTP client refuses every request just
  before it would go out, with a bearer or without. A comment queued behind
  a slow request stays unsent, so it's resent under a new sign-in or named
  as lost. Sign out marks the app signed out at once, before the entry is
  removed, so such a comment is never resent while the removal runs. A call
  the gate stopped because the saved sign-in went is a sign-out, not "try
  again".
- **A refused session the Keychain kept is never used again.** A new
  connection's read, and the provider's reads before each call and renewal,
  treat it as no sign-in. Its cleanup names that session, so the removal is
  tried again, and it is never taken for another instance's sign-in.
- **An ending is never the picker's note.** A failed search or pick that
  ended the sign-in leaves the note empty: the warning line says it once the
  cleanup records an ending, and never after a deliberate sign-out in either
  instance. An earlier sign-in's failure says "try again" only while signed
  in.

#### Fourth code review fixes

The fourth review found three more gaps:

- **No connection opens while Sign out runs.** Sign out ends the epoch at
  once, but the Keychain removal waits for the lock. A factory comment
  flushed meanwhile connected again, read the old entry under the new
  epoch and posted. Now no connection opens until every Sign out under way
  finishes (`LinearState::conn_or`): the call answers as the sign-in the
  Sign out ended, so its comment is settled as lost, never sent or held.
  Once the Sign out finishes, connections open again: to find the entry
  gone, or kept when the removal failed.
- **A retry's 401 is followed after the call gave up.** `Reporting` runs
  each send on its own task, bounded at 180 seconds (two renewals with
  their lock waits, and the requests around them). When Zed's RPC times
  out and drops the connection while the retry with a renewed token is
  out, a 401 to it is still classified and said once. The epoch gate still
  holds: once the sign-in ended, the retry is not sent and nothing is
  said. A consequence: a timed-out call's request can still reach Linear
  after the app said it failed. A timed-out call is a "try again" error,
  never resent, so a comment is not doubled.
- **A refused renewal that was never saved ends the saved sign-in it came
  from.** When saving a renewal (A to B) fails, the provider keeps B in
  memory and A stays saved. Linear refusing B used to name B alone, so the
  cleanup took A for a newer sign-in and said the app was signed in again.
  The provider now tracks renewals kept only in memory, and a refusal of
  one carries A (`Refused::renewed_from`). Under the lock the cleanup
  deletes A if it is still saved, keeps the ending with A's digest if the
  Keychain won't let it go, and keeps only a genuinely newer sign-in.

Not covered by these tests: the Sign out test drives `LinearState::conn_or`
with a fake caller, not the real `linear_sign_out` and `linear_flush` with
a held Keychain removal, as harness-app has no gpui test support.

#### Fifth code review fixes

The fifth review found five more gaps. Three were one bug: a check, then a
wait, then a request. Each request is now checked where it leaves the app.

- **A queued connect runs for the sign-in it was asked under.** `connect`
  read the epoch when its task first ran, so a connect queued before Sign
  out read the old entry and built a provider for the new sign-in. It now
  takes the epoch `linear_conn` saw (`connect_tokens`), and answers as the
  ended sign-in before reading the Keychain and after each wait.
- **A refused session is never used while its cleanup runs, or after the
  cleanup gave up on the lock.** No connection opens while a cleanup is
  under way (`conn_or`); a comment flushed meanwhile is held for the
  cleanup to settle. The refusal is kept in memory
  (`linear_auth::Unrecorded`) from the moment it is found until a step
  holding the lock records it, removes the session or finds another one
  saved. The standing check, a connect and its store treat a session it
  ended as refused (`with_unrecorded`), and the standing check records it
  under the lock (as said, so the toast isn't raised twice). The standing
  check also waits while a cleanup is under way.
- **An MCP request is checked as it leaves.** `Watched::send` re-reads the
  saved sign-in right before the request goes out, not only before the
  call: none (or a refused one) sends nothing and the call stays unsent;
  another instance's sign-in goes out with its bearer, never the one the
  request was built with.
- **A token request is checked as it leaves.** `renew` checks the epoch
  again after reading the saved sign-in, and the token request's client
  sends nothing once the sign-in ended.
- **A sign-in with no refresh token ends only when Linear refuses its
  token.** Its token is offered whatever its expiry, so Zed never asks for
  a renewal ahead of a call, and a renewal with nothing to renew with is no
  ending by itself. Only a real 401 to the call is
  (`Reporting`, `McpCaller`).

Not covered by these tests: the queued connect is tested through
`connect_tokens`, and the cleanup gate through `LinearState::conn_or`, not
the real `connect`, `linear_signed_out` and `linear_check_signed_in` with a
held lock, as harness-app has no gpui test support.

#### Sixth code review fixes

- **A Keychain read that fails while signed in keeps the sign-in.** The
  standing check took `Unreadable` for an ending, which ended the epoch,
  so a renewal Linear had already rotated was dropped instead of saved
  (`KeychainStore`'s save saw a superseded sign-in). Now the epoch, the
  provider and the renewal stay (`LinearState::apply_standing`), and the
  renewal saves only after it compares the saved entry under the lock
  (`save_renewal`). New Task and Settings show "Couldn't read the Linear
  sign-in from the Keychain" while it lasts, with Sign in to replace it.
- **A missing entry found as a request leaves is said.** When
  `Watched::send` was still waiting for its saved-session check as Zed's
  RPC timer fired, nothing said the ending. `check_saved` now reports it
  when it retires the provider on a missing entry. The epoch guard keeps
  the app's own sign-out quiet, and the cleanup's record check tells a
  sign-out elsewhere (no warning) from a removed entry (warned).
- **A refusal stays in memory until it is on disk or its session is
  gone.** `write_record` returns its result. A cleanup whose removal
  failed lets the refusal go only once its record is written
  (`record_ended`, `AfterRejection::settles`). The same goes for its merge
  of earlier endings and for the standing check (`settle_pending`). The
  standing shown merges the endings still in memory, so a failed write
  never shows the refused session as signed in.
- **A sign-out elsewhere clears an old warning here.** A cleanup that
  finds no ending in the record clears the shown ending and the unreadable
  warning (`LinearState::show_ending`), and keeps the note about a comment
  it stopped. A cleanup that records an ending, or adopts another
  instance's sign-in (`LinearState::adopted`), clears an earlier failed
  read's warning too, as it read the entry whole.
- **A picked ticket stays in New Task.** With the sign-in gone and gh not
  ready, the Ticket section drew only the warning, hiding a ticket that
  still goes with the task. It now draws the picked card and its ✕, and
  hides only the search (`ticket_body`).

Not covered by these tests: the standing and cleanup steps are tested
through `LinearState`, `settle_pending`, `record_ended` and `save_renewal`,
not the real `linear_check_signed_in` and `linear_signed_out` with a held
Keychain, and the Ticket section through `ticket_body`, not a rendered
dialog, as harness-app has no gpui test support.

#### Seventh code review fixes

- **Nothing is sent while the saved sign-in can't be read.** `check_saved`
  took a failed read for "the one in use", so a queued factory comment
  could go out with a bearer another instance had signed out of, and a
  renewal could send a refresh token another instance had replaced (which
  Linear would refuse, ending the sign-in). A failed read is now
  `SavedCheck::Unverified`: `Guarded`, `Watched::send` and the kept
  provider in `connect_tokens` send nothing and answer "try again" (a
  `Call` error, never an ending), and the provider and epoch are kept.
  `renew` returns `Transient` before any token request. A comment stopped
  this way is reported in a note and not sent again, as for any other
  failure that isn't an ending.
- **A renewal whose save failed is saved once the Keychain recovers.**
  `check_saved`, finding the saved entry still the one the session in use
  was renewed from, saves that renewal again through the store's
  compare-and-save under the lock (`save_unsaved`), with no token request.
  A sign-out, a new sign-in or another instance's renewal since still wins.
- **Sign out records the deliberate sign-out first.** `sign_out` (was
  `sign_out_entry`) reads the entry, writes `signed_out` to the record,
  then removes the entry. A record that can't be written removes nothing.
  A removal that fails puts the earlier record back, so a refused session
  it kept stays refused. **Sign in** says when its record couldn't be
  written (`signed_in_unrecorded`) and runs the standing check, which
  writes `signed_in` while the entry is present (as at launch and each
  time New Task opens).
- **A refused fresh bearer outlasts a transient retry.** A 401 to a bearer
  issued during the call ended the sign-in only when no renewal, or a
  successful one, followed. When the retry's renewal couldn't reach Linear
  the classifier saw only that. `Refusal` now says whether the refused
  bearer was issued by a renewal that finished during the call (`fresh`,
  from the generation it was issued at), and such a refusal signs out over
  a `Transient` renewal. A bearer renewed in an earlier call, refused now
  with a transient renewal, still keeps the sign-in. A refusal counts only
  while its session is still the one in use.

Each new test fails with its fix reverted (checked one at a time).
Not covered: the UI side of a failed sign-in record write (the note and
the standing check it starts) is untested, as harness-app has no gpui test
support.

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
Linear sign-in fix (it now says when you're signed out and keeps the
sign-in through failed calls), and "Built on Zed v1.32.0" with the
dependency updates. Update `docs/architecture.md` where it names the Zed
pin.

### 5. One pull request, separate commits

Everything ships in one PR (the owner's choice). Keep it bisectable with
separate commits, each building and testing on its own, in this order:

1. The Linear fix, on the current Zed pin (plus its changelog line).
2. The Zed v1.32.0 bump with its API fixes, `audit.toml` and the
   architecture doc (plus its changelog line).
3. The other lockfiles (root, scripts, `pi-ext`, `web/remote`).

Run the full regression list in Validation after the last commit.

## Decisions

Owner's decisions:

- **D1: the Linear bug is the lost sign-in with no indication.** The owner
  said "Linear was signed out and I had no indication. Fix it." The fix
  shows a warning however the sign-in went (primary), and stops the app
  from dropping it on failures that don't end it (secondary, since
  today's cause can't be proven).
- **D2: one pull request with everything**, kept bisectable with separate
  commits (Approach §5). So `next` is implement.
- **D3: target Zed tag v1.32.0** (`53049128656d3c46bf910399794d78b2ae83c10e`),
  pinned by rev like the last bump.

Assumptions:

- **A1 (assumption): a sign-in record outside `prefs.json` and the
  Keychain.** It's the only way to tell "was signed in" from "never
  signed in" after a restart or when another instance or an older build
  deleted the entry. A separate file keeps older builds from dropping it.
  It holds no token. After an ending it keeps a SHA-256 digest of the
  session Linear refused, so that entry isn't taken for a sign-in while
  it is still saved.
- **A2 (assumption): where the warning shows.** A one-time toast per
  ending, a persistent line with a Sign in button in New Task's Ticket
  section, and the reason in Settings → Factory. No system notification
  and no sidebar badge.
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
- **A7 (assumption): the security audit stays strict.** No new ignore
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
- [ ] Each of the three commits in Approach §5 builds and passes
      `cargo test` in `crates/harness-app` on its own.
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
- [ ] Note what the scratch `HOME`'s Keychain lookup returns, "no entry"
      or "unreadable", and say so in the PR; don't assume it. The next
      three checks need "no entry".
- [ ] Without a `linear-sign-in.json` record in the scratch `HOME`, and
      the lookup saying "no entry": Settings → Factory shows "Not signed
      in" with no warning, New Task has no Linear warning, and no toast
      appears.
- [ ] If the lookup says "unreadable" instead: a toast and the warning
      line in New Task and Settings say the sign-in couldn't be read from
      the Keychain (`Standing::Unreadable`), and nothing is deleted.
- [ ] With a planted record `{"signed_in": true, "ended": null}` and no
      Keychain sign-in: a toast says the Linear sign-in is gone, New Task
      shows the warning line with a Sign in with Linear button (also with
      `gh` not ready, so the Ticket section still shows), and Settings →
      Factory shows the reason. After a relaunch the warning lines stay
      and the toast doesn't repeat.
- [ ] With that record, clicking Sign out in Settings clears the warning
      everywhere and the record says `signed_in: false`.

Owner-run (needs the real Keychain and a browser; listed in the PR):

- [ ] After updating, the existing sign-in still works with no toast, and
      `~/.openorchestra/linear-sign-in.json` now says `signed_in: true`.
- [ ] Deleting the Keychain entry by hand (Keychain Access) while the app
      runs, then opening New Task, shows the warning and the toast.
- [ ] Signed in, New Task lists the `factory` tickets and picks one.
- [ ] With the network off, a pick fails with a "couldn't reach Linear"
      note, Settings still says signed in, and after reconnecting the next
      search works without signing in again.
- [ ] After a day or more, the app is still signed in, so a refresh
      worked.
