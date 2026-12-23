//! Linear: signing in to Linear's MCP server, and the calls the app makes
//! through it (tickets for New Task's picker, a ticket in full, a comment).
//! The pure parts are in the `linear` crate.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use context_server::oauth::{self, OAuthSession};
use context_server::transport::HttpTransport;
use context_server::types::{requests, CallToolParams, ListToolsResponse};
use context_server::{ContextServer, ContextServerId};
use futures::future::{BoxFuture, FutureExt as _, LocalBoxFuture, Shared};
use futures::StreamExt as _;
use gpui::AsyncApp;
use linear::{Ticket, Tool};
use serde_json::Value;

use super::linear_auth::{
    self, AfterRejection, CredentialLock, Deliveries, Delivery, Detached, Ending, Failure, LinearTokens, Mark,
    Refused, RenewGuard, Reporting, Saved, SavedCheck, SavedRead, SessionKey, SessionStore, Vault, Watched,
};

/// The credential entry holding the app's Linear sign-in (an
/// [`OAuthSession`] as JSON), its own, apart from any other MCP client's.
const CREDENTIALS_URL: &str = "openorchestra-linear:https://mcp.linear.app/mcp";
const CREDENTIALS_USER: &str = "mcp-oauth";

/// How long one call to Linear may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long sign-in waits for the browser to come back.
const SIGN_IN_WAIT: Duration = Duration::from_secs(5 * 60);

/// `work`, unless `deadline` comes first: then an error saying `what`.
pub(crate) async fn before<T>(
    work: impl std::future::Future<Output = anyhow::Result<T>>,
    deadline: impl std::future::Future<Output = ()>,
    what: &str,
) -> anyhow::Result<T> {
    futures::pin_mut!(work, deadline);
    match futures::future::select(work, deadline).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), _)) => Err(anyhow::anyhow!("{what}")),
    }
}

/// How many tickets the picker lists at most.
const LIST_LIMIT: u32 = 50;

/// The most pages of Linear's tool list that are read.
const TOOL_PAGES: usize = 20;

/// `tools/list` with the page to read, which Zed's own request can't say.
struct ListToolsPage;

#[derive(serde::Serialize, serde::Deserialize)]
struct ListToolsPageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

impl context_server::types::Request for ListToolsPage {
    type Params = ListToolsPageParams;
    type Response = ListToolsResponse;
    const METHOD: &'static str = "tools/list";
}

/// The names of every tool, reading `page` after page until one names no
/// next (at most [`TOOL_PAGES`]).
async fn all_tools<E, F>(mut page: impl FnMut(Option<String>) -> F) -> Result<Vec<String>, E>
where
    F: std::future::Future<Output = Result<ListToolsResponse, E>>,
{
    let mut tools = Vec::new();
    let mut cursor = None;
    for _ in 0..TOOL_PAGES {
        let listed = page(cursor).await?;
        tools.extend(listed.tools.into_iter().map(|t| t.name));
        cursor = listed.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}

/// Linear ended the sign-in (or it is gone): why, which sign-in
/// ([`SignInEpoch`]) the call was made under, the saved session Linear
/// refused, if any (only that one is deleted), and whether the call
/// provably didn't reach Linear (`unsent`: never sent, or refused with a
/// 401), so it can be sent again without doubling it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SignOut {
    pub(crate) reason: String,
    pub(crate) epoch: u64,
    pub(crate) rejected: Option<Refused>,
    pub(crate) unsent: bool,
}

/// Why a call to Linear did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinearError {
    /// Linear ended the sign-in, or there is none: sign in again. A call
    /// that only failed to renew it is a [`LinearError::Call`].
    SignedOut(SignOut),
    /// Linear's MCP server no longer offers this tool.
    MissingTool(&'static str),
    Call(String),
}

impl std::fmt::Display for LinearError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinearError::SignedOut(s) => write!(f, "{}", linear_auth::ended_toast(&s.reason, None)),
            LinearError::MissingTool(name) => write!(f, "Linear's MCP server no longer offers `{name}`"),
            LinearError::Call(reason) => write!(f, "{reason}"),
        }
    }
}

/// What a tool call returned.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CallResult {
    pub structured: Option<Value>,
    pub text: String,
    pub is_error: bool,
}

/// Calls one MCP tool: Linear's server ([`McpCaller`]), or a fake in tests.
pub(crate) trait ToolCaller: Send + Sync {
    fn call(&self, name: &str, args: Value) -> BoxFuture<'static, Result<CallResult, LinearError>>;
}

/// What a call to `server` begun at `mark` that failed means for the
/// sign-in held by `tokens` (see [`LinearTokens::failure_since`]). `None`
/// when it wasn't about the sign-in.
fn sign_in_failure(server: &ContextServer, tokens: &LinearTokens, mark: Mark) -> Option<LinearError> {
    if !tokens.live() {
        // The app signed out or in again meanwhile: an earlier sign-in's
        // call, which that change settles.
        let ended = SignOut { reason: ENDED_HERE.to_string(), epoch: tokens.epoch(), rejected: None, unsent: true };
        return Some(LinearError::SignedOut(ended));
    }
    let Some(failure) = tokens.failure_since(mark, server.auth_challenge().as_ref()) else {
        // The saved sign-in went (or is one Linear refused): the provider
        // sent nothing more, so no 401 says so.
        return tokens.retired().then(|| {
            let gone = SignOut { reason: linear_auth::REMOVED_ELSEWHERE.to_string(), epoch: tokens.epoch(), rejected: None, unsent: true };
            LinearError::SignedOut(gone)
        });
    };
    Some(match failure {
        Failure::SignedOut { reason, rejected } => {
            log::warn!("signed out of Linear: {reason}");
            LinearError::SignedOut(SignOut { reason, epoch: tokens.epoch(), rejected, unsent: true })
        }
        Failure::Call(why) => LinearError::Call(why),
    })
}

/// Why a call of a sign-in the app itself ended failed (never shown: an
/// earlier sign-in's failure is settled by what ended it).
const ENDED_HERE: &str = "the app signed out of it";

/// A connection to Linear's MCP server, with the tools it offers.
#[derive(Clone)]
pub(crate) struct LinearConn {
    caller: Arc<dyn ToolCaller>,
    tools: Vec<String>,
}

impl LinearConn {
    pub(crate) fn new(caller: Arc<dyn ToolCaller>, tools: Vec<String>) -> Self {
        LinearConn { caller, tools }
    }

    async fn call(&self, tool: Tool, args: Value) -> Result<CallResult, LinearError> {
        if !self.tools.iter().any(|t| t == tool.name()) {
            return Err(LinearError::MissingTool(tool.name()));
        }
        let result = self.caller.call(tool.name(), args).await?;
        if result.is_error {
            return Err(LinearError::Call(format!("Linear: {}", result.text.trim())));
        }
        Ok(result)
    }

    /// The tickets `tool` lists for `args`.
    async fn list(&self, tool: Tool, args: Value) -> Result<Vec<Ticket>, LinearError> {
        let r = self.call(tool, args).await?;
        linear::parse_tickets(r.structured.as_ref(), &r.text)
            .ok_or_else(|| LinearError::Call("Linear's answer wasn't a list of tickets.".to_string()))
    }

    /// The tickets with `label`, whatever their state, last changed first.
    pub(crate) async fn label_tickets(&self, label: &str) -> Result<Vec<Ticket>, LinearError> {
        self.list(Tool::ListIssues, linear::label_issues_args(label, LIST_LIMIT)).await
    }

    /// The tickets matching the text `query`, best match first.
    pub(crate) async fn find_tickets(&self, query: &str) -> Result<Vec<Ticket>, LinearError> {
        self.list(Tool::SearchEntities, linear::search_args(query)).await
    }

    /// Team `team`'s tickets (its key or name), last changed first; none
    /// when there is no such team.
    pub(crate) async fn team_tickets(&self, team: &str) -> Result<Vec<Ticket>, LinearError> {
        let r = self.call(Tool::ListTeams, linear::teams_args(team)).await?;
        let Some(id) = linear::parse_team_id(r.structured.as_ref(), &r.text, team) else {
            return Ok(Vec::new());
        };
        self.list(Tool::ListIssues, linear::team_issues_args(&id, LIST_LIMIT)).await
    }

    /// The ticket `identifier` in full; `None` when Linear answered with no
    /// ticket.
    pub(crate) async fn ticket(&self, identifier: &str) -> Result<Option<Ticket>, LinearError> {
        let r = self.call(Tool::RetrieveEntities, linear::ticket_args(identifier)).await?;
        Ok(linear::parse_ticket(r.structured.as_ref(), &r.text))
    }

    /// The tickets blocking ticket `identifier`, whatever their state.
    pub(crate) async fn relations(&self, identifier: &str) -> Result<Vec<linear::Linked>, LinearError> {
        let r = self.call(Tool::RetrieveEntities, linear::relations_args(identifier)).await?;
        Ok(linear::parse_blocked_by(r.structured.as_ref(), &r.text))
    }

    /// User `user_id`'s photo URL, when Linear has one on its own hosts.
    pub(crate) async fn avatar_url(&self, user_id: &str) -> Result<Option<String>, LinearError> {
        let r = self.call(Tool::RetrieveEntities, linear::avatar_args(user_id)).await?;
        Ok(linear::parse_avatar_url(r.structured.as_ref(), &r.text))
    }

    /// Those of `blocked_by` that still block: not completed, canceled or a
    /// duplicate. A blocker whose state Linear won't give is kept.
    pub(crate) async fn open_blockers(&self, blocked_by: &[linear::Linked]) -> Result<Vec<linear::Linked>, LinearError> {
        let mut open = Vec::new();
        for blocker in blocked_by {
            let still = match self.call(Tool::RetrieveEntities, linear::blocker_args(&blocker.identifier)).await {
                Ok(r) => linear::parse_ticket(r.structured.as_ref(), &r.text)
                    .is_none_or(|b| !linear::is_closed(b.state_type.as_deref())),
                Err(LinearError::Call(_)) => true,
                Err(e) => return Err(e),
            };
            if still {
                open.push(blocker.clone());
            }
        }
        Ok(open)
    }

    /// Post `body` as a comment on the ticket with Linear id `issue_id`.
    pub(crate) async fn comment(&self, issue_id: &str, body: &str) -> Result<(), LinearError> {
        self.call(Tool::PostComment, linear::comment_args(issue_id, body)).await.map(|_| ())
    }
}

/// [`ToolCaller`] over Linear's MCP server.
struct McpCaller {
    server: Arc<ContextServer>,
    tokens: Arc<LinearTokens>,
    /// What Linear answered the requests carrying each call.
    deliveries: Arc<Deliveries>,
}

impl ToolCaller for McpCaller {
    fn call(&self, name: &str, args: Value) -> BoxFuture<'static, Result<CallResult, LinearError>> {
        let server = self.server.clone();
        let tokens = self.tokens.clone();
        let deliveries = self.deliveries.clone();
        let params = CallToolParams { name: name.to_string(), arguments: Some(args), meta: None };
        Box::pin(async move {
            let client = server
                .client()
                .ok_or_else(|| LinearError::Call("The connection to Linear closed. Try again.".to_string()))?;
            let mark = tokens.mark();
            let watch = deliveries.watch(serde_json::to_value(&params).unwrap_or_default());
            let result = client.request::<requests::CallTool>(params).await;
            let delivery = deliveries.finish(watch);
            match result {
                Ok(response) => Ok(CallResult {
                    text: response.text_contents(),
                    structured: response.structured_content,
                    is_error: response.is_error.unwrap_or(false),
                }),
                Err(e) => Err(match sign_in_failure(&server, &tokens, mark) {
                    // Zed fails every call waiting on the connection when
                    // one gets a final 401: this one may have reached Linear.
                    Some(LinearError::SignedOut(out)) => {
                        LinearError::SignedOut(SignOut { unsent: delivery != Delivery::Unsure, ..out })
                    }
                    Some(other) => other,
                    None => LinearError::Call(format!("Couldn't reach Linear ({e:#}). Try again.")),
                }),
            }
        })
    }
}

/// `inner`, checking the saved sign-in before each call: one signed out
/// elsewhere sends nothing (its token may still be good, so no renewal
/// would notice), and another instance's newer one is used.
struct Guarded {
    inner: Arc<dyn ToolCaller>,
    tokens: Arc<LinearTokens>,
}

impl ToolCaller for Guarded {
    fn call(&self, name: &str, args: Value) -> BoxFuture<'static, Result<CallResult, LinearError>> {
        let (inner, tokens, name) = (self.inner.clone(), self.tokens.clone(), name.to_string());
        Box::pin(async move {
            match tokens.check_saved().await {
                SavedCheck::Gone => {
                    let gone = SignOut {
                        reason: linear_auth::REMOVED_ELSEWHERE.to_string(),
                        epoch: tokens.epoch(),
                        rejected: None,
                        unsent: true,
                    };
                    return Err(LinearError::SignedOut(gone));
                }
                // Not known to be the saved sign-in: nothing is sent.
                SavedCheck::Unverified(e) => return Err(LinearError::Call(linear_auth::unverified(&e))),
                SavedCheck::Same | SavedCheck::Adopted => {}
            }
            inner.call(&name, args).await
        })
    }
}

/// Which sign-in is current. Sign out, or a sign-in that stopped working,
/// ends it, so a token refresh begun under it is not saved afterwards.
#[derive(Clone, Default)]
pub(crate) struct SignInEpoch(Arc<std::sync::atomic::AtomicU64>);

impl SignInEpoch {
    pub(crate) fn current(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn is_current(&self, epoch: u64) -> bool {
        self.current() == epoch
    }

    pub(crate) fn end(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The saved sign-in: `Ok(None)` when there is none, `Err` when there is
/// one that can't be read or parsed (never taken for "signed out").
pub(crate) async fn load_session(cx: &AsyncApp) -> Result<Option<OAuthSession>, String> {
    let read = cx.update(|cx| cx.read_credentials(CREDENTIALS_URL));
    match read.await {
        Ok(None) => Ok(None),
        Ok(Some((_, bytes))) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("it doesn't read as a sign-in: {e}")),
        Err(e) => Err(format!("{e:#}")),
    }
}

pub(crate) async fn store_session(session: &OAuthSession, cx: &AsyncApp) -> anyhow::Result<()> {
    let json = serde_json::to_vec(session)?;
    cx.update(|cx| cx.write_credentials(CREDENTIALS_URL, CREDENTIALS_USER, &json)).await
}

pub(crate) async fn delete_session(cx: &AsyncApp) -> anyhow::Result<()> {
    cx.update(|cx| cx.delete_credentials(CREDENTIALS_URL)).await
}

/// The Keychain entry as a [`Vault`], for the steps run under the lock.
struct AppVault(AsyncApp);

impl Vault for AppVault {
    fn read(&self) -> LocalBoxFuture<'static, SavedRead> {
        let cx = self.0.clone();
        async move { load_session(&cx).await }.boxed_local()
    }

    fn write(&self, session: OAuthSession) -> LocalBoxFuture<'static, Result<(), String>> {
        let cx = self.0.clone();
        async move { store_session(&session, &cx).await.map_err(|e| format!("{e:#}")) }.boxed_local()
    }

    fn remove(&self) -> LocalBoxFuture<'static, Result<(), String>> {
        let cx = self.0.clone();
        async move { delete_session(&cx).await.map_err(|e| format!("{e:#}")) }.boxed_local()
    }
}

/// The lock every change to the saved sign-in and its record takes
/// ([`CredentialLock`]), waited for on the app's timer.
async fn lock_sign_in(data_dir: &Path, cx: &AsyncApp) -> Result<CredentialLock, String> {
    let executor = cx.background_executor().clone();
    CredentialLock::take(&linear_auth::lock_path(data_dir), |wait| executor.timer(wait)).await
}

fn server_url() -> url::Url {
    url::Url::parse(linear::SERVER).expect("a valid URL")
}

/// What [`KeychainStore`] asks the app to do with the saved sign-in.
enum StoreOp {
    Load(futures::channel::oneshot::Sender<SavedRead>),
    SaveIf(SessionKey, Box<OAuthSession>, futures::channel::oneshot::Sender<Saved>),
}

/// The Keychain as a [`SessionStore`]: reads and writes run on the app's
/// thread (the credential calls need it), asked over a channel from the
/// token provider, which runs anywhere.
struct KeychainStore {
    ops: futures::channel::mpsc::UnboundedSender<StoreOp>,
    /// For the renewal lock ([`linear_auth::renew_lock_path`]).
    data_dir: PathBuf,
    executor: gpui::BackgroundExecutor,
}

impl KeychainStore {
    /// A store for the sign-in `connected` of `epoch`: a renewal is saved
    /// only while that sign-in is current, under the lock in `data_dir`. A
    /// session `refusals` ended reads as none.
    fn new(epoch: SignInEpoch, connected: u64, refusals: Vec<linear_auth::Unrecorded>, data_dir: PathBuf, cx: &mut AsyncApp) -> Self {
        let (ops, mut rx) = futures::channel::mpsc::unbounded::<StoreOp>();
        let executor = cx.background_executor().clone();
        let lock_dir = data_dir.clone();
        cx.spawn(async move |cx| {
            while let Some(op) = rx.next().await {
                match op {
                    StoreOp::Load(reply) => {
                        // A refused session the Keychain kept is none: never
                        // sent or renewed again (one whose ending isn't
                        // recorded yet too). The record is read after the
                        // Keychain, so a refusal another instance recorded
                        // while the Keychain was read is seen.
                        let read = load_session(cx).await;
                        let record = linear_auth::read_record(&linear_auth::record_path(&data_dir));
                        let record = linear_auth::with_unrecorded(&record, &refusals, &read);
                        reply.send(linear_auth::usable(read, &record)).ok();
                    }
                    StoreOp::SaveIf(expected, session, reply) => {
                        let saved = match lock_sign_in(&data_dir, cx).await {
                            Err(e) => Saved::Failed(e),
                            Ok(_locked) => save_renewal(&AppVault(cx.clone()), &epoch, connected, &expected, *session).await,
                        };
                        reply.send(saved).ok();
                    }
                }
            }
        })
        .detach();
        KeychainStore { ops, data_dir: lock_dir, executor }
    }
}

/// Save a renewal of sign-in `connected` over `expected` (the caller holds
/// the lock): only while that sign-in is still the app's, and only over the
/// session it renewed, as read now ([`linear_auth::save_if_same`]). A
/// standing check that couldn't read the Keychain ends no sign-in, so a
/// renewal Linear already rotated is still saved here.
async fn save_renewal(
    vault: &dyn linear_auth::Vault,
    epoch: &SignInEpoch,
    connected: u64,
    expected: &SessionKey,
    session: OAuthSession,
) -> Saved {
    // Signed out (or in again) here since: not saved back.
    if !epoch.is_current(connected) {
        return Saved::Gone;
    }
    linear_auth::save_if_same(vault, expected, session).await
}

impl SessionStore for KeychainStore {
    fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
        let path = linear_auth::renew_lock_path(&self.data_dir);
        let executor = self.executor.clone();
        async move {
            let lock = CredentialLock::take(&path, |wait| executor.timer(wait)).await?;
            Ok(Box::new(lock) as RenewGuard)
        }
        .boxed()
    }

    fn load(&self) -> BoxFuture<'static, Result<Option<OAuthSession>, String>> {
        let (reply, answer) = futures::channel::oneshot::channel();
        let sent = self.ops.unbounded_send(StoreOp::Load(reply));
        async move {
            sent.map_err(|_| "the app is closing".to_string())?;
            answer.await.map_err(|_| "the app is closing".to_string())?
        }
        .boxed()
    }

    fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved> {
        let (reply, answer) = futures::channel::oneshot::channel();
        let sent = self.ops.unbounded_send(StoreOp::SaveIf(expected, Box::new(session), reply));
        async move {
            let closing = || Saved::Failed("the app is closing".to_string());
            if sent.is_err() {
                return closing();
            }
            answer.await.unwrap_or_else(|_| closing())
        }
        .boxed()
    }
}

/// The token provider a connect begun under sign-in `connected` uses:
/// `tokens`, the one kept for that sign-in, or one `make` builds from the
/// saved sign-in (`load`), unless `refused` says Linear refused it. Once
/// that sign-in ended (a **Sign out** began, or another sign-in), the
/// connect answers as the ended sign-in: checked before the Keychain is
/// read and again after each wait, so a connect queued before Sign out
/// never reads the old entry or builds a provider from it under the new
/// sign-in. The error carries the provider to keep, if any.
async fn connect_tokens<F: std::future::Future<Output = SavedRead>>(
    tokens: Option<Arc<LinearTokens>>,
    epoch: &SignInEpoch,
    connected: u64,
    load: impl FnOnce() -> F,
    refused: impl FnOnce(&OAuthSession) -> Option<SignOut>,
    make: impl FnOnce(OAuthSession) -> Arc<LinearTokens>,
) -> Result<Arc<LinearTokens>, (Option<Arc<LinearTokens>>, LinearError)> {
    let ended = || {
        let out = SignOut { reason: ENDED_HERE.to_string(), epoch: connected, rejected: None, unsent: true };
        (None, LinearError::SignedOut(out))
    };
    let gone = || SignOut { reason: linear_auth::REMOVED_ELSEWHERE.to_string(), epoch: connected, rejected: None, unsent: true };
    if !epoch.is_current(connected) {
        return Err(ended());
    }
    match tokens.filter(|t| t.epoch() == connected) {
        // Its token may still be good: checked before it is sent again.
        Some(tokens) => {
            let check = tokens.check_saved().await;
            if !epoch.is_current(connected) {
                return Err(ended());
            }
            match check {
                SavedCheck::Gone => Err((Some(tokens), LinearError::SignedOut(gone()))),
                // Kept for the next connect, which checks again.
                SavedCheck::Unverified(e) => Err((Some(tokens), LinearError::Call(linear_auth::unverified(&e)))),
                SavedCheck::Same | SavedCheck::Adopted => Ok(tokens),
            }
        }
        None => {
            let read = load().await;
            if !epoch.is_current(connected) {
                return Err(ended());
            }
            match read {
                Ok(Some(session)) => match refused(&session) {
                    // Linear refused it and the Keychain kept it: still
                    // ended, and never sent again.
                    Some(refused) => Err((None, LinearError::SignedOut(SignOut { epoch: connected, ..refused }))),
                    None => Ok(make(session)),
                },
                Ok(None) => Err((None, LinearError::SignedOut(gone()))),
                Err(e) => Err((None, LinearError::Call(format!("Couldn't read the Linear sign-in from the Keychain ({e})."))))
            }
        }
    }
}

/// Connect, for the sign-in `connected` of `epoch` (the one current when
/// the connect was asked for), with the sign-in's token provider `tokens`
/// (made from the saved sign-in when there is none for it yet). Returns the
/// provider it used, to be kept for the next connect, with the connection
/// or why there is none: [`LinearError::SignedOut`] when there is no saved
/// sign-in, Linear ended it, or that sign-in ended before the connect ran.
/// `refusals` are endings this app found that may not be recorded yet
/// ([`linear_auth::Unrecorded`]): a session they ended counts as refused.
///
/// A provider made here belongs to sign-in `connected`: it sends nothing
/// once that ends, and says each ending it finds to `endings`.
pub(crate) async fn connect(
    tokens: Option<Arc<LinearTokens>>,
    epoch: SignInEpoch,
    connected: u64,
    refusals: Vec<linear_auth::Unrecorded>,
    data_dir: PathBuf,
    endings: futures::channel::mpsc::UnboundedSender<Ending>,
    cx: &mut AsyncApp,
) -> (Option<Arc<LinearTokens>>, Result<LinearConn, LinearError>) {
    let http = crate::linear_http::linear_http_client();
    let record = || linear_auth::read_record(&linear_auth::record_path(&data_dir));
    let load_cx = cx.clone();
    let make_cx = cx.clone();
    let tokens = connect_tokens(
        tokens,
        &epoch,
        connected,
        || async move { load_session(&load_cx).await },
        |session| {
            let saved = Ok(Some(session.clone()));
            refused_ending(&linear_auth::with_unrecorded(&record(), &refusals, &saved), session)
        },
        |session| {
            let mut make_cx = make_cx;
            let store = Arc::new(KeychainStore::new(epoch.clone(), connected, refusals.clone(), data_dir.clone(), &mut make_cx));
            let executor = make_cx.background_executor().clone();
            let sleep: linear_auth::Sleep = Arc::new(move |wait| executor.timer(wait).boxed());
            let live = epoch.clone();
            Arc::new(
                LinearTokens::new(session, http.clone(), store, connected, sleep)
                    .with_live(Arc::new(move || live.is_current(connected)))
                    .reporting_to(endings),
            )
        },
    )
    .await;
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err((kept, e)) => return (kept, Err(e)),
    };
    // The transport's requests tell the provider which token each 401
    // refused, and each call whether Linear took it.
    let deliveries = Arc::new(Deliveries::default());
    let watched: Arc<dyn http_client::HttpClient> = Arc::new(Watched::new(http, tokens.clone(), deliveries.clone()));
    // Renewals and sends run on their own tasks: a call timing out, or its
    // connection dropped, never stops one halfway.
    let executor = cx.background_executor().clone();
    let spawn: linear_auth::Spawn = Arc::new(move |renewal| executor.spawn(renewal).detach());
    let transport = HttpTransport::new_with_token_provider(
        watched,
        linear::SERVER.to_string(),
        Default::default(),
        cx.background_executor().clone(),
        Some(Arc::new(Detached::new(tokens.clone(), spawn.clone()))),
    );
    // Gives up on a 401: said whether or not a call still waits.
    let transport = Reporting::new(Arc::new(transport), tokens.clone(), spawn);
    let server = Arc::new(ContextServer::new_with_timeout(
        ContextServerId("linear".into()),
        Arc::new(transport),
        Some(CALL_TIMEOUT),
    ));
    let mark = tokens.mark();
    if let Err(e) = server.start(cx).await {
        let failed = sign_in_failure(&server, &tokens, mark)
            .unwrap_or_else(|| LinearError::Call(format!("Couldn't reach Linear ({e:#}). Try again.")));
        return (Some(tokens), Err(failed));
    }
    let Some(client) = server.client() else {
        return (Some(tokens), Err(LinearError::Call("The connection to Linear closed. Try again.".to_string())));
    };
    let listed = all_tools(|cursor| {
        let mark = tokens.mark();
        let (client, server, tokens) = (&client, &server, &tokens);
        async move {
            client.request::<ListToolsPage>(ListToolsPageParams { cursor }).await.map_err(|e| {
                sign_in_failure(server, tokens, mark)
                    .unwrap_or_else(|| LinearError::Call(format!("Couldn't list Linear's tools ({e:#}). Try again.")))
            })
        }
    })
    .await;
    let result = listed.map(|tools| {
        let mcp = Arc::new(McpCaller { server, tokens: tokens.clone(), deliveries });
        LinearConn::new(Arc::new(Guarded { inner: mcp, tokens: tokens.clone() }), tools)
    });
    (Some(tokens), result)
}

/// The ending `record` keeps for `session`, when Linear refused it and the
/// Keychain kept it (its sign-in, `epoch`, is the caller's to fill in).
fn refused_ending(record: &linear_auth::SignInRecord, session: &OAuthSession) -> Option<SignOut> {
    let key = SessionKey::of(session);
    if !linear_auth::still_refused(record, &key) {
        return None;
    }
    let reason = record.ended.as_ref().map(|e| e.reason.clone()).unwrap_or_default();
    Some(SignOut { reason, epoch: 0, rejected: Some(Refused::of(key)), unsent: true })
}

/// The dynamic client registration this app sends: Zed's, named
/// openOrchestra (Zed's own names Zed), so Linear's consent page and its
/// list of authorized apps say which app this is.
fn registration_body(redirect_uri: &str, server_grant_types: Option<&[String]>, scopes: &[String]) -> Value {
    let mut body = oauth::dcr_registration_body(redirect_uri, server_grant_types, scopes);
    body["client_name"] = Value::String("openOrchestra".to_string());
    body
}

/// Register openOrchestra with Linear's authorization server, by dynamic
/// client registration at the endpoint it names (on linear.app). Never by
/// Zed's client metadata document, which would sign in as Zed.
async fn register(
    http: &Arc<dyn http_client::HttpClient>,
    discovery: &oauth::OAuthDiscovery,
    redirect_uri: &str,
) -> anyhow::Result<oauth::OAuthClientRegistration> {
    use futures::AsyncReadExt as _;
    let meta = &discovery.auth_server_metadata;
    let Some(endpoint) = &meta.registration_endpoint else {
        anyhow::bail!("Linear offers no way for openOrchestra to register");
    };
    let body = registration_body(redirect_uri, meta.grant_types_supported.as_deref(), &discovery.scopes);
    let request = http_client::Request::builder()
        .method(http_client::http::Method::POST)
        .uri(endpoint.as_str())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(http_client::AsyncBody::from(serde_json::to_vec(&body)?))?;
    let mut response = http.send(request).await?;
    let mut text = String::new();
    response.body_mut().read_to_string(&mut text).await?;
    if !response.status().is_success() {
        anyhow::bail!("Linear refused the registration ({}): {text}", response.status());
    }
    #[derive(serde::Deserialize)]
    struct Registered {
        client_id: String,
        client_secret: Option<String>,
    }
    let registered: Registered = serde_json::from_str(&text)?;
    Ok(oauth::OAuthClientRegistration {
        client_id: registered.client_id,
        client_secret: registered.client_secret,
    })
}

/// Sign in to Linear's MCP server in the browser (OAuth 2.1: dynamic client
/// registration, PKCE, a loopback callback) and save the session, with the
/// record that says so, under the lock in `data_dir`. Every address Linear
/// names for it must be on `linear.app`. Signed in, with why the record
/// couldn't be written if it couldn't: the standing check writes it next
/// time ([`linear_auth::standing`]), and until then a lost sign-in can't be
/// told from one never made.
pub(crate) async fn sign_in(data_dir: &Path, cx: &mut AsyncApp) -> anyhow::Result<Option<String>> {
    use anyhow::Context as _;
    let http = crate::linear_http::linear_http_client();
    let url = server_url();
    // Unsigned, the server answers 401 with where to sign in.
    let probe = ContextServer::http(
        ContextServerId("linear-sign-in".into()),
        &url,
        Default::default(),
        http.clone(),
        cx.background_executor().clone(),
        Some(CALL_TIMEOUT),
    )?;
    let started = probe.start(cx).await;
    let challenge = probe.auth_challenge();
    let _ = probe.stop();
    let challenge = match (started, challenge) {
        (_, Some(challenge)) => challenge,
        (Ok(()), None) => anyhow::bail!("Linear's MCP server didn't ask to sign in"),
        (Err(e), None) => return Err(e.context("could not reach Linear's MCP server")),
    };
    // Each call to Linear has its own limit; only the browser gets minutes.
    let step = |cx: &AsyncApp| cx.background_executor().timer(CALL_TIMEOUT);
    let discovery = before(
        async { oauth::discover(&http, &url, &challenge).await.context("Linear's sign-in could not be found") },
        step(cx),
        "Linear's sign-in could not be found within 30 seconds",
    )
    .await?;
    let authorize = &discovery.auth_server_metadata.authorization_endpoint;
    if !linear::host_allowed(authorize.scheme(), authorize.host_str().unwrap_or("")) {
        anyhow::bail!("Linear named a sign-in page off linear.app ({authorize}); not opened");
    }
    let resource = oauth::canonical_server_uri(&discovery.resource_metadata.resource);
    let pkce = oauth::generate_pkce_challenge();
    // The state is another PKCE verifier: random, and only this flow knows it.
    let state = oauth::generate_pkce_challenge().verifier;
    let (redirect_uri, callback) = oauth::start_callback_server().context("could not listen for Linear's answer")?;
    let registration = before(
        async { register(&http, &discovery, &redirect_uri).await.context("Linear did not register openOrchestra") },
        step(cx),
        "Linear did not register openOrchestra within 30 seconds",
    )
    .await?;
    let auth_url = oauth::build_authorization_url(
        &discovery.auth_server_metadata,
        &registration.client_id,
        &redirect_uri,
        &discovery.scopes,
        &resource,
        &pkce,
        &state,
    );
    cx.update(|cx| cx.open_url(auth_url.as_str()));
    let deadline = cx.background_executor().timer(SIGN_IN_WAIT);
    let callback = before(
        async { callback.await.context("Linear's answer could not be read") },
        deadline,
        "the Linear sign-in page wasn't finished within 5 minutes; try again",
    )
    .await?;
    if callback.state != state {
        anyhow::bail!("Linear's answer was not for this sign-in");
    }
    let tokens = before(
        async {
            oauth::exchange_code(
                &http,
                &discovery.auth_server_metadata,
                &callback.code,
                &registration.client_id,
                &redirect_uri,
                &pkce.verifier,
                &resource,
                registration.client_secret.as_deref(),
            )
            .await
            .context("Linear did not complete the sign-in")
        },
        step(cx),
        "Linear did not complete the sign-in within 30 seconds",
    )
    .await?;
    let session = OAuthSession {
        token_endpoint: discovery.auth_server_metadata.token_endpoint.clone(),
        resource: discovery.resource_metadata.resource.clone(),
        client_registration: registration,
        tokens,
    };
    let _locked = lock_sign_in(data_dir, cx).await.map_err(anyhow::Error::msg).context("could not save the Linear sign-in")?;
    store_session(&session, cx).await.context("could not save the Linear sign-in")?;
    let recorded = linear_auth::write_record(&linear_auth::record_path(data_dir), &linear_auth::SignInRecord::signed_in());
    Ok(recorded.err())
}

/// The app's Linear state: whether it is signed in (unknown until read),
/// whether a sign-in is under way, and New Task's picker.
#[derive(Default)]
pub(crate) struct LinearState {
    pub(crate) signed_in: Option<bool>,
    pub(crate) signing_in: bool,
    /// How the last sign-in ended, while the user hasn't signed in again
    /// (from `linear-sign-in.json`): New Task and Settings warn with it.
    pub(crate) ended: Option<linear_auth::Ended>,
    /// The saved sign-in exists but can't be read: why.
    pub(crate) unreadable: Option<String>,
    /// An ending the standing check showed but couldn't write
    /// ([`linear_auth::Unwritten`]).
    unwritten: Option<linear_auth::Unwritten>,
    /// How many standing checks found the saved sign-in unreadable: a
    /// search or pick notes it as it starts, so its answer clears only a
    /// failure from before it began ([`Self::verified`]).
    read_failures: u64,
    /// The open connection, kept between the picker's calls.
    conn: Option<LinearConn>,
    /// The connect under way, shared by every call that needs it, so only
    /// one connection is opened at a time.
    connecting: Option<Shared<gpui::Task<Result<LinearConn, LinearError>>>>,
    /// The current sign-in's token provider, shared by its connections.
    tokens: Option<Arc<LinearTokens>>,
    /// The picker's last results, and why there are none.
    pub(crate) results: Vec<Ticket>,
    pub(crate) note: Option<String>,
    /// `note` only says the search found nothing: GitHub's rows make it moot.
    pub(crate) none_found: bool,
    /// Label colors (`0xRRGGBB` by name), as the tickets found so far gave
    /// them; a label missing here is drawn without its color.
    pub(crate) label_colors: std::collections::HashMap<String, u32>,
    /// Open blockers by ticket identifier, filled in after each search
    /// ([`HarnessWorkspace::linear_enrich`]); a ticket missing here is not
    /// looked up yet.
    pub(crate) blockers: std::collections::HashMap<String, Vec<linear::Linked>>,
    /// Assignee photos by Linear user id: `None` once looked up without one,
    /// so the initials stay.
    pub(crate) avatars: std::collections::HashMap<String, Option<Arc<gpui::Image>>>,
    /// The row ↑/↓ moves to and Enter picks, counting these results and
    /// then GitHub's ([`row_at`]).
    pub(crate) highlight: usize,
    /// The result list's scroll, kept so ↑/↓ can bring a row into view.
    pub(crate) list_scroll: gpui::ScrollHandle,
    /// A search or pick is under way.
    pub(crate) loading: bool,
    /// The latest search or pick: an answer to an older one is dropped.
    seq: u64,
    /// Comments due on runs' tickets, posted on the next factory tick.
    pending: Vec<(String, linear::Event)>,
    /// Comments a sign-in failure stopped, waiting for the cleanups under
    /// way (`cleanups`) to say whether the sign-in is fine
    /// ([`HarnessWorkspace::linear_signed_out`]).
    held: Vec<Resend>,
    cleanups: u32,
    /// The current sign-in ([`SignInEpoch`]).
    epoch: SignInEpoch,
    /// Where the token providers say an ending they found
    /// ([`HarnessWorkspace::linear_endings`]).
    endings: Option<futures::channel::mpsc::UnboundedSender<Ending>>,
    /// **Sign out**s under way. Until they finish no connection is opened:
    /// the entry may still be there to read, and a provider made from it
    /// would belong to the new sign-in. Nor while a cleanup is under way
    /// (`cleanups`): the refused entry may still be saved.
    signing_out: u32,
    /// The sign-in the last **Sign out** or ending stopped: what a call
    /// asked for meanwhile answers as.
    stopped: u64,
    /// Endings found that may not be recorded yet (a cleanup waiting for
    /// the lock, or one that gave up on it): a saved session they ended
    /// counts as refused, by the standing check, a connect and its store,
    /// until a step holding the lock records it ([`linear_auth::Unrecorded`]).
    refusals: Vec<linear_auth::Unrecorded>,
}

impl LinearState {
    /// Drop the connection and the provider: the sign-in they belong to
    /// ended (call after [`SignInEpoch::end`]).
    fn drop_sign_in(&mut self) {
        self.conn = None;
        self.connecting = None;
        self.tokens = None;
    }

    /// **Sign out** began: no refresh begun before it is saved after it, no
    /// call reuses the old connection or opens a new one until it finishes
    /// ([`Self::finish_sign_out`]), and a comment the old sign-in stopped
    /// meanwhile is not sent again ([`comment_fate`]) while the entry is
    /// still being removed.
    /// A sign-in just made here: nothing of an earlier one carries over,
    /// even when its record couldn't be written.
    fn signed_in_anew(&mut self) {
        // Connections of an earlier sign-in end with it.
        self.epoch.end();
        self.drop_sign_in();
        // The new sign-in may be another workspace.
        self.label_colors.clear();
        self.avatars.clear();
        self.signed_in = Some(true);
        self.ended = None;
        self.unreadable = None;
        // The new session is no earlier ending's, and its loss (if it goes)
        // is its own: announced and dated anew.
        self.refusals.clear();
        self.unwritten = None;
    }

    fn begin_sign_out(&mut self) {
        self.stopped = self.epoch.current();
        self.signing_out += 1;
        self.epoch.end();
        self.drop_sign_in();
        self.signed_in = Some(false);
    }

    /// A **Sign out** finished, removing the entry or not: connections may
    /// open again once none is under way.
    fn finish_sign_out(&mut self) {
        self.signing_out = self.signing_out.saturating_sub(1);
    }

    /// The connection a call uses: the kept one, else the connect under
    /// way, else a new one (`connect`). None while a **Sign out** or a
    /// cleanup is under way: the call answers as the sign-in that ended, so
    /// nothing reaches Linear, and a factory comment is settled without
    /// being sent (after Sign out) or held for the cleanup to settle.
    fn conn_or(
        &mut self,
        connect: impl FnOnce() -> Shared<gpui::Task<Result<LinearConn, LinearError>>>,
    ) -> Shared<gpui::Task<Result<LinearConn, LinearError>>> {
        if self.signing_out > 0 || self.cleanups > 0 {
            let ended = SignOut { reason: ENDED_HERE.to_string(), epoch: self.stopped, rejected: None, unsent: true };
            return gpui::Task::ready(Err(LinearError::SignedOut(ended))).shared();
        }
        if let Some(conn) = self.conn.clone() {
            return gpui::Task::ready(Ok(conn)).shared();
        }
        if let Some(connecting) = self.connecting.clone().filter(|c| c.peek().is_none()) {
            return connecting;
        }
        let connecting = connect();
        self.connecting = Some(connecting.clone());
        connecting
    }

    /// A sign-in failure ended the current sign-in: its connection and
    /// provider go, and the picker's rows and note with them (the warning
    /// line says it once the cleanup records why, never when the user
    /// signed out on purpose).
    fn end_sign_in(&mut self) {
        self.stopped = self.epoch.current();
        self.epoch.end();
        self.drop_sign_in();
        self.signed_in = Some(false);
        self.results.clear();
        self.highlight = 0;
        self.note = None;
        self.none_found = false;
    }

    /// A picker call failed with `e`: the note it leaves, and the sign-out
    /// to handle when it ended the current sign-in. An ending is never put
    /// in the note: the warning line says it, once the cleanup finds one.
    fn failed(&mut self, e: LinearError) -> Option<SignOut> {
        self.conn = None;
        self.none_found = false;
        let (note, out) = match e {
            LinearError::SignedOut(out) if self.epoch.is_current(out.epoch) => (None, Some(out)),
            // An earlier sign-in's call: "try again" only while signed in.
            LinearError::SignedOut(_) if self.signed_in == Some(true) => {
                (Some("Couldn't reach Linear. Try again.".to_string()), None)
            }
            LinearError::SignedOut(_) => (None, None),
            e => (Some(e.to_string()), None),
        };
        self.note = note;
        out
    }

    /// The warning New Task and Settings show while the sign-in is gone, or
    /// while the saved one can't be read (signed in or not).
    pub(crate) fn warning(&self) -> Option<String> {
        if let Some(e) = &self.unreadable {
            return Some(format!("Couldn't read the Linear sign-in from the Keychain ({e})."));
        }
        if self.signed_in == Some(true) {
            return None;
        }
        self.ended.as_ref().map(|ended| format!("Signed out of Linear ({}).", ended.reason))
    }

    /// Where the sign-in stands now (the standing check's `standing`): the
    /// toast to raise, if any, and whether New Task should search again
    /// (signed in since it last did).
    ///
    /// An entry that can't be read while signed in keeps the sign-in: its
    /// provider, its connection and a renewal under way (which may have had
    /// Linear rotate the refresh token already, and must still be saved).
    /// The warning says the read failed. Only an entry found gone or
    /// refused ends the sign-in.
    fn apply_standing(&mut self, standing: linear_auth::Standing) -> (Option<String>, bool) {
        use linear_auth::Standing;
        let was = self.signed_in;
        let kept = was == Some(true) && matches!(standing, Standing::Unreadable(_));
        let signed_in = standing == Standing::SignedIn || kept;
        if was == Some(true) && !signed_in {
            // The entry went while signed in: its refreshes aren't saved, and
            // the search New Task just began is dropped (it would only find
            // the same thing out again).
            self.epoch.end();
            self.drop_sign_in();
            self.cancel();
            self.note = None;
            self.results.clear();
            self.highlight = 0;
        }
        self.signed_in = Some(signed_in);
        let mut toast = None;
        match standing {
            Standing::SignedIn | Standing::SignedOut => {
                self.ended = None;
                self.unreadable = None;
            }
            Standing::Gone { ended, toast: say } => {
                if say {
                    log::warn!("signed out of Linear: {}", ended.reason);
                    toast = Some(linear_auth::ended_toast(&ended.reason, None));
                }
                self.ended = Some(ended);
                self.unreadable = None;
            }
            Standing::Unreadable(e) => {
                self.read_failures += 1;
                if self.unreadable.as_ref() != Some(&e) {
                    log::warn!("couldn't read the Linear sign-in from the Keychain: {e}");
                    toast = Some(format!("Couldn't read the Linear sign-in from the Keychain ({e})."));
                }
                self.unreadable = Some(e);
            }
        }
        (toast, was != Some(true) && signed_in)
    }

    /// A search or pick of the current sign-in got Linear's answer. Its
    /// requests went out only after reading the saved sign-in and finding it
    /// the one in use ([`SavedCheck`]), so an earlier failed read's warning
    /// is moot. This and the standing check are what refresh `unreadable`;
    /// an earlier sign-in's answer never gets here (its search or pick was
    /// dropped). `reads` is [`Self::read_failures`] as the search or pick
    /// began: a failed read since (while it waited for Linear) is newer than
    /// the read its requests made, so its warning stays. Nothing else
    /// changes.
    fn verified(&mut self, reads: u64) {
        if self.signed_in == Some(true) && self.read_failures == reads {
            self.unreadable = None;
        }
    }

    /// A cleanup found another sign-in saved (another instance's) and the
    /// next call uses it: signed in, with no warning from before (an
    /// earlier failed read included).
    fn adopted(&mut self) {
        self.signed_in = Some(true);
        self.note = None;
        self.ended = None;
        self.unreadable = None;
    }

    /// Show an ending a cleanup recorded (`ended`, `toast` when it is said
    /// now; [`linear_auth::record_ending`]): the note to raise, with what it
    /// cost (`also`). No ending means the user signed out on purpose (here
    /// or in another instance) or never signed in: any warning shown from
    /// before goes, and only what it cost is said.
    fn show_ending(&mut self, ended: Option<linear_auth::Ended>, toast: bool, also: Option<&str>) -> Option<String> {
        let cost = also.map(|also| format!("Not signed in to Linear: {also}"));
        match ended {
            Some(ended) => {
                // Said already: only what it cost now.
                let note = if toast { Some(linear_auth::ended_toast(&ended.reason, also)) } else { cost };
                // Read whole under the lock: an earlier failed read is moot.
                self.ended = Some(ended);
                self.unreadable = None;
                note
            }
            None => {
                self.ended = None;
                self.unreadable = None;
                cost
            }
        }
    }

    /// A GitHub issue was picked: drop the search or pick in flight, so its
    /// late answer can't replace that pick, and stop its spinner.
    pub(crate) fn cancel(&mut self) {
        self.seq += 1;
        self.loading = false;
    }
}

/// Mark `event` posted in `posted`: `true` the first time, so it is posted;
/// `false` once it was, so it never is again.
pub(crate) fn take_event(posted: &mut Vec<String>, event: &linear::Event) -> bool {
    let key = event.key();
    if posted.contains(&key) {
        return false;
    }
    posted.push(key);
    true
}

/// How long the picker waits after a keystroke before it searches.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// What the picker's query asks for: the factory label's tickets when it is
/// empty. Otherwise, each ticket once, in this order: for a ticket number
/// (`MIN-5`, `min 5`) that ticket and the team's tickets whose number starts
/// with it; for a team key (`MIN`, `MIN-`) the team's tickets; then the text
/// search (which also finds a bare number, `5`).
async fn search(conn: &LinearConn, label: &str, query: &str) -> Result<Vec<Ticket>, LinearError> {
    if query.is_empty() {
        return conn.label_tickets(label).await;
    }
    let mut found = Vec::new();
    if let Some(identifier) = linear::as_identifier(query) {
        match conn.ticket(&identifier).await {
            Ok(ticket) => found.extend(ticket),
            // No such ticket, or not yet: the number is still being typed.
            Err(LinearError::Call(_)) => {}
            Err(e) => return Err(e),
        }
        let team = identifier.split_once('-').map_or(identifier.as_str(), |(team, _)| team);
        let started = conn.team_tickets(team).await?.into_iter();
        found.extend(started.filter(|t| t.identifier.to_ascii_uppercase().starts_with(&identifier)));
    } else if let Some(team) = linear::team_key(query) {
        found.extend(conn.team_tickets(team).await?);
    }
    found.extend(conn.find_tickets(query).await?);
    let mut seen = std::collections::HashSet::new();
    found.retain(|t| seen.insert(t.identifier.clone()));
    Ok(found)
}

/// What New Task's Ticket section draws below the Linear sign-in warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TicketBody {
    /// The picked ticket or issue with its ✕: it goes with the task on
    /// submit, so it stays in view however its source changed.
    Picked,
    /// The search box and what it found.
    Search,
    /// Only the warning: no source is ready.
    Warning,
}

/// What New Task's Ticket section draws (`None`: no section), with a ticket
/// source ready (`sources`), a Linear warning to say (`warning`) and a
/// ticket or issue picked (`picked`).
pub(crate) fn ticket_body(sources: bool, warning: bool, picked: bool) -> Option<TicketBody> {
    if picked {
        Some(TicketBody::Picked)
    } else if sources {
        Some(TicketBody::Search)
    } else if warning {
        Some(TicketBody::Warning)
    } else {
        None
    }
}

/// The most bytes an avatar may take.
const AVATAR_MAX_BYTES: u64 = 1024 * 1024;

/// The image format of an avatar: its `Content-Type`, else its first bytes.
pub(crate) fn image_format(content_type: Option<&str>, bytes: &[u8]) -> Option<gpui::ImageFormat> {
    let mime = content_type.map(|c| c.split(';').next().unwrap_or(c).trim());
    if let Some(format) = mime.and_then(gpui::ImageFormat::from_mime_type) {
        return Some(format);
    }
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(gpui::ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(gpui::ImageFormat::Jpeg),
        [b'G', b'I', b'F', b'8', ..] => Some(gpui::ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(gpui::ImageFormat::Webp),
        _ => None,
    }
}

/// Download the avatar at `url` through the Linear-only client: `None`
/// when it can't be had (another host, a redirect, too big, not an image).
async fn fetch_avatar(url: String) -> Option<Arc<gpui::Image>> {
    use futures::AsyncReadExt as _;
    let response = crate::linear_http::linear_http_client()
        .get(&url, http_client::AsyncBody::empty(), false)
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(http_client::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut bytes = Vec::new();
    response.into_body().take(AVATAR_MAX_BYTES + 1).read_to_end(&mut bytes).await.ok()?;
    if bytes.len() as u64 > AVATAR_MAX_BYTES {
        return None;
    }
    let format = image_format(content_type.as_deref(), &bytes)?;
    Some(Arc::new(gpui::Image::from_bytes(format, bytes)))
}

/// What the picker lists for `query`'s `found` tickets: for the factory
/// label (an empty query) only the open ones, since done work isn't picked
/// up again; a search shows every state, each with its status.
pub(crate) fn picker_results(query: &str, found: Vec<Ticket>) -> Vec<Ticket> {
    if query.is_empty() {
        found.into_iter().filter(|t| !linear::is_closed(t.state_type.as_deref())).collect()
    } else {
        found
    }
}

/// One of the picker's rows: Linear's results are listed first, then
/// GitHub's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Linear(usize),
    GitHub(usize),
}

/// The row at index `i` of the picker, with `linear_len` Linear results above
/// GitHub's.
pub(crate) fn row_at(linear_len: usize, i: usize) -> Row {
    if i < linear_len {
        Row::Linear(i)
    } else {
        Row::GitHub(i - linear_len)
    }
}

/// What Enter in the ticket box does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TicketEnter {
    /// A search or pick is under way: nothing, not even the form's submit.
    Wait,
    Pick(Row),
    /// No row there: Enter does what it does elsewhere in the dialog.
    Pass,
}

/// Enter in the ticket box, with `linear_len` and `github_len` rows listed
/// and `highlight` on one. While `loading` the rows may be the previous
/// query's (a search answers after its debounce), so none is picked.
pub(crate) fn ticket_enter(loading: bool, linear_len: usize, github_len: usize, highlight: usize) -> TicketEnter {
    if loading {
        return TicketEnter::Wait;
    }
    match row_at(linear_len, highlight) {
        Row::GitHub(i) if i >= github_len => TicketEnter::Pass,
        row => TicketEnter::Pick(row),
    }
}

/// The highlight after ↑ (`down` false) or ↓ among `len` results: it stops
/// at either end.
pub(crate) fn step_highlight(current: usize, len: usize, down: bool) -> usize {
    match (down, len) {
        (_, 0) => 0,
        (true, _) => (current + 1).min(len - 1),
        (false, _) => current.saturating_sub(1),
    }
}


impl super::HarnessWorkspace {
    /// The connection to use ([`LinearState::conn_or`]): none while a
    /// **Sign out** is under way. A connect keeps its connection and
    /// provider for the sign-in it began under.
    fn linear_conn(&mut self, cx: &mut gpui::Context<Self>) -> Shared<gpui::Task<Result<LinearConn, LinearError>>> {
        let epoch = self.linear.epoch.clone();
        let connected = epoch.current();
        let tokens = self.linear.tokens.clone();
        let refusals = self.linear.refusals.clone();
        let data_dir = self.data_dir.clone();
        let endings = self.linear_endings(cx);
        self.linear.conn_or(|| {
            cx.spawn(async move |ws, cx| {
                // For the sign-in current now, not when the task first runs.
                let (tokens, result) = connect(tokens, epoch, connected, refusals, data_dir, endings, cx).await;
                ws.update(cx, |ws, _| {
                    if ws.linear.epoch.is_current(connected) {
                        if tokens.is_some() {
                            ws.linear.tokens = tokens;
                        }
                        if let Ok(conn) = &result {
                            ws.linear.conn = Some(conn.clone());
                        }
                    }
                })
                .ok();
                result
            })
            .shared()
        })
    }

    /// Where the token providers say an ending they found, whether or not a
    /// call still waits for it (one that timed out, or a connection
    /// dropped meanwhile): handled as a call's sign-out would be, once per
    /// sign-in ([`Self::linear_signed_out`]).
    fn linear_endings(&mut self, cx: &mut gpui::Context<Self>) -> futures::channel::mpsc::UnboundedSender<Ending> {
        if let Some(endings) = &self.linear.endings {
            return endings.clone();
        }
        let (endings, mut found) = futures::channel::mpsc::unbounded::<Ending>();
        cx.spawn(async move |ws, cx| {
            while let Some(ending) = found.next().await {
                let out = SignOut { reason: ending.reason, epoch: ending.epoch, rejected: ending.rejected, unsent: true };
                let handled = ws.update(cx, |ws, cx| {
                    ws.linear_signed_out(out, None, cx);
                    cx.notify();
                });
                if handled.is_err() {
                    return;
                }
            }
        })
        .detach();
        self.linear.endings = Some(endings.clone());
        endings
    }

    /// Where the Linear sign-in stands (no call to Linear): at launch, and
    /// each time New Task opens. A sign-in that is gone, however it went,
    /// is said once in a toast and stays as a warning in New Task and
    /// Settings ([`linear_auth::standing`]).
    pub(crate) fn linear_check_signed_in(&mut self, cx: &mut gpui::Context<Self>) {
        // A cleanup under way says where the sign-in stands when it ends;
        // until then its refused entry may still be saved.
        if self.linear.cleanups > 0 {
            return;
        }
        let checked = self.linear.epoch.current();
        let refusals = self.linear.refusals.clone();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |ws, cx| {
            // Under the lock, so a sign-out or sign-in elsewhere is seen
            // whole: never its record without its Keychain change.
            let _locked = match lock_sign_in(&data_dir, cx).await {
                Ok(locked) => locked,
                Err(e) => return log::warn!("didn't check the Linear sign-in ({e})"),
            };
            // An ending found but not recorded yet (its cleanup gave up on
            // the lock): recorded now, while its session is still saved, and
            // the session Linear refused, which the Keychain didn't let go,
            // removed if it can be.
            let path = linear_auth::record_path(&data_dir);
            let (saved, settled) = linear_auth::settle_pending(&AppVault(cx.clone()), &path, &refusals).await;
            ws.update(cx, |ws, cx| {
                // Recorded, removed, or not that session: let go. Otherwise
                // kept, so the refused session still counts as refused.
                if settled {
                    ws.linear.refusals.retain(|r| !refusals.contains(r));
                }
                // Signed in or out since, or a cleanup began: this read is
                // stale.
                if !ws.linear.epoch.is_current(checked) || ws.linear.signing_in || ws.linear.cleanups > 0 {
                    return;
                }
                ws.linear_apply_standing(&saved, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Show where the sign-in stands, from the saved sign-in as read
    /// (`saved`) and the record, with the endings still only in memory
    /// ([`linear_auth::Unrecorded`]) merged in.
    fn linear_apply_standing(&mut self, saved: &linear_auth::SavedRead, cx: &mut gpui::Context<Self>) {
        let path = linear_auth::record_path(&self.data_dir);
        let keychain = linear_auth::Keychain::of(saved);
        let stamp = linear_auth::record_stamp(&path);
        let disk = linear_auth::read_record(&path);
        // An ending shown before whose record couldn't be written, while the
        // record is unchanged since: kept, so it isn't announced again, and
        // written again now.
        let kept = linear_auth::with_unwritten(&disk, self.linear.unwritten.as_ref(), stamp, &keychain);
        let record = linear_auth::with_unrecorded(&kept, &self.linear.refusals, saved);
        let (standing, write) = linear_auth::standing(&record, &keychain, &linear_auth::now_rfc3339());
        // A Gone ending whose write failed is kept for the next check (and
        // one kept before, across a check that couldn't read the Keychain).
        let failed = write
            .or_else(|| (kept != disk).then(|| record.clone()))
            .filter(|record| linear_auth::write_record(&path, record).is_err())
            .and_then(|record| record.ended)
            .and_then(|ended| Some(linear_auth::Unwritten { ended, stamp: linear_auth::record_stamp(&path)? }));
        self.linear.unwritten = linear_auth::keep_unwritten(self.linear.unwritten.take(), &standing, failed);
        let (toast, search) = self.linear.apply_standing(standing);
        if let Some(toast) = toast {
            self.raise_linear_toast(toast);
        }
        // Signed in since New Task opened: its search skipped Linear.
        if search && self.new_task.is_some() {
            self.linear_search(cx);
        }
    }

    /// A toast about the Linear sign-in, kept beside a failure already
    /// showing (at launch, a broken workflow file's).
    fn raise_linear_toast(&mut self, toast: String) {
        if self.note_failed && !self.note.is_empty() && !self.note.contains(&toast) {
            let both = format!("{} {toast}", self.note);
            self.set_error_note(both);
        } else {
            self.set_error_note(toast);
        }
    }

    /// **Sign in with Linear**: the browser flow, then signed in.
    pub(crate) fn linear_sign_in(&mut self, cx: &mut gpui::Context<Self>) {
        if self.linear.signing_in {
            return;
        }
        self.linear.signing_in = true;
        self.set_note("Signing in to Linear in your browser…".to_string());
        cx.notify();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |ws, cx| {
            let result = sign_in(&data_dir, cx).await;
            ws.update(cx, |ws, cx| {
                ws.linear.signing_in = false;
                match result {
                    Ok(unrecorded) => {
                        ws.linear.signed_in_anew();
                        match unrecorded {
                            None => ws.set_note("Signed in to Linear.".to_string()),
                            // Tried again by the standing check (now, at launch
                            // and when New Task opens).
                            Some(e) => {
                                ws.set_error_note(signed_in_unrecorded(&e));
                                ws.linear_check_signed_in(cx);
                            }
                        }
                        if ws.new_task.is_some() {
                            ws.linear_search(cx);
                        }
                    }
                    Err(e) => ws.set_error_note(format!("Linear sign-in failed: {e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// **Sign out**: forget the saved sign-in. A deliberate sign-out warns
    /// nowhere, in this instance or another. An entry that can't be read is
    /// never deleted.
    pub(crate) fn linear_sign_out(&mut self, cx: &mut gpui::Context<Self>) {
        self.linear.begin_sign_out();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |ws, cx| {
            // The entry and the record change together, under the lock, so
            // another instance never sees one without the other.
            let result = match lock_sign_in(&data_dir, cx).await {
                Ok(_locked) => linear_auth::sign_out(&AppVault(cx.clone()), &linear_auth::record_path(&data_dir)).await,
                Err(e) => Err(format!("Could not sign out of Linear: {e}")),
            };
            ws.update(cx, |ws, cx| {
                ws.linear.finish_sign_out();
                ws.linear.signed_in = Some(false);
                match result {
                    Ok(()) => {
                        ws.linear.ended = None;
                        ws.linear.unreadable = None;
                        // The entry is gone: no ending is left to record.
                        ws.linear.refusals.clear();
                        ws.set_note(SIGNED_OUT_NOTE.to_string());
                    }
                    Err(e) => {
                        ws.set_error_note(e);
                        // Say where it stands now.
                        ws.linear_check_signed_in(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Search the picker's query (see [`search`]), a moment after the last
    /// keystroke; only while signed in and New Task is open.
    pub(crate) fn linear_search(&mut self, cx: &mut gpui::Context<Self>) {
        if self.linear.signed_in != Some(true) {
            return;
        }
        let Some(dialog) = self
            .new_task
            .as_ref()
            .filter(|d| super::github_issues::tickets_searched(d.worktree_for.as_deref()))
        else {
            return;
        };
        let query = dialog.ticket_query.read(cx).text(cx).trim().to_string();
        let label = self.prefs.linear_label.clone();
        self.linear.seq += 1;
        let seq = self.linear.seq;
        let reads = self.linear.read_failures;
        if !super::github_issues::query_targets(&query, true).linear {
            // `#123` is GitHub's: no stale Linear rows, and any search in
            // flight is dropped by the seq bump above.
            self.linear.results.clear();
            self.linear.note = None;
            self.linear.loading = false;
            self.linear.highlight = 0;
            cx.notify();
            return;
        }
        self.linear.loading = true;
        self.linear.note = None;
        cx.notify();
        cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let Ok(conn) = ws.update(cx, |ws, cx| (ws.linear.seq == seq).then(|| ws.linear_conn(cx))) else {
                return;
            };
            let Some(conn) = conn else {
                return;
            };
            let found = match conn.await {
                Ok(conn) => search(&conn, &label, &query).await,
                Err(e) => Err(e),
            };
            ws.update(cx, |ws, cx| {
                if ws.linear.seq != seq {
                    // A newer search or pick owns the picker, but a sign-in
                    // Linear ended is said all the same.
                    if let Some(out) = stale_sign_out(found) {
                        ws.linear_signed_out(out, None, cx);
                        cx.notify();
                    }
                    return;
                }
                ws.linear.loading = false;
                match found {
                    Ok(found) => {
                        ws.linear.label_colors.extend(found.iter().flat_map(|t| t.label_colors.iter().cloned()));
                        let tickets = picker_results(&query, found);
                        ws.linear.none_found = tickets.is_empty();
                        ws.linear.note = if tickets.is_empty() {
                            Some(if query.is_empty() {
                                format!("No open tickets labelled “{label}”. Search by title, team (MIN) or number (MIN-5).")
                            } else {
                                "No tickets match.".to_string()
                            })
                        } else if tickets.len() >= LIST_LIMIT as usize {
                            Some(format!("Showing the first {LIST_LIMIT}. Type to narrow them down."))
                        } else {
                            None
                        };
                        ws.linear.results = tickets;
                        ws.linear.highlight = 0;
                        ws.linear.list_scroll.scroll_to_item(0);
                        ws.linear_enrich(cx);
                        ws.linear.verified(reads);
                    }
                    Err(e) => ws.linear_failed(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// After a search: look up, in the background, what blocks each listed
    /// ticket and its assignee's photo, once each; rows fill in as answers
    /// come. A newer search stops it; a failure leaves a row as it was.
    fn linear_enrich(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(conn) = self.linear.conn.clone() else {
            return;
        };
        let seq = self.linear.seq;
        let tickets: Vec<String> = self
            .linear
            .results
            .iter()
            .filter(|t| !self.linear.blockers.contains_key(&t.identifier))
            .map(|t| t.identifier.clone())
            .collect();
        let mut users: Vec<String> = Vec::new();
        for id in self.linear.results.iter().filter_map(|t| t.assignee_id.clone()) {
            if !self.linear.avatars.contains_key(&id) && !users.contains(&id) {
                users.push(id);
            }
        }
        if tickets.is_empty() && users.is_empty() {
            return;
        }
        // A row is left as it was, but a sign-in Linear ended says so.
        fn enrich_failed(ws: &gpui::WeakEntity<super::HarnessWorkspace>, e: LinearError, cx: &mut AsyncApp) {
            if let LinearError::SignedOut(out) = e {
                ws.update(cx, |ws, cx| {
                    ws.linear_signed_out(out, None, cx);
                    cx.notify();
                })
                .ok();
            }
        }
        cx.spawn(async move |ws, cx| {
            let current = |ws: &gpui::WeakEntity<Self>, cx: &mut AsyncApp| {
                ws.update(cx, |ws, _| ws.linear.seq == seq).unwrap_or(false)
            };
            for user in users {
                if !current(&ws, cx) {
                    return;
                }
                let photo = match conn.avatar_url(&user).await {
                    Ok(Some(url)) => fetch_avatar(url).await,
                    Ok(None) => None,
                    Err(e) => return enrich_failed(&ws, e, cx),
                };
                ws.update(cx, |ws, cx| {
                    ws.linear.avatars.insert(user, photo);
                    cx.notify();
                })
                .ok();
            }
            for identifier in tickets {
                if !current(&ws, cx) {
                    return;
                }
                let open = match conn.relations(&identifier).await {
                    Ok(listed) if listed.is_empty() => Vec::new(),
                    Ok(listed) => match conn.open_blockers(&listed).await {
                        Ok(open) => open,
                        Err(e) => return enrich_failed(&ws, e, cx),
                    },
                    Err(e) => return enrich_failed(&ws, e, cx),
                };
                ws.update(cx, |ws, cx| {
                    ws.linear.blockers.insert(identifier, open);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// ↑/↓ in the ticket box: move the highlight through both sources' rows,
    /// keeping its row in view.
    pub(crate) fn ticket_step_highlight(&mut self, down: bool, cx: &mut gpui::Context<Self>) {
        let len = self.linear.results.len() + self.github.results.len();
        self.linear.highlight = step_highlight(self.linear.highlight, len, down);
        self.linear.list_scroll.scroll_to_item(self.linear.highlight);
        cx.notify();
    }

    /// Enter in the ticket box: pick the highlighted row, Linear's or
    /// GitHub's, once no search or pick is under way ([`ticket_enter`]).
    /// `false` when there is no row, so Enter does what it does elsewhere
    /// in the dialog.
    pub(crate) fn ticket_pick_highlighted(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> bool {
        let loading = self.linear.loading || self.github.loading;
        match ticket_enter(loading, self.linear.results.len(), self.github.results.len(), self.linear.highlight) {
            TicketEnter::Wait => {}
            TicketEnter::Pick(Row::Linear(i)) => {
                let identifier = self.linear.results[i].identifier.clone();
                self.linear_pick(identifier, window, cx);
            }
            TicketEnter::Pick(Row::GitHub(i)) => self.github_pick(i, window, cx),
            TicketEnter::Pass => return false,
        }
        true
    }

    /// Pick ticket `identifier`: it is fetched in full, then the dialog's
    /// name and brief take it ([`HarnessWorkspace::apply_picked`]).
    pub(crate) fn linear_pick(&mut self, identifier: String, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        // One pick at a time across both sources: the later click wins.
        self.github.cancel();
        self.linear.seq += 1;
        let seq = self.linear.seq;
        let reads = self.linear.read_failures;
        self.linear.loading = true;
        self.linear.note = None;
        let conn = self.linear_conn(cx);
        cx.notify();
        cx.spawn_in(window, async move |ws, cx| {
            let found = match conn.await {
                Ok(conn) => {
                    // Picked, a ticket's `blocked_by` holds only what blocks
                    // it right now.
                    match conn.ticket(&identifier).await {
                        Ok(Some(mut ticket)) => match conn.open_blockers(&ticket.blocked_by).await {
                            Ok(open) => {
                                ticket.blocked_by = open;
                                Ok(Some(ticket))
                            }
                            Err(e) => Err(e),
                        },
                        other => other,
                    }
                }
                Err(e) => Err(e),
            };
            ws.update_in(cx, |ws, window, cx| {
                if ws.linear.seq != seq {
                    if let Some(out) = stale_sign_out(found) {
                        ws.linear_signed_out(out, None, cx);
                        cx.notify();
                    }
                    return;
                }
                ws.linear.loading = false;
                match found {
                    Ok(Some(ticket)) => {
                        ws.linear.blockers.insert(ticket.identifier.clone(), ticket.blocked_by.clone());
                        ws.apply_picked(Picked::Linear(ticket), window, cx);
                        ws.linear.verified(reads);
                    }
                    Ok(None) => {
                        ws.linear.note = Some(format!("Linear has no ticket {identifier}."));
                        ws.linear.none_found = false;
                        ws.linear.verified(reads);
                    }
                    Err(e) => ws.linear_failed(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A ticket or issue, fetched in full, is picked: the dialog's name and
    /// brief take it ([`apply_pick`]).
    pub(crate) fn apply_picked(&mut self, ticket: Picked, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        let name = dialog.name.read(cx).text(cx);
        let brief = dialog.brief.read(cx).text(cx);
        let (name, brief, picked) = apply_pick(&name, &brief, dialog.picked.as_ref(), &ticket);
        dialog.name.update(cx, |e, cx| e.set_text(name, window, cx));
        dialog.brief.update(cx, |e, cx| e.set_text(brief, window, cx));
        dialog.picked = Some(picked);
    }

    /// ✕ on the picked ticket or issue: the name and brief go back
    /// ([`drop_pick`]).
    pub(crate) fn drop_picked(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        let Some(picked) = dialog.picked.take() else {
            return;
        };
        let name = dialog.name.read(cx).text(cx);
        let brief = dialog.brief.read(cx).text(cx);
        let (name, brief) = drop_pick(&name, &brief, &picked);
        dialog.name.update(cx, |e, cx| e.set_text(name, window, cx));
        dialog.brief.update(cx, |e, cx| e.set_text(brief, window, cx));
        cx.notify();
    }

    /// A picker call failed: say why in the picker. Only Linear ending the
    /// sign-in signs out; otherwise the sign-in stays and the next call
    /// connects again.
    fn linear_failed(&mut self, e: LinearError, cx: &mut gpui::Context<Self>) {
        if let Some(out) = self.linear.failed(e) {
            self.linear_signed_out(out, None, cx);
        }
    }

    /// Tell run `run_id`'s Linear ticket or GitHub issue about `event`, once:
    /// queued here (any context will do) and posted on the next factory
    /// tick ([`Self::linear_flush`]). Nothing for a task without a ticket
    /// or issue.
    pub(crate) fn linear_queue(&mut self, run_id: &str, event: linear::Event) {
        self.linear.pending.push((run_id.to_string(), event));
    }

    /// Post the queued comments: each one not yet posted for its run is
    /// marked posted (and the run saved), then sent off the UI thread. A
    /// failure is a note; the run never waits on Linear.
    pub(crate) fn linear_flush(&mut self, cx: &mut gpui::Context<Self>) {
        for (run_id, event) in std::mem::take(&mut self.linear.pending) {
            let Some(target) = self.factory_take_ticket_event(&run_id, &event, cx) else {
                continue;
            };
            let body = event.comment();
            let ticket = match target {
                super::factory::TicketTarget::Linear(ticket) => ticket,
                super::factory::TicketTarget::GitHub(issue) => {
                    // gh may block on the network or the keychain, so even
                    // finding it runs off the UI thread.
                    cx.spawn(async move |ws, cx| {
                        let (repo, number) = (issue.repo.clone(), issue.number);
                        let posted = cx
                            .background_executor().spawn(async move {
                                let gh = forge::GhCli::new();
                                // Named, not read from the folder's remotes,
                                // which may have changed since the pick.
                                gh.issue_comment(&issue.repo_dir, Some(&issue.repo), issue.number, &body)
                            })
                            .await;
                        if let Err(e) = posted {
                            ws.update(cx, |ws, cx| {
                                ws.set_error_note(format!("Couldn't comment on {repo}#{number} on GitHub ({e})."));
                                cx.notify();
                            })
                            .ok();
                        }
                    })
                    .detach();
                    continue;
                }
            };
            // One connect for every comment of this flush.
            self.linear_post_comment(Resend { ticket, body, resent: false, unsure: false }, cx);
        }
    }

    /// Post `comment`. A sign-in failure is said
    /// ([`Self::linear_signed_out`]); when the sign-in turns out to be fine
    /// after all, the comment is sent once more, but only if it provably
    /// didn't reach Linear (never sent, or refused with a 401). One Linear
    /// may have taken is never sent again, and is named. Nor is one any
    /// other failure stopped.
    fn linear_post_comment(&mut self, comment: Resend, cx: &mut gpui::Context<Self>) {
        let conn = self.linear_conn(cx);
        cx.spawn(async move |ws, cx| {
            let posted = match conn.await {
                Ok(conn) => conn.comment(&comment.ticket.id, &comment.body).await,
                Err(e) => Err(e),
            };
            ws.update(cx, |ws, cx| {
                match posted {
                    Ok(()) => {}
                    Err(LinearError::SignedOut(out)) => {
                        let comment = if out.unsent { comment } else { comment.unsure() };
                        ws.linear_signed_out(out, Some(comment), cx)
                    }
                    Err(e) => {
                        ws.linear.conn = None;
                        ws.set_error_note(format!("Couldn't comment on {} in Linear ({e}).", comment.ticket.identifier));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Comments a sign-in failure stopped, settled: sent again (once each)
    /// when `signed_in`, else lost. What was lost, to be said.
    fn linear_settle_comments(&mut self, held: Vec<Resend>, signed_in: bool, cx: &mut gpui::Context<Self>) -> Option<String> {
        let (post, lost) = settle_comments(held, signed_in);
        for comment in post {
            self.linear_post_comment(comment, cx);
        }
        lost
    }

    /// A call came back [`LinearError::SignedOut`]: Linear ended the
    /// sign-in (or it is gone). The saved sign-in is deleted only if it is
    /// still the one Linear refused, and kept if another instance saved a
    /// newer one. The user is told, with why ([`linear_auth::Ended`]), in a
    /// toast now and in New Task and Settings until they sign in again. A
    /// failure from an earlier sign-in changes nothing. `comment`, a factory
    /// comment the failure stopped, waits for the cleanup under way, and is
    /// sent again once the sign-in turns out to be fine ([`comment_fate`]).
    pub(crate) fn linear_signed_out(&mut self, out: SignOut, comment: Option<Resend>, cx: &mut gpui::Context<Self>) {
        if !self.linear.epoch.is_current(out.epoch) {
            let Some(comment) = comment else {
                return;
            };
            match comment_fate(self.linear.cleanups > 0, self.linear.signed_in == Some(true), &comment) {
                Fate::Hold => self.linear.held.push(comment),
                Fate::Post => self.linear_post_comment(comment.again(), cx),
                Fate::Lost => {
                    let (_, lost) = settle_comments(vec![comment], false);
                    self.set_error_note(format!("Not signed in to Linear: {}", lost.unwrap_or_default()));
                }
            }
            return;
        }
        // gh may keep the picker open: its Linear rows can't be picked now.
        self.linear.end_sign_in();
        let after = self.linear.epoch.current();
        self.linear.held.extend(comment);
        self.linear.cleanups += 1;
        // Earlier endings not recorded yet, and this one from now until a
        // step holding the lock records it: the refused session counts as
        // refused meanwhile, even if this cleanup gives up on the lock.
        let earlier = self.linear.refusals.clone();
        let mine = out.rejected.clone().map(|refused| linear_auth::Unrecorded {
            refused,
            ended: linear_auth::Ended { reason: out.reason.clone(), at: linear_auth::now_rfc3339(), announced: false, refused: None },
        });
        self.linear.refusals.extend(mine.clone());
        let epoch = self.linear.epoch.clone();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |ws, cx| {
            // The compare and the delete are one step under the lock, so a
            // sign-in or renewal saved meanwhile is never deleted. It is held
            // until the record is written too.
            let locked = lock_sign_in(&data_dir, cx).await;
            // Whether the step under the lock ran, and whether it settled the
            // earlier endings (recorded, or their session isn't saved).
            let (mut ran, mut earlier_settled) = (false, earlier.is_empty());
            let then = match &locked {
                Ok(_) if epoch.is_current(after) => {
                    ran = true;
                    let path = linear_auth::record_path(&data_dir);
                    let mut record = linear_auth::read_record(&path);
                    if !earlier.is_empty() {
                        // Recorded (as said already, if it was) before this
                        // ending is, so it is said once.
                        let saved = AppVault(cx.clone()).read().await;
                        let merged = linear_auth::with_unrecorded(&record, &earlier, &saved);
                        // Settled once on disk (or not the session saved);
                        // else only once its session is deleted below.
                        earlier_settled = saved.is_ok() && (merged == record || linear_auth::write_record(&path, &merged).is_ok());
                        record = merged;
                    }
                    let then = linear_auth::delete_if_refused(&AppVault(cx.clone()), out.rejected.as_ref(), &record).await;
                    earlier_settled |= !earlier.is_empty() && then == AfterRejection::Delete;
                    Ok(then)
                }
                Ok(_) => Ok(linear_auth::after_rejection(&load_session(cx).await, None)),
                Err(e) => Err(e.clone()),
            };
            ws.update(cx, |ws, cx| {
                ws.linear.cleanups -= 1;
                // This ending is settled once the step under the lock found
                // its session deleted, gone or replaced. Still saved, only
                // once its record is written (below).
                let mine_settled = ran && then.as_ref().is_ok_and(|then| then.settles(false));
                ws.linear.refusals.retain(|r| {
                    !(mine_settled && mine.as_ref() == Some(r)) && !(earlier_settled && earlier.contains(r))
                });
                // Signed in or out since: that sign-in is what counts, and a
                // cleanup still under way settles the held comments.
                if !ws.linear.epoch.is_current(after) {
                    if ws.linear.cleanups == 0 {
                        let held = std::mem::take(&mut ws.linear.held);
                        let signed_in = ws.linear.signed_in == Some(true);
                        if let Some(lost) = ws.linear_settle_comments(held, signed_in, cx) {
                            ws.set_error_note(format!("Not signed in to Linear: {lost}"));
                        }
                    }
                    return;
                }
                let held = std::mem::take(&mut ws.linear.held);
                match then {
                    Ok(AfterRejection::Adopt) => {
                        // Another instance's newer sign-in: the next call uses it.
                        log::info!("kept the Linear sign-in another instance saved");
                        ws.linear.adopted();
                        if let Some(lost) = ws.linear_settle_comments(held, true, cx) {
                            ws.set_error_note(format!("Couldn't reach Linear: {lost} Try again."));
                        }
                        if ws.new_task.is_some() {
                            ws.linear_search(cx);
                        }
                    }
                    Ok(AfterRejection::Unreadable(e)) => {
                        log::warn!("couldn't read the Linear sign-in from the Keychain: {e}");
                        let lost = ws.linear_settle_comments(held, false, cx).map(|l| format!(" {l}")).unwrap_or_default();
                        ws.linear.unreadable = Some(e.clone());
                        ws.set_error_note(format!("Couldn't read the Linear sign-in from the Keychain ({e}).{lost}"));
                    }
                    Ok(AfterRejection::Delete | AfterRejection::AlreadyGone) => {
                        let lost = ws.linear_settle_comments(held, false, cx);
                        ws.linear_ended(&out.reason, out.rejected.as_ref().map(|r| &r.key), lost.as_deref());
                    }
                    // Still saved: recorded with the digest of the session
                    // still there, so the warning stays while it is (the
                    // standing check tries to remove it again). Until that
                    // record is on disk, the refusal stays in memory, so the
                    // session still counts as refused.
                    Ok(AfterRejection::NotRemoved(e, still)) => {
                        log::warn!("the refused Linear sign-in is still in the Keychain ({e})");
                        let lost = ws.linear_settle_comments(held, false, cx);
                        let (recorded, said) = ws.linear_ended(&out.reason, Some(&still), lost.as_deref());
                        let kept = ws.linear.refusals.iter().position(|r| mine.as_ref() == Some(r));
                        match kept {
                            Some(i) if ran && recorded => {
                                ws.linear.refusals.remove(i);
                            }
                            // Said now: recorded as said once it can be.
                            Some(i) if said => ws.linear.refusals[i].ended.announced = true,
                            _ => {}
                        }
                    }
                    // The other instance held the lock too long: nothing was
                    // deleted or recorded, but this app stops using it.
                    Err(busy) => {
                        log::warn!("didn't finish signing out of Linear ({busy})");
                        // Said now: recorded as said once the lock is free.
                        if let Some(kept) = ws.linear.refusals.iter_mut().find(|r| mine.as_ref() == Some(&**r)) {
                            kept.ended.announced = true;
                        }
                        let lost = ws.linear_settle_comments(held, false, cx);
                        let at = linear_auth::now_rfc3339();
                        ws.linear.ended = Some(linear_auth::Ended {
                            reason: out.reason.clone(),
                            at,
                            announced: true,
                            refused: None,
                        });
                        ws.set_error_note(linear_auth::ended_toast(&out.reason, lost.as_deref()));
                    }
                }
                cx.notify();
            })
            .ok();
            drop(locked);
        })
        .detach();
    }

    /// The sign-in ended (`refused`, the session Linear refused): recorded
    /// with why (the caller holds the lock), and said once
    /// ([`linear_auth::record_ending`]): an ending already recorded keeps
    /// its reason and time. Nothing to say when the user had signed out on
    /// purpose (or never signed in), beyond what it cost (`also`).
    ///
    /// Returns whether the record on disk keeps the ending now
    /// ([`linear_auth::record_ended`]), and whether one was said.
    fn linear_ended(&mut self, reason: &str, refused: Option<&SessionKey>, also: Option<&str>) -> (bool, bool) {
        let path = linear_auth::record_path(&self.data_dir);
        let (ended, toast, recorded) = linear_auth::record_ended(&path, reason, &linear_auth::now_rfc3339(), refused);
        let said = ended.is_some();
        if let Some(note) = self.linear.show_ending(ended, toast, also) {
            self.set_error_note(note);
        }
        (recorded, said)
    }
}

/// A comment a sign-in failure stopped.
pub(crate) struct Resend {
    ticket: worktrees::LinearTicketRef,
    body: String,
    /// Sent once more already: never again.
    resent: bool,
    /// Linear may have taken it: never sent again, so never doubled.
    unsure: bool,
}

impl Resend {
    fn again(self) -> Self {
        Resend { resent: true, ..self }
    }

    fn unsure(self) -> Self {
        Resend { unsure: true, ..self }
    }
}

/// What becomes of a comment a sign-in failure stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// A cleanup is under way: it decides.
    Hold,
    /// Sent once more.
    Post,
    Lost,
}

/// A stopped comment's fate, given whether a cleanup is `pending` and
/// whether the app is `signed_in`: sent once more only if it was neither
/// `resent` already nor possibly taken by Linear (`unsure`).
pub(crate) fn comment_fate(pending: bool, signed_in: bool, comment: &Resend) -> Fate {
    match (pending, signed_in && !comment.resent && !comment.unsure) {
        (true, _) => Fate::Hold,
        (false, true) => Fate::Post,
        (false, false) => Fate::Lost,
    }
}

/// The held comments once a cleanup ended: those to send once more (when
/// `signed_in`), and the line naming the rest (lost, or maybe not posted).
fn settle_comments(held: Vec<Resend>, signed_in: bool) -> (Vec<Resend>, Option<String>) {
    let mut post = Vec::new();
    let mut lost = Vec::new();
    let mut unsure = Vec::new();
    for comment in held {
        match comment_fate(false, signed_in, &comment) {
            Fate::Post => post.push(comment.again()),
            _ if comment.unsure => unsure.push(comment.ticket.identifier),
            _ => lost.push(comment.ticket.identifier),
        }
    }
    let lines: Vec<String> = [lost_line(&lost), unsure_line(&unsure)].into_iter().flatten().collect();
    (post, (!lines.is_empty()).then(|| lines.join(" ")))
}

/// `MIN-5 didn't get its comment.`, or for several `MIN-5, MIN-6 and MIN-7
/// didn't get their comments.`
fn lost_line(tickets: &[String]) -> Option<String> {
    match tickets {
        [] => None,
        [one] => Some(format!("{one} didn't get its comment.")),
        [rest @ .., last] => Some(format!("{} and {last} didn't get their comments.", rest.join(", "))),
    }
}

/// `MIN-5 may not have got its comment.`, or for several `MIN-5 and MIN-6
/// may not have got their comments.`
fn unsure_line(tickets: &[String]) -> Option<String> {
    match tickets {
        [] => None,
        [one] => Some(format!("{one} may not have got its comment.")),
        [rest @ .., last] => Some(format!("{} and {last} may not have got their comments.", rest.join(", "))),
    }
}

/// The answer to a search or pick a newer one replaced: dropped, except a
/// sign-in Linear ended, which is said all the same.
pub(crate) fn stale_sign_out<T>(found: Result<T, LinearError>) -> Option<SignOut> {
    match found {
        Err(LinearError::SignedOut(out)) => Some(out),
        _ => None,
    }
}

/// What New Task's picker picked: a Linear ticket, or a GitHub issue with
/// the checkout `gh` reached it from (the task keeps it to reach the issue
/// again).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Picked {
    Linear(Ticket),
    GitHub { issue: forge::Issue, repo_dir: std::path::PathBuf },
}

impl Picked {
    /// The task name it gives.
    pub(crate) fn name(&self) -> String {
        match self {
            Picked::Linear(t) => t.identifier.clone(),
            Picked::GitHub { issue, .. } => forge::issue_task_name(issue),
        }
    }

    /// The brief it gives.
    pub(crate) fn brief(&self) -> String {
        match self {
            Picked::Linear(t) => linear::brief_line(t),
            Picked::GitHub { issue, .. } => forge::issue_brief_line(issue),
        }
    }

    /// Its text as a task attachment: saved with the task, copied into its
    /// worktree and listed for every agent.
    pub(crate) fn attachment(&self) -> worktrees::Attachment {
        match self {
            Picked::Linear(t) => ticket_attachment(t),
            Picked::GitHub { issue, .. } => worktrees::Attachment::Bytes {
                name: forge::issue_file_name(issue),
                data: forge::issue_markdown(issue).into_bytes(),
            },
        }
    }

    /// How it is named to the owner: `ENG-5`, `owner/repo#5`.
    pub(crate) fn label(&self) -> String {
        match self {
            Picked::Linear(t) => t.identifier.clone(),
            Picked::GitHub { issue, .. } => format!("{}#{}", issue.repo, issue.number),
        }
    }
}

/// The ticket or issue picked in New Task, with the name and brief the
/// dialog had before the first pick (to give back when it is dropped).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PickedTicket {
    pub(crate) ticket: Picked,
    pub(crate) name_was: String,
    pub(crate) brief_was: String,
}

/// The dialog's name and brief once `ticket` is picked (`previous` the pick
/// it replaces): each becomes the ticket's ([`Picked::name`],
/// [`Picked::brief`]) only when it is blank or still the previous pick's,
/// so text the owner typed is never overwritten.
pub(crate) fn apply_pick(
    name: &str,
    brief: &str,
    previous: Option<&PickedTicket>,
    ticket: &Picked,
) -> (String, String, PickedTicket) {
    let was_pick_name = |p: &PickedTicket| name == p.ticket.name();
    let was_pick_brief = |p: &PickedTicket| brief == p.ticket.brief();
    let name_free = name.trim().is_empty() || previous.is_some_and(was_pick_name);
    let brief_free = brief.trim().is_empty() || previous.is_some_and(was_pick_brief);
    let picked = PickedTicket {
        ticket: ticket.clone(),
        name_was: match previous {
            Some(p) if was_pick_name(p) => p.name_was.clone(),
            _ => name.to_string(),
        },
        brief_was: match previous {
            Some(p) if was_pick_brief(p) => p.brief_was.clone(),
            _ => brief.to_string(),
        },
    };
    (
        if name_free { ticket.name() } else { name.to_string() },
        if brief_free { ticket.brief() } else { brief.to_string() },
        picked,
    )
}

/// The dialog's name and brief once `picked` is dropped: each that is still
/// the ticket's goes back to what it was before the pick.
pub(crate) fn drop_pick(name: &str, brief: &str, picked: &PickedTicket) -> (String, String) {
    (
        if name == picked.ticket.name() { picked.name_was.clone() } else { name.to_string() },
        if brief == picked.ticket.brief() { picked.brief_was.clone() } else { brief.to_string() },
    )
}

/// The ticket's text as a task attachment (`linear-<ID>.md`): saved with
/// the task, copied into its worktree and listed for every agent.
pub(crate) fn ticket_attachment(t: &Ticket) -> worktrees::Attachment {
    worktrees::Attachment::Bytes {
        name: linear::ticket_file_name(&t.identifier),
        data: linear::ticket_markdown(t).into_bytes(),
    }
}

/// What the task keeps of its ticket, to comment on it.
pub(crate) fn ticket_ref(t: &Ticket) -> worktrees::LinearTicketRef {
    worktrees::LinearTicketRef {
        id: t.id.clone(),
        identifier: t.identifier.clone(),
        url: t.url.clone(),
    }
}

/// What Sign out says, and where access is revoked for good.
/// Signed in, but the record that says so couldn't be written (`e`).
pub(crate) fn signed_in_unrecorded(e: &str) -> String {
    format!("Signed in to Linear, but couldn't save that you did ({e}), so a lost sign-in might go unsaid. It's tried again when New Task opens.")
}

pub(crate) const SIGNED_OUT_NOTE: &str =
    "Signed out. To revoke openOrchestra's access, remove it under Linear → Settings → Security & access.";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    /// A GitHub pick cancels Linear's search or pick: its answer is dropped
    /// and its spinner stops.
    #[test]
    fn cancel_drops_the_answer_in_flight() {
        let mut linear = LinearState { loading: true, ..Default::default() };
        let seq = linear.seq;
        linear.cancel();
        assert_ne!(linear.seq, seq);
        assert!(!linear.loading);
    }

    /// Answers each tool from `answers`, recording every call.
    struct FakeCaller {
        answers: Vec<(&'static str, Result<CallResult, LinearError>)>,
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl ToolCaller for FakeCaller {
        fn call(&self, name: &str, args: Value) -> BoxFuture<'static, Result<CallResult, LinearError>> {
            self.calls.lock().unwrap().push((name.to_string(), args));
            let answer = self
                .answers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, a)| a.clone())
                .unwrap_or_else(|| Err(LinearError::Call(format!("no answer for {name}"))));
            Box::pin(async move { answer })
        }
    }

    fn text(value: Value) -> Result<CallResult, LinearError> {
        Ok(CallResult { structured: None, text: value.to_string(), is_error: false })
    }

    fn conn(answers: Vec<(&'static str, Result<CallResult, LinearError>)>, tools: &[&str]) -> (LinearConn, Arc<FakeCaller>) {
        let caller = Arc::new(FakeCaller { answers, calls: Mutex::new(Vec::new()) });
        let tools = tools.iter().map(|t| t.to_string()).collect();
        (LinearConn::new(caller.clone(), tools), caller)
    }

    const ALL: [&str; 5] = ["ListIssues", "ListTeams", "SearchEntities", "RetrieveEntities", "PostComment"];

    #[test]
    fn tools_are_called_with_the_builders_args() {
        let list = json!({"issues": [
            {"id": "u1", "identifier": "ENG-1", "title": "One"},
            {"id": "u2", "identifier": "ENG-2", "title": "Two"}
        ]});
        let one = json!({"entities": [{"id": "u1", "identifier": "ENG-1", "title": "One", "description": "d"}]});
        let (conn, caller) = conn(
            vec![
                ("ListIssues", text(list)),
                ("RetrieveEntities", text(one)),
                ("PostComment", text(json!({"success": true}))),
            ],
            &ALL,
        );
        let tickets = futures::executor::block_on(conn.label_tickets("factory")).unwrap();
        assert_eq!(tickets.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["ENG-1", "ENG-2"]);
        let ticket = futures::executor::block_on(conn.ticket("ENG-1")).unwrap().expect("a ticket");
        assert_eq!(ticket.description, "d");
        futures::executor::block_on(conn.comment("u1", "hi")).unwrap();
        let calls = caller.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                ("ListIssues".to_string(), linear::label_issues_args("factory", 50)),
                ("RetrieveEntities".to_string(), linear::ticket_args("ENG-1")),
                ("PostComment".to_string(), linear::comment_args("u1", "hi")),
            ]
        );
    }

    #[test]
    fn a_team_key_also_lists_the_teams_tickets() {
        let row = |n: u32| json!({"id": format!("u{n}"), "identifier": format!("MIN-{n}"), "title": "t"});
        let teams = || text(json!({"teams": [{"id": "t1", "name": "MinMaxing", "key": "MIN"}]}));
        let (c, caller) = conn(
            vec![
                ("ListTeams", teams()),
                ("ListIssues", text(json!({"issues": [row(5)]}))),
                ("SearchEntities", text(json!({"results": [row(5)]}))),
            ],
            &ALL,
        );
        let found = futures::executor::block_on(search(&c, "factory", "MIN")).unwrap();
        // Each ticket once, though both calls found it.
        assert_eq!(found.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["MIN-5"]);
        assert_eq!(
            caller.calls.lock().unwrap().clone(),
            [
                ("ListTeams".to_string(), linear::teams_args("MIN")),
                ("ListIssues".to_string(), linear::team_issues_args("t1", 50)),
                ("SearchEntities".to_string(), linear::search_args("MIN")),
            ]
        );
        // A ticket number, however typed: the ticket (none here), the team's
        // tickets it starts (MIN-51 while typing MIN-5), and the text search.
        let (c, caller) = conn(
            vec![
                ("RetrieveEntities", text(json!({"entities": []}))),
                ("ListTeams", teams()),
                ("ListIssues", text(json!({"issues": [row(51), row(7)]}))),
                ("SearchEntities", text(json!({"results": [row(51), row(6)]}))),
            ],
            &ALL,
        );
        let found = futures::executor::block_on(search(&c, "factory", "min 5")).unwrap();
        assert_eq!(found.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["MIN-51", "MIN-6"]);
        assert_eq!(
            caller.calls.lock().unwrap().clone(),
            [
                ("RetrieveEntities".to_string(), linear::ticket_args("MIN-5")),
                ("ListTeams".to_string(), linear::teams_args("MIN")),
                ("ListIssues".to_string(), linear::team_issues_args("t1", 50)),
                ("SearchEntities".to_string(), linear::search_args("min 5")),
            ]
        );
        // A word that is no team: its tickets aren't asked for.
        let (c, caller) = conn(
            vec![("ListTeams", text(json!({"teams": []}))), ("SearchEntities", text(json!({"results": [row(5)]})))],
            &ALL,
        );
        assert_eq!(futures::executor::block_on(search(&c, "factory", "login")).unwrap().len(), 1);
        assert_eq!(caller.calls.lock().unwrap().len(), 2);
        // Words with a space are only a text search.
        let (c, caller) = conn(vec![("SearchEntities", text(json!({"results": []})))], &ALL);
        futures::executor::block_on(search(&c, "factory", "fix login")).unwrap();
        assert_eq!(caller.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_unknown_answer_is_an_error_not_no_tickets() {
        let (c, _) = conn(vec![("ListIssues", text(json!({"tickets": []})))], &ALL);
        let found = futures::executor::block_on(c.label_tickets("factory"));
        assert_eq!(found, Err(LinearError::Call("Linear's answer wasn't a list of tickets.".into())));
    }

    #[test]
    fn every_page_of_tools_is_read() {
        let page = |names: &[&str], next: Option<&str>| -> ListToolsResponse {
            let tools: Vec<Value> = names.iter().map(|n| json!({"name": n, "inputSchema": {}})).collect();
            serde_json::from_value(json!({"tools": tools, "nextCursor": next})).unwrap()
        };
        let mut asked = Vec::new();
        let tools = futures::executor::block_on(all_tools(|cursor| {
            let listed = match cursor.as_deref() {
                None => page(&["ListIssues"], Some("p2")),
                Some(_) => page(&["PostComment"], None),
            };
            asked.push(cursor);
            async move { Ok::<_, LinearError>(listed) }
        }));
        assert_eq!(tools.unwrap(), ["ListIssues", "PostComment"]);
        assert_eq!(asked, [None, Some("p2".to_string())]);
        // A server that never stops naming a next page doesn't hang it.
        let endless = futures::executor::block_on(all_tools(|_| {
            let listed = page(&["ListIssues"], Some("again"));
            async move { Ok::<_, LinearError>(listed) }
        }));
        assert_eq!(endless.unwrap().len(), TOOL_PAGES);
        // The first page is asked for without a cursor.
        assert_eq!(serde_json::to_value(ListToolsPageParams { cursor: None }).unwrap(), json!({}));
    }

    #[test]
    fn only_open_blockers_block() {
        let mut t = picked("MIN-5");
        t.blocked_by = vec![linear::Linked { identifier: "MIN-6".into(), title: "Test 2".into() }];
        let answer = |state: &str| text(json!({"entities": [{"id": "u6", "identifier": "MIN-6", "title": "Test 2", "statusType": state}]}));
        let (c, caller) = conn(vec![("RetrieveEntities", answer("completed"))], &ALL);
        assert!(futures::executor::block_on(c.open_blockers(&t.blocked_by)).unwrap().is_empty());
        assert_eq!(
            caller.calls.lock().unwrap()[0],
            ("RetrieveEntities".to_string(), linear::blocker_args("MIN-6"))
        );
        let (c, _) = conn(vec![("RetrieveEntities", answer("started"))], &ALL);
        assert_eq!(futures::executor::block_on(c.open_blockers(&t.blocked_by)).unwrap(), t.blocked_by);
        // Linear won't say: it still blocks.
        let refused = Ok(CallResult { structured: None, text: "Could not find referenced Issue.".into(), is_error: true });
        let (c, _) = conn(vec![("RetrieveEntities", refused)], &ALL);
        assert_eq!(futures::executor::block_on(c.open_blockers(&t.blocked_by)).unwrap(), t.blocked_by);
    }

    #[test]
    fn the_label_list_leaves_out_done_tickets() {
        let with = |id: &str, state: &str| {
            let mut t = picked(id);
            t.state_type = Some(state.into());
            t
        };
        let found = vec![with("MIN-1", "started"), with("MIN-2", "completed"), with("MIN-3", "canceled"), picked("MIN-4")];
        let ids = |ts: Vec<Ticket>| ts.into_iter().map(|t| t.identifier).collect::<Vec<_>>();
        assert_eq!(ids(picker_results("", found.clone())), ["MIN-1", "MIN-4"]);
        // A search shows every state.
        assert_eq!(ids(picker_results("MIN", found)).len(), 4);
    }

    #[test]
    fn the_highlight_stops_at_the_ends() {
        assert_eq!(step_highlight(0, 3, true), 1);
        assert_eq!(step_highlight(2, 3, true), 2);
        assert_eq!(step_highlight(0, 3, false), 0);
        assert_eq!(step_highlight(2, 3, false), 1);
        assert_eq!(step_highlight(5, 0, true), 0);
    }

    #[test]
    fn relations_and_avatars_are_looked_up() {
        let relations = json!({"entities": [{"id": "u5", "relations": [
            {"relationType": "blockedBy", "issue": {"id": "u6", "identifier": "MIN-6", "title": "Test 2"}}
        ]}]});
        let (c, caller) = conn(vec![("RetrieveEntities", text(relations))], &ALL);
        let blocked = futures::executor::block_on(c.relations("MIN-5")).unwrap();
        assert_eq!(blocked, [linear::Linked { identifier: "MIN-6".into(), title: "Test 2".into() }]);
        assert_eq!(caller.calls.lock().unwrap()[0], ("RetrieveEntities".to_string(), linear::relations_args("MIN-5")));

        let user = json!({"entities": [{"id": "user-1", "avatarUrl": "https://public.linear.app/a.png"}]});
        let (c, caller) = conn(vec![("RetrieveEntities", text(user))], &ALL);
        let url = futures::executor::block_on(c.avatar_url("user-1")).unwrap();
        assert_eq!(url.as_deref(), Some("https://public.linear.app/a.png"));
        assert_eq!(caller.calls.lock().unwrap()[0], ("RetrieveEntities".to_string(), linear::avatar_args("user-1")));
    }

    #[test]
    fn avatar_formats() {
        assert_eq!(image_format(Some("image/png"), &[]), Some(gpui::ImageFormat::Png));
        assert_eq!(image_format(Some("image/jpeg; charset=binary"), &[]), Some(gpui::ImageFormat::Jpeg));
        assert_eq!(image_format(None, b"\x89PNG\r\n"), Some(gpui::ImageFormat::Png));
        assert_eq!(image_format(Some("application/octet-stream"), &[0xFF, 0xD8, 0xFF]), Some(gpui::ImageFormat::Jpeg));
        assert_eq!(image_format(None, b"RIFF0000WEBPVP8 "), Some(gpui::ImageFormat::Webp));
        assert_eq!(image_format(Some("text/html"), b"<html>"), None);
    }

    #[test]
    fn a_tool_error_is_a_call_error() {
        let failed = Ok(CallResult { structured: None, text: "Issue not found".into(), is_error: true });
        let (conn, _) = conn(vec![("RetrieveEntities", failed)], &ALL);
        match futures::executor::block_on(conn.ticket("ENG-404")) {
            Err(LinearError::Call(reason)) => assert!(reason.contains("Issue not found"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_missing_tool_is_named() {
        let (conn, caller) = conn(vec![], &["RetrieveEntities", "ListIssues"]);
        match futures::executor::block_on(conn.comment("u1", "hi")) {
            Err(LinearError::MissingTool(name)) => assert_eq!(name, "PostComment"),
            other => panic!("{other:?}"),
        }
        assert!(caller.calls.lock().unwrap().is_empty(), "nothing was called");
    }

    #[test]
    fn an_invalid_token_signs_out() {
        use context_server::oauth::{BearerError, WwwAuthenticate};
        use linear_auth::{classify, Refresh};
        let challenge = |error| WwwAuthenticate { resource_metadata: None, scope: None, error, error_description: None };
        let refused = Refresh::Rejected { code: "invalid_grant".into(), key: key("r") };
        let invalid = challenge(Some(BearerError::InvalidToken));
        assert!(matches!(classify(Some(&invalid), Some(&refused), None), Some(Failure::SignedOut { .. })));
        // A 401 the token couldn't fix only because Linear couldn't be
        // reached keeps the sign-in.
        let offline = Refresh::Transient("timed out".into());
        assert!(matches!(classify(Some(&challenge(None)), Some(&offline), None), Some(Failure::Call(_))));
        assert_eq!(classify(None, Some(&refused), None), None);
        // And a call that comes back signed out says so.
        let out = SignOut { reason: "Linear ended the sign-in (invalid_grant)".into(), epoch: 0, rejected: None, unsent: true };
        let (conn, _) = conn(vec![("SearchEntities", Err(LinearError::SignedOut(out.clone())))], &ALL);
        assert_eq!(futures::executor::block_on(conn.find_tickets("x")), Err(LinearError::SignedOut(out.clone())));
        assert_eq!(
            LinearError::SignedOut(out).to_string(),
            "Signed out of Linear (Linear ended the sign-in (invalid_grant)). Sign in again in Settings → Factory."
        );
    }

    /// The saved sign-in, in memory.
    struct MemoryStore(Mutex<SavedRead>);

    impl SessionStore for MemoryStore {
        fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
            Box::pin(async { Ok(Box::new(()) as RenewGuard) })
        }
        fn load(&self) -> BoxFuture<'static, SavedRead> {
            let saved = self.0.lock().unwrap().clone();
            Box::pin(async move { saved })
        }
        fn save_if(&self, _: SessionKey, _: OAuthSession) -> BoxFuture<'static, Saved> {
            Box::pin(async { Saved::Failed("not in this test".into()) })
        }
    }

    fn session(refresh: &str, access: &str) -> OAuthSession {
        OAuthSession {
            token_endpoint: url::Url::parse("https://mcp.linear.app/token").unwrap(),
            resource: url::Url::parse("https://mcp.linear.app/mcp").unwrap(),
            client_registration: oauth::OAuthClientRegistration { client_id: "c".into(), client_secret: None },
            tokens: oauth::OAuthTokens { access_token: access.into(), refresh_token: Some(refresh.into()), expires_at: None },
        }
    }

    #[test]
    fn a_kept_connection_sends_nothing_once_signed_out_elsewhere() {
        let store = Arc::new(MemoryStore(Mutex::new(Ok(Some(session("r1", "a1"))))));
        let tokens = Arc::new(LinearTokens::new(
            session("r1", "a1"),
            Arc::new(http_client::BlockedHttpClient::new()),
            store.clone(),
            3,
            Arc::new(|_| futures::future::pending().boxed()),
        ));
        let list = json!({"results": []});
        let fake = Arc::new(FakeCaller { answers: vec![("SearchEntities", text(list))], calls: Mutex::new(Vec::new()) });
        let guarded = LinearConn::new(
            Arc::new(Guarded { inner: fake.clone(), tokens: tokens.clone() }),
            ALL.iter().map(|t| t.to_string()).collect(),
        );
        assert!(futures::executor::block_on(guarded.find_tickets("x")).is_ok());
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        // The other instance signs out; the access token is still good.
        *store.0.lock().unwrap() = Ok(None);
        let gone = futures::executor::block_on(guarded.find_tickets("x"));
        let out = SignOut { reason: linear_auth::REMOVED_ELSEWHERE.into(), epoch: 3, rejected: None, unsent: true };
        assert_eq!(gone, Err(LinearError::SignedOut(out)));
        assert_eq!(fake.calls.lock().unwrap().len(), 1, "nothing sent");
        // Nor by another call sharing the provider.
        use context_server::oauth::OAuthTokenProvider as _;
        assert_eq!(tokens.access_token(), None);
    }

    fn stopped(identifier: &str, resent: bool) -> Resend {
        let ticket = worktrees::LinearTicketRef {
            id: format!("id-{identifier}"),
            identifier: identifier.into(),
            url: String::new(),
        };
        Resend { ticket, body: "Run started.".into(), resent, unsure: false }
    }

    #[test]
    fn a_comment_a_refused_sign_in_stopped_is_sent_again_once() {
        // A cleanup is under way: every stopped comment waits for it.
        assert_eq!(comment_fate(true, false, &stopped("A-1", false)), Fate::Hold);
        assert_eq!(comment_fate(true, true, &stopped("A-1", true)), Fate::Hold);
        // Fine after all: sent once more, but never a third time.
        assert_eq!(comment_fate(false, true, &stopped("A-1", false)), Fate::Post);
        assert_eq!(comment_fate(false, true, &stopped("A-1", true)), Fate::Lost);
        assert_eq!(comment_fate(false, false, &stopped("A-1", false)), Fate::Lost);
        // Two comments stopped by the same sign-out, one already resent.
        let held = vec![stopped("MIN-5", false), stopped("MIN-6", false), stopped("MIN-7", true)];
        let (post, lost) = settle_comments(held, true);
        assert_eq!(post.iter().map(|c| c.ticket.identifier.as_str()).collect::<Vec<_>>(), ["MIN-5", "MIN-6"]);
        assert!(post.iter().all(|c| c.resent && c.body == "Run started."));
        assert_eq!(lost.as_deref(), Some("MIN-7 didn't get its comment."));
        // Signed out after all: all lost, and said.
        let (post, lost) = settle_comments(vec![stopped("MIN-5", false), stopped("MIN-6", false)], false);
        assert!(post.is_empty());
        assert_eq!(lost.as_deref(), Some("MIN-5 and MIN-6 didn't get their comments."));
        assert_eq!(lost_line(&["MIN-5".into()]).as_deref(), Some("MIN-5 didn't get its comment."));
        let three = ["A-1".to_string(), "A-2".into(), "A-3".into()];
        assert_eq!(lost_line(&three).as_deref(), Some("A-1, A-2 and A-3 didn't get their comments."));
        assert_eq!(lost_line(&[]), None);
    }

    #[test]
    fn a_comment_linear_may_have_taken_is_never_sent_again() {
        // Its request was answered (or not at all) before another request
        // got the final 401: Linear may have taken it.
        let maybe = stopped("MIN-5", false).unsure();
        assert_eq!(comment_fate(true, true, &maybe), Fate::Hold, "waits for the cleanup all the same");
        assert_eq!(comment_fate(false, true, &maybe), Fate::Lost, "fine after all: still not sent again");
        let held = vec![stopped("MIN-4", false), maybe, stopped("MIN-6", false).unsure()];
        let (post, said) = settle_comments(held, true);
        assert_eq!(post.iter().map(|c| c.ticket.identifier.as_str()).collect::<Vec<_>>(), ["MIN-4"]);
        assert_eq!(said.as_deref(), Some("MIN-5 and MIN-6 may not have got their comments."));
        let (post, said) = settle_comments(vec![stopped("MIN-4", false), stopped("MIN-5", false).unsure()], false);
        assert!(post.is_empty());
        assert_eq!(said.as_deref(), Some("MIN-4 didn't get its comment. MIN-5 may not have got its comment."));
    }

    #[test]
    fn a_sign_in_ending_is_said_even_when_its_search_was_replaced() {
        // `#123` replaced the Linear search while it waited on the renewal
        // Linear then refused: the picker drops the answer, not the ending.
        let out = SignOut { reason: "Linear ended the sign-in (invalid_grant)".into(), epoch: 2, rejected: None, unsent: true };
        let found: Result<Vec<Ticket>, LinearError> = Err(LinearError::SignedOut(out.clone()));
        assert_eq!(stale_sign_out(found), Some(out));
        // Anything else from a replaced search is dropped.
        assert_eq!(stale_sign_out::<Vec<Ticket>>(Ok(Vec::new())), None);
        assert_eq!(stale_sign_out::<Vec<Ticket>>(Err(LinearError::Call("busy".into()))), None);
    }

    fn key(refresh: &str) -> SessionKey {
        SessionKey::of(&OAuthSession {
            token_endpoint: url::Url::parse("https://mcp.linear.app/token").unwrap(),
            resource: url::Url::parse("https://mcp.linear.app/mcp").unwrap(),
            client_registration: oauth::OAuthClientRegistration { client_id: "c".into(), client_secret: None },
            tokens: oauth::OAuthTokens { access_token: "a".into(), refresh_token: Some(refresh.into()), expires_at: None },
        })
    }

    #[test]
    fn the_warning_says_why_until_signed_in_again() {
        let mut linear = LinearState { signed_in: Some(false), ..Default::default() };
        assert_eq!(linear.warning(), None, "never signed in: no warning");
        linear.ended = Some(linear_auth::Ended {
            reason: linear_auth::REMOVED_ELSEWHERE.into(),
            at: "2026-12-11T23:14:32Z".into(),
            announced: true,
            refused: None,
        });
        assert_eq!(
            linear.warning().as_deref(),
            Some("Signed out of Linear (the Keychain entry was removed outside this app).")
        );
        linear.unreadable = Some("bad json".into());
        assert_eq!(linear.warning().as_deref(), Some("Couldn't read the Linear sign-in from the Keychain (bad json)."));
        // Kept signed in through a read that failed: still said.
        linear.signed_in = Some(true);
        assert_eq!(linear.warning().as_deref(), Some("Couldn't read the Linear sign-in from the Keychain (bad json)."));
        linear.unreadable = None;
        assert_eq!(linear.warning(), None);
    }

    #[test]
    fn a_sign_out_elsewhere_during_a_search_leaves_no_warning_in_the_picker() {
        // gh is ready and a Linear search is under way.
        let mut linear = LinearState { signed_in: Some(true), loading: true, ..Default::default() };
        linear.results.push(picked("MIN-5"));
        // The other instance signed out on purpose: the search finds the
        // entry gone.
        let gone = SignOut { reason: linear_auth::REMOVED_ELSEWHERE.into(), epoch: linear.epoch.current(), rejected: None, unsent: true };
        let out = linear.failed(LinearError::SignedOut(gone.clone()));
        assert_eq!(out, Some(gone.clone()), "handled as a sign-out");
        assert_eq!(linear.note, None, "the ending isn't the picker's to say");
        linear.end_sign_in();
        assert!(linear.results.is_empty());
        // The cleanup finds the record cleared: no ending, so no warning.
        let (write, ended, toast) =
            linear_auth::record_ending(&linear_auth::SignInRecord::signed_out(), &gone.reason, "now", None);
        assert_eq!((write, ended.clone(), toast), (None, None, false));
        linear.ended = ended;
        assert_eq!((linear.note.as_deref(), linear.warning()), (None, None));
        // Removed outside the app instead: the warning line says it.
        let (_, ended, _) = linear_auth::record_ending(&linear_auth::SignInRecord::signed_in(), &gone.reason, "now", None);
        linear.ended = ended;
        assert_eq!(
            linear.warning().as_deref(),
            Some("Signed out of Linear (the Keychain entry was removed outside this app).")
        );
        assert_eq!(linear.note, None);
    }

    #[test]
    fn an_earlier_sign_ins_failure_says_try_again_only_while_signed_in() {
        let mut linear = LinearState { signed_in: Some(false), ..Default::default() };
        let earlier = SignOut { reason: "x".into(), epoch: linear.epoch.current(), rejected: None, unsent: true };
        linear.epoch.end();
        assert_eq!(linear.failed(LinearError::SignedOut(earlier.clone())), None);
        assert_eq!(linear.note, None, "signed out here meanwhile: nothing to try again");
        linear.signed_in = Some(true);
        assert_eq!(linear.failed(LinearError::SignedOut(earlier)), None);
        assert_eq!(linear.note.as_deref(), Some("Couldn't reach Linear. Try again."));
        // Any other failure says itself.
        assert_eq!(linear.failed(LinearError::Call("Couldn't reach Linear (offline). Try again.".into())), None);
        assert_eq!(linear.note.as_deref(), Some("Couldn't reach Linear (offline). Try again."));
    }

    #[test]
    fn a_comment_stopped_while_signing_out_is_not_sent_again() {
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        let stopped_at = linear.epoch.current();
        linear.begin_sign_out();
        assert!(!linear.epoch.is_current(stopped_at));
        // A comment the old sign-in's gate stopped (never sent): lost, not
        // resent while the entry is still being removed.
        let comment = stopped("MIN-5", false);
        assert_eq!(comment_fate(linear.cleanups > 0, linear.signed_in == Some(true), &comment), Fate::Lost);
    }

    /// A comment posted as [`HarnessWorkspace::linear_post_comment`] does,
    /// over the connection `linear` gives it ([`LinearState::conn_or`]);
    /// `opened` counts the connections opened, each over `linear_server`.
    fn post_comment(
        linear: &mut LinearState,
        linear_server: &Arc<FakeCaller>,
        opened: &std::cell::Cell<u32>,
    ) -> Result<(), LinearError> {
        let conn = linear.conn_or(|| {
            opened.set(opened.get() + 1);
            let conn = LinearConn::new(linear_server.clone(), ALL.iter().map(|t| t.to_string()).collect());
            gpui::Task::ready(Ok(conn)).shared()
        });
        futures::executor::block_on(async {
            let conn = conn.await?;
            conn.comment("id-MIN-5", "Run started.").await
        })
    }

    #[test]
    fn a_factory_comment_during_sign_out_never_reaches_linear() {
        let linear_server = Arc::new(FakeCaller { answers: vec![("PostComment", text(json!({})))], calls: Mutex::new(Vec::new()) });
        let opened = std::cell::Cell::new(0);
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        // Sign out: the Keychain entry is still there while its removal waits
        // (for the lock, or the Keychain).
        linear.begin_sign_out();
        // A factory event arrives and its comment is flushed: no connection
        // opens, so nothing reaches Linear, with the old token or any other.
        let posted = post_comment(&mut linear, &linear_server, &opened);
        assert_eq!(opened.get(), 0, "no connection opened");
        assert!(linear_server.calls.lock().unwrap().is_empty(), "no request left the app");
        // It answers as the sign-in the Sign out ended, so the comment is
        // settled without being sent (lost, and said), never held for later.
        let Err(LinearError::SignedOut(out)) = posted else { panic!("{posted:?}") };
        assert!(!linear.epoch.is_current(out.epoch));
        assert_eq!(linear.failed(LinearError::SignedOut(out)), None, "no ending to handle");
        let comment = stopped("MIN-5", false);
        assert_eq!(comment_fate(linear.cleanups > 0, linear.signed_in == Some(true), &comment), Fate::Lost);
        // Even when a standing check reads the entry meanwhile and says
        // signed in, a resend is stopped the same way.
        linear.signed_in = Some(true);
        assert!(post_comment(&mut linear, &linear_server, &opened).is_err());
        assert_eq!((opened.get(), linear_server.calls.lock().unwrap().len()), (0, 0));
        // The Sign out finished: the next comment connects (to find the
        // sign-in gone, or kept when the removal failed).
        linear.finish_sign_out();
        assert_eq!(post_comment(&mut linear, &linear_server, &opened), Ok(()));
        assert_eq!((opened.get(), linear_server.calls.lock().unwrap().len()), (1, 1));
    }

    #[test]
    fn a_factory_comment_during_a_blocked_cleanup_never_reaches_linear() {
        let linear_server = Arc::new(FakeCaller { answers: vec![("PostComment", text(json!({})))], calls: Mutex::new(Vec::new()) });
        let opened = std::cell::Cell::new(0);
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        // A call found Linear refused the sign-in: its cleanup waits for the
        // lock, with the refused entry still saved.
        let refused = SignOut { reason: "Linear ended the sign-in (invalid_grant)".into(), epoch: linear.epoch.current(), rejected: Some(Refused::of(key("r1"))), unsent: true };
        linear.end_sign_in();
        linear.cleanups += 1;
        // A flush meanwhile opens no connection, so the refused entry is
        // never read under the new sign-in and nothing reaches Linear.
        let posted = post_comment(&mut linear, &linear_server, &opened);
        assert_eq!(opened.get(), 0, "no connection opened");
        assert!(linear_server.calls.lock().unwrap().is_empty());
        // It answers as the ended sign-in: held for the cleanup to settle,
        // never a new cleanup of its own.
        let Err(LinearError::SignedOut(out)) = posted else { panic!("{posted:?}") };
        assert_eq!(out.epoch, refused.epoch);
        assert!(!linear.epoch.is_current(out.epoch));
        let comment = stopped("MIN-5", false);
        assert_eq!(comment_fate(linear.cleanups > 0, linear.signed_in == Some(true), &comment), Fate::Hold);
        // The cleanup settled: the next comment connects.
        linear.cleanups -= 1;
        assert_eq!(post_comment(&mut linear, &linear_server, &opened), Ok(()));
        assert_eq!(opened.get(), 1);
    }

    #[test]
    fn a_connect_queued_before_sign_out_never_reads_the_entry_or_builds_a_provider() {
        let saved = session("r1", "a1");
        let provider = |s: OAuthSession, epoch: u64| {
            let store = Arc::new(MemoryStore(Mutex::new(Ok(Some(s.clone())))));
            let blocked = Arc::new(http_client::BlockedHttpClient::new());
            Arc::new(LinearTokens::new(s, blocked, store, epoch, Arc::new(|_| futures::future::pending().boxed())))
        };
        // A factory comment asks for a connect, which is queued (its task
        // hasn't run); Sign out begins with the entry still saved; then the
        // connect runs, the comment still waiting on it.
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        let connected = linear.epoch.current();
        let (reads, built) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        // The same sign-in counter the state ends (shared).
        let epoch = linear.epoch.clone();
        let queued = connect_tokens(
            None,
            &epoch,
            connected,
            || {
                reads.set(reads.get() + 1);
                futures::future::ready(Ok(Some(saved.clone())))
            },
            |_| None,
            |s| {
                built.set(built.get() + 1);
                provider(s, connected)
            },
        );
        linear.begin_sign_out();
        let result = futures::executor::block_on(queued);
        let Err((None, LinearError::SignedOut(out))) = result else { panic!("{:?}", result.err().map(|e| e.1)) };
        assert_eq!((out.epoch, out.unsent), (connected, true), "answers as the sign-in Sign out ended");
        assert_eq!((reads.get(), built.get()), (0, 0), "the entry is never read, no provider built");
        // Sign out beginning while the entry is read: no provider either.
        let linear = LinearState { signed_in: Some(true), ..Default::default() };
        let connected = linear.epoch.current();
        let reading = connect_tokens(
            None,
            &linear.epoch,
            connected,
            || {
                linear.epoch.end();
                futures::future::ready(Ok(Some(saved.clone())))
            },
            |_| None,
            |s| {
                built.set(built.get() + 1);
                provider(s, connected)
            },
        );
        assert!(matches!(futures::executor::block_on(reading), Err((None, LinearError::SignedOut(_)))));
        assert_eq!(built.get(), 0);
        // The kept provider of an ended sign-in isn't used.
        let kept = provider(saved.clone(), connected);
        let ended = futures::executor::block_on(connect_tokens(
            Some(kept),
            &linear.epoch,
            connected,
            || futures::future::ready(Ok(None)),
            |_| None,
            |s| provider(s, connected),
        ));
        assert!(matches!(ended, Err((None, LinearError::SignedOut(o))) if o.epoch == connected));
        // The current sign-in connects as before, with a provider of its own.
        let current = linear.epoch.current();
        let made = futures::executor::block_on(connect_tokens(
            None,
            &linear.epoch,
            current,
            || futures::future::ready(Ok(Some(saved.clone()))),
            |_| None,
            |s| provider(s, current),
        ));
        assert_eq!(made.ok().map(|t| t.epoch()), Some(current));
        // A session Linear refused, ending not recorded yet: never used.
        let refused = Refused::of(SessionKey::of(&saved));
        let pending = vec![linear_auth::Unrecorded {
            refused: refused.clone(),
            ended: linear_auth::Ended { reason: "Linear ended the sign-in (invalid_grant)".into(), at: "now".into(), announced: true, refused: None },
        }];
        let unused = futures::executor::block_on(connect_tokens(
            None,
            &linear.epoch,
            current,
            || futures::future::ready(Ok(Some(saved.clone()))),
            |s| {
                let record = linear_auth::with_unrecorded(&linear_auth::SignInRecord::signed_in(), &pending, &Ok(Some(s.clone())));
                refused_ending(&record, s)
            },
            |s| provider(s, current),
        ));
        let Err((None, LinearError::SignedOut(out))) = unused else { panic!() };
        assert_eq!((out.epoch, out.rejected), (current, Some(refused)));
    }

    #[test]
    fn a_connect_never_uses_a_refused_session_the_keychain_kept() {
        let refused = session("r1", "a1");
        let key = SessionKey::of(&refused);
        let reason = "Linear ended the sign-in (invalid_grant)";
        let (record, _, _) = linear_auth::record_ending(&linear_auth::SignInRecord::signed_in(), reason, "now", Some(&key));
        let record = record.unwrap();
        // Still ended, naming the session, so its cleanup removes it (never
        // takes it for another instance's sign-in).
        let out = refused_ending(&record, &refused).expect("still refused");
        assert_eq!((out.reason.as_str(), out.rejected), (reason, Some(Refused::of(key))));
        // Any other session is used.
        assert_eq!(refused_ending(&record, &session("r2", "a2")), None);
        assert_eq!(refused_ending(&linear_auth::SignInRecord::signed_in(), &refused), None);
    }

    fn picked(identifier: &str) -> linear::Ticket {
        linear::Ticket {
            id: format!("id-{identifier}"),
            identifier: identifier.into(),
            title: "t".into(),
            description: String::new(),
            url: String::new(),
            labels: vec![],
            label_colors: vec![],
            state: None,
            state_type: None,
            blocked_by: vec![],
            assignee: None,
            assignee_id: None,
        }
    }

    #[test]
    fn picking_keeps_what_the_owner_typed() {
        // Nothing typed: the ticket fills both.
        let (name, brief, first) = apply_pick("", "  ", None, &Picked::Linear(picked("ENG-1")));
        assert_eq!(name, "ENG-1");
        assert_eq!(brief, "Implement Linear ticket ENG-1: t.\nIts full text is attached as linear-ENG-1.md. Meet its acceptance criteria, and ask if anything is unclear.");
        // Typed text is kept.
        let (name, brief, _) = apply_pick("Login fix", "Do the login fix", None, &Picked::Linear(picked("ENG-1")));
        assert_eq!((name.as_str(), brief.as_str()), ("Login fix", "Do the login fix"));
        // Picking another replaces only the earlier pick's text.
        let (name, brief, second) =
            apply_pick(&name_of(&first), &brief_of(&first), Some(&first), &Picked::Linear(picked("ENG-2")));
        assert_eq!(name, "ENG-2");
        assert_eq!(brief, "Implement Linear ticket ENG-2: t.\nIts full text is attached as linear-ENG-2.md. Meet its acceptance criteria, and ask if anything is unclear.");
        // Dropping it gives back what was there before the first pick.
        assert_eq!(drop_pick(&name, &brief, &second), (String::new(), "  ".to_string()));
        // An edit after the pick is kept on drop.
        let edited = format!("{brief} Also the logout bug.");
        assert_eq!(drop_pick("ENG-2", &edited, &second), (String::new(), edited.clone()));
        let (name, _, kept) = apply_pick("Mine", "", None, &Picked::Linear(picked("ENG-3")));
        assert_eq!(drop_pick(&name, "", &kept).0, "Mine");
    }

    fn name_of(p: &PickedTicket) -> String {
        p.ticket.name()
    }

    fn brief_of(p: &PickedTicket) -> String {
        p.ticket.brief()
    }

    fn github(n: u64) -> Picked {
        Picked::GitHub {
            issue: forge::Issue {
                repo: "o/r".into(),
                number: n,
                title: "Fix it".into(),
                body: "- [ ] It works".into(),
                url: format!("https://github.com/o/r/issues/{n}"),
                labels: vec![],
                open: true,
                assignee: None,
            },
            repo_dir: std::path::PathBuf::from("/src/r"),
        }
    }

    #[test]
    fn apply_pick_with_a_github_issue_names_and_briefs_the_task() {
        let gh = github(5);
        let Picked::GitHub { issue, .. } = &gh else { unreachable!() };
        let (name, brief, picked) = apply_pick("", "", None, &gh);
        assert_eq!(name, "r-5");
        assert_eq!(brief, forge::issue_brief_line(issue));
        assert_eq!(gh.label(), "o/r#5");
        let worktrees::Attachment::Bytes { name: file, data } = gh.attachment() else {
            panic!("bytes, not a file");
        };
        assert_eq!(file, "github-r-5.md");
        assert_eq!(String::from_utf8(data).unwrap(), forge::issue_markdown(issue));
        // Typed text is kept, and dropping the issue gives back the blanks.
        let (kept, _, _) = apply_pick("Login fix", "", None, &gh);
        assert_eq!(kept, "Login fix");
        assert_eq!(drop_pick(&name, &brief, &picked), (String::new(), String::new()));
    }

    #[test]
    fn picking_github_after_linear_replaces_both_fields() {
        let (name, brief, first) = apply_pick("", "", None, &Picked::Linear(picked("ENG-1")));
        let gh = github(5);
        let (name, brief, second) = apply_pick(&name, &brief, Some(&first), &gh);
        assert_eq!((name.as_str(), brief.as_str()), ("r-5", gh.brief().as_str()));
        assert_eq!(second.ticket, gh);
        // And back: the Linear ticket replaces the issue's text.
        let (name, brief, third) = apply_pick(&name, &brief, Some(&second), &Picked::Linear(picked("ENG-2")));
        assert_eq!(name, "ENG-2");
        assert!(brief.starts_with("Implement Linear ticket ENG-2"), "{brief}");
        // What was there before the first pick still comes back.
        assert_eq!(drop_pick(&name, &brief, &third), (String::new(), String::new()));
    }

    #[test]
    fn highlight_spans_both_lists() {
        assert_eq!(row_at(2, 0), Row::Linear(0));
        assert_eq!(row_at(2, 1), Row::Linear(1));
        assert_eq!(row_at(2, 2), Row::GitHub(0));
        assert_eq!(row_at(2, 3), Row::GitHub(1));
        assert_eq!(row_at(0, 0), Row::GitHub(0));
    }

    #[test]
    fn enter_waits_while_a_search_or_pick_is_under_way() {
        // The rows are the previous query's until the search answers: Enter
        // picks none of them, and doesn't submit the form either.
        assert_eq!(ticket_enter(true, 2, 1, 0), TicketEnter::Wait);
        assert_eq!(ticket_enter(true, 0, 0, 0), TicketEnter::Wait);
        assert_eq!(ticket_enter(false, 2, 1, 1), TicketEnter::Pick(Row::Linear(1)));
        assert_eq!(ticket_enter(false, 2, 1, 2), TicketEnter::Pick(Row::GitHub(0)));
        // No row there: Enter does what it does elsewhere in the dialog.
        assert_eq!(ticket_enter(false, 2, 1, 3), TicketEnter::Pass);
        assert_eq!(ticket_enter(false, 0, 0, 0), TicketEnter::Pass);
    }

    #[test]
    fn a_picked_ticket_is_attached() {
        let mut t = picked("ENG-123");
        t.description = "- [ ] It works".into();
        let worktrees::Attachment::Bytes { name, data } = ticket_attachment(&t) else {
            panic!("bytes, not a file");
        };
        assert_eq!(name, "linear-ENG-123.md");
        assert_eq!(String::from_utf8(data).unwrap(), linear::ticket_markdown(&t));
        // A run's request lists it under its own heading.
        let listed = worktrees::worktree_attachment_paths(&[std::path::PathBuf::from("/t/attachments/linear-ENG-123.md")]);
        let request = crate::workspace::factory::factory_request("Execute the ticket ENG-123", &listed);
        assert!(request.contains("## Linear ticket\n"), "{request}");
        let copy = worktrees::worktree_attachments_dir().join("linear-ENG-123.md");
        assert!(request.contains(&*copy.to_string_lossy()), "{request}");
        assert_eq!(
            ticket_ref(&t),
            worktrees::LinearTicketRef { id: "id-ENG-123".into(), identifier: "ENG-123".into(), url: String::new() }
        );
    }

    #[test]
    fn a_posted_key_is_not_posted_again() {
        let mut posted = Vec::new();
        let opened = linear::Event::PrOpened("https://github.com/o/r/pull/1".into());
        assert!(take_event(&mut posted, &opened));
        assert!(!take_event(&mut posted, &opened), "not twice");
        let question = linear::Event::Question { attempt: 2 };
        assert!(take_event(&mut posted, &question));
        // Kept with the run, through a save and a load.
        let bp = ::factory::Blueprint::builtin();
        let (mut run, _) = ::factory::Run::start("r1", "t1", "x", &bp, Default::default(), "2026-11-30T00:00:00Z");
        run.linear_posted = posted;
        let back: ::factory::Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        let mut posted = back.linear_posted;
        assert!(!take_event(&mut posted, &opened));
        assert!(!take_event(&mut posted, &question));
        // An older run file has none.
        let mut old = serde_json::to_value(&run).unwrap();
        old.as_object_mut().unwrap().remove("linear_posted");
        assert!(serde_json::from_value::<::factory::Run>(old).unwrap().linear_posted.is_empty());
    }

    #[test]
    fn an_unfinished_sign_in_gives_up() {
        use futures::future::{pending, ready};
        let gave_up = futures::executor::block_on(before(pending::<anyhow::Result<u8>>(), ready(()), "gave up"));
        assert_eq!(gave_up.unwrap_err().to_string(), "gave up");
        let done = futures::executor::block_on(before(ready(anyhow::Ok(7u8)), pending::<()>(), "gave up"));
        assert_eq!(done.unwrap(), 7);
    }

    #[test]
    fn linear_registers_openorchestra_not_zed() {
        let scopes = vec!["read".to_string(), "write".to_string()];
        let grants = vec!["authorization_code".to_string(), "refresh_token".to_string()];
        let body = registration_body("http://127.0.0.1:5555/callback", Some(&grants), &scopes);
        assert_eq!(body["client_name"], "openOrchestra");
        assert_eq!(body["redirect_uris"], serde_json::json!(["http://127.0.0.1:5555/callback"]));
        assert_eq!(body["scope"], "read write");
        assert_eq!(body["token_endpoint_auth_method"], "none");
    }

    #[test]
    fn a_refresh_from_before_sign_out_is_not_saved() {
        let epoch = SignInEpoch::default();
        let connected = epoch.current();
        assert!(epoch.is_current(connected), "an active sign-in saves its refreshes");
        // A clone (the writer's) sees the same sign-in.
        let writer = epoch.clone();
        epoch.end();
        assert!(!writer.is_current(connected), "after Sign out it doesn't");
        let next = epoch.current();
        assert!(writer.is_current(next), "the next sign-in's do");
    }

    // ---- Round 6

    impl linear_auth::Vault for MemoryStore {
        fn read(&self) -> futures::future::LocalBoxFuture<'static, SavedRead> {
            let saved = self.0.lock().unwrap().clone();
            Box::pin(async move { saved })
        }
        fn write(&self, session: OAuthSession) -> futures::future::LocalBoxFuture<'static, Result<(), String>> {
            *self.0.lock().unwrap() = Ok(Some(session));
            Box::pin(async { Ok(()) })
        }
        fn remove(&self) -> futures::future::LocalBoxFuture<'static, Result<(), String>> {
            *self.0.lock().unwrap() = Ok(None);
            Box::pin(async { Ok(()) })
        }
    }

    /// The Keychain as the app's store saves a renewal to it
    /// ([`save_renewal`]: only while its sign-in is the app's).
    struct EpochStore {
        saved: Arc<MemoryStore>,
        epoch: SignInEpoch,
        connected: u64,
    }

    impl SessionStore for EpochStore {
        fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
            Box::pin(async { Ok(Box::new(()) as RenewGuard) })
        }
        fn load(&self) -> BoxFuture<'static, SavedRead> {
            self.saved.load()
        }
        fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved> {
            // The memory store's steps are ready at once.
            let saved = save_renewal(&*self.saved, &self.epoch, self.connected, &expected, session)
                .now_or_never()
                .expect("ready");
            Box::pin(async move { saved })
        }
    }

    /// Linear's token endpoint: renews `r1` as `a2`/`r2` once `gate` opens.
    struct HeldRotation {
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl http_client::HttpClient for HeldRotation {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(
            &self,
            _: http_client::Request<http_client::AsyncBody>,
        ) -> BoxFuture<'static, anyhow::Result<http_client::Response<http_client::AsyncBody>>> {
            let gate = self.gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                let body = r#"{"access_token":"a2","refresh_token":"r2","token_type":"Bearer","expires_in":3600}"#;
                Ok(http_client::Response::builder().status(200).body(http_client::AsyncBody::from(body.to_string()))?)
            })
        }
    }

    #[test]
    fn a_renewal_under_way_is_saved_when_a_standing_check_cannot_read_the_keychain() {
        use context_server::oauth::OAuthTokenProvider as _;
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        let connected = linear.epoch.current();
        let saved = Arc::new(MemoryStore(Mutex::new(Ok(Some(session("r1", "a1"))))));
        let store = Arc::new(EpochStore { saved: saved.clone(), epoch: linear.epoch.clone(), connected });
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let http = Arc::new(HeldRotation { gate: Mutex::new(Some(gate)) });
        let live = linear.epoch.clone();
        let tokens = Arc::new(
            LinearTokens::new(session("r1", "a1"), http, store, connected, Arc::new(|_| futures::future::pending().boxed()))
                .with_live(Arc::new(move || live.is_current(connected))),
        );
        linear.tokens = Some(tokens.clone());
        // A renewal is out: Linear rotates r1 away as it answers.
        let mut renewing = tokens.try_refresh();
        assert!(renewing.as_mut().now_or_never().is_none());
        // A standing check meanwhile can't read the Keychain (locked a
        // moment): said, but the sign-in, its provider and the renewal stay.
        let (toast, search) = linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        assert_eq!(toast.as_deref(), Some("Couldn't read the Linear sign-in from the Keychain (locked)."));
        assert!(!search);
        assert_eq!(linear.signed_in, Some(true));
        assert!(linear.epoch.is_current(connected), "the sign-in is kept");
        assert!(linear.tokens.is_some(), "its provider is kept");
        assert_eq!(linear.warning().as_deref(), Some("Couldn't read the Linear sign-in from the Keychain (locked)."));
        // The same failure again isn't said twice.
        assert_eq!(linear.apply_standing(linear_auth::Standing::Unreadable("locked".into())), (None, false));
        // Linear answers: the rotated session is saved, not dropped.
        open_gate.send(()).unwrap();
        assert!(futures::executor::block_on(renewing).unwrap(), "renewed");
        let now = saved.0.lock().unwrap().clone().unwrap().unwrap();
        assert_eq!(now.tokens.refresh_token.as_deref(), Some("r2"));
        assert_eq!(tokens.access_token().as_deref(), Some("a2"));
        // The next check reads it: signed in, no warning, no new search.
        assert_eq!(linear.apply_standing(linear_auth::Standing::SignedIn), (None, false));
        assert_eq!(linear.warning(), None);
        // An entry found gone still ends the sign-in.
        let gone = linear_auth::Ended { reason: linear_auth::REMOVED_ELSEWHERE.into(), at: "now".into(), announced: false, refused: None };
        let (toast, _) = linear.apply_standing(linear_auth::Standing::Gone { ended: gone, toast: true });
        assert!(toast.is_some());
        assert!(!linear.epoch.is_current(connected) && linear.tokens.is_none());
        // Not signed in before: an unreadable entry is no sign-in.
        let mut fresh = LinearState::default();
        fresh.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        assert_eq!(fresh.signed_in, Some(false));
        assert!(fresh.warning().is_some());
    }

    #[test]
    fn a_sign_out_elsewhere_clears_a_warning_shown_from_before() {
        let dir = tempfile::tempdir().unwrap();
        let path = linear_auth::record_path(dir.path());
        // Both instances show an ending (and this one a failed read).
        let mut linear = LinearState { signed_in: Some(false), ..Default::default() };
        linear.ended = Some(linear_auth::Ended {
            reason: "Linear ended the sign-in (invalid_grant)".into(),
            at: "2026-12-11T23:14:32Z".into(),
            announced: true,
            refused: None,
        });
        linear.unreadable = Some("locked".into());
        // The other signs out on purpose, clearing the shared record.
        linear_auth::write_record(&path, &linear_auth::SignInRecord::signed_out()).unwrap();
        // A factory call here finds the entry gone: its cleanup records no
        // ending, and the old warning goes, with only what it cost said.
        let (ended, toast, recorded) = linear_auth::record_ended(&path, linear_auth::REMOVED_ELSEWHERE, "now", None);
        assert_eq!((ended.clone(), toast, recorded), (None, false, false));
        let note = linear.show_ending(ended, toast, Some("The comment on MIN-5 wasn't posted."));
        assert_eq!(note.as_deref(), Some("Not signed in to Linear: The comment on MIN-5 wasn't posted."));
        assert_eq!((linear.warning(), linear.ended.clone(), linear.unreadable.clone()), (None, None, None));
        // Removed outside the app instead: recorded, said once, and shown.
        linear_auth::write_record(&path, &linear_auth::SignInRecord::signed_in()).unwrap();
        let (ended, toast, recorded) = linear_auth::record_ended(&path, linear_auth::REMOVED_ELSEWHERE, "now", None);
        assert!(toast && recorded);
        let note = linear.show_ending(ended, toast, None);
        assert!(note.is_some_and(|n| n.starts_with("Signed out of Linear (the Keychain entry was removed")));
        assert!(linear.warning().is_some());
        let (ended, toast, _) = linear_auth::record_ended(&path, linear_auth::REMOVED_ELSEWHERE, "later", None);
        assert!(!toast);
        assert_eq!(linear.show_ending(ended, toast, None), None, "said once");
    }

    #[test]
    fn a_picked_ticket_stays_in_view_when_its_sources_go() {
        // Picked, then the Linear sign-in ended with gh not ready: the
        // ticket still goes with the task, so it stays with its ✕.
        assert_eq!(ticket_body(false, true, true), Some(TicketBody::Picked));
        assert_eq!(ticket_body(false, false, true), Some(TicketBody::Picked));
        assert_eq!(ticket_body(true, true, true), Some(TicketBody::Picked));
        // Nothing picked: the search while a source is ready, else only the
        // warning, else no section.
        assert_eq!(ticket_body(true, true, false), Some(TicketBody::Search));
        assert_eq!(ticket_body(true, false, false), Some(TicketBody::Search));
        assert_eq!(ticket_body(false, true, false), Some(TicketBody::Warning));
        assert_eq!(ticket_body(false, false, false), None);
    }

    #[test]
    fn a_failed_read_gives_way_to_what_a_later_read_finds() {
        // A read fails while signed in; then Linear refuses the sign-in and
        // its cleanup records why: the line names the refusal.
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        linear.end_sign_in();
        let ended = linear_auth::Ended {
            reason: "Linear ended the sign-in (invalid_grant)".into(),
            at: "2026-12-11T23:14:32Z".into(),
            announced: true,
            refused: None,
        };
        assert!(linear.show_ending(Some(ended), true, None).is_some());
        assert_eq!(linear.warning().as_deref(), Some("Signed out of Linear (Linear ended the sign-in (invalid_grant))."));
        assert_eq!(linear.unreadable, None);
        // Or the cleanup finds another instance's sign-in: signed in, and
        // no warning.
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        linear.end_sign_in();
        linear.adopted();
        assert_eq!((linear.signed_in, linear.warning()), (Some(true), None));
    }

    #[test]
    fn a_new_sign_in_keeps_no_earlier_unwritten_ending() {
        // An earlier loss whose record couldn't be written, then a sign-in
        // here: that loss is not the new sign-in's.
        let ended = linear_auth::Ended {
            reason: "Linear ended the sign-in".into(),
            at: "2026-12-15T00:00:00Z".into(),
            announced: true,
            refused: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = linear_auth::record_path(dir.path());
        linear_auth::write_record(&path, &linear_auth::SignInRecord::signed_in()).unwrap();
        let mut linear = LinearState {
            signed_in: Some(false),
            ended: Some(ended.clone()),
            unwritten: linear_auth::record_stamp(&path).map(|stamp| linear_auth::Unwritten { ended, stamp }),
            ..Default::default()
        };
        linear.signed_in_anew();
        assert_eq!(linear.unwritten, None);
        assert_eq!(linear.ended, None);
        assert_eq!(linear.signed_in, Some(true));
        // A check that can't read the Keychain right after doesn't bring it
        // back.
        let kept = linear_auth::keep_unwritten(
            linear.unwritten.take(),
            &linear_auth::Standing::Unreadable("locked".into()),
            None,
        );
        assert_eq!(kept, None);
    }

    #[test]
    fn an_answered_call_clears_an_earlier_failed_read() {
        // A read failed while signed in; then a search got Linear's answer,
        // which only goes out after a good read: the warning goes.
        let mut linear = LinearState { signed_in: Some(true), ..Default::default() };
        linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        assert!(linear.warning().is_some());
        let reads = linear.read_failures;
        linear.verified(reads);
        assert_eq!(linear.warning(), None);
        // A search begins (its read is good), then a standing check fails to
        // read while it waits for Linear: its answer leaves that newer
        // warning in place.
        let reads = linear.read_failures;
        linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        linear.verified(reads);
        assert!(linear.warning().is_some(), "a failure newer than the search stays");
        // Not signed in: a failed read's warning stays (nothing was verified).
        let mut linear = LinearState { signed_in: Some(false), ..Default::default() };
        linear.apply_standing(linear_auth::Standing::Unreadable("locked".into()));
        let reads = linear.read_failures;
        linear.verified(reads);
        assert!(linear.warning().is_some());
    }
}
