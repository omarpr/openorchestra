//! Linear: signing in to Linear's MCP server, and the calls the app makes
//! through it (tickets for New Task's picker, a ticket in full, a comment).
//! The pure parts are in the `linear` crate.

use std::sync::Arc;
use std::time::Duration;

use context_server::oauth::{self, OAuthSession, WwwAuthenticate};
use context_server::transport::HttpTransport;
use context_server::types::{requests, CallToolParams};
use context_server::{ContextServer, ContextServerId};
use futures::future::BoxFuture;
use futures::StreamExt as _;
use gpui::AsyncApp;
use linear::{Ticket, Tool};
use serde_json::Value;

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

/// How many labels the picker reads colors for (Linear's most per call).
const LABEL_LIMIT: u32 = 250;

/// Why a call to Linear did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinearError {
    /// Not signed in, or the sign-in no longer works (and could not be
    /// refreshed): sign in again.
    SignedOut,
    /// Linear's MCP server no longer offers this tool.
    MissingTool(&'static str),
    Call(String),
}

impl std::fmt::Display for LinearError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinearError::SignedOut => write!(f, "signed out of Linear; sign in again in Settings → Factory"),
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

/// Whether a failed call means the sign-in no longer works: the server
/// answered 401 and the token could not be refreshed.
pub(crate) fn signed_out(challenge: Option<&WwwAuthenticate>) -> bool {
    challenge.is_some()
}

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

    /// Open tickets with `label`, or matching `query`, newest first as
    /// Linear lists them.
    pub(crate) async fn tickets(&self, label: Option<&str>, query: Option<&str>) -> Result<Vec<Ticket>, LinearError> {
        let r = self.call(Tool::ListIssues, linear::list_issues_args(label, query, LIST_LIMIT)).await?;
        Ok(linear::parse_tickets(r.structured.as_ref(), &r.text))
    }

    /// Team `team`'s tickets (its key, name or id), as Linear lists them.
    pub(crate) async fn team_tickets(&self, team: &str) -> Result<Vec<Ticket>, LinearError> {
        let r = self.call(Tool::ListIssues, linear::team_issues_args(team, LIST_LIMIT)).await?;
        Ok(linear::parse_tickets(r.structured.as_ref(), &r.text))
    }

    /// The workspace's label colors (`0xRRGGBB` by name), for the picker.
    pub(crate) async fn label_colors(&self) -> Result<Vec<(String, u32)>, LinearError> {
        let r = self.call(Tool::ListIssueLabels, linear::list_labels_args(LABEL_LIMIT)).await?;
        Ok(linear::parse_label_colors(r.structured.as_ref(), &r.text))
    }

    /// The ticket `identifier` in full; `None` when Linear answered with no
    /// ticket.
    pub(crate) async fn ticket(&self, identifier: &str) -> Result<Option<Ticket>, LinearError> {
        let r = self.call(Tool::GetIssue, linear::get_issue_args(identifier)).await?;
        Ok(linear::parse_ticket(r.structured.as_ref(), &r.text))
    }

    /// The tickets blocking ticket `identifier`, whatever their state.
    pub(crate) async fn relations(&self, identifier: &str) -> Result<Vec<linear::Linked>, LinearError> {
        let r = self.call(Tool::GetIssue, linear::relations_args(identifier)).await?;
        Ok(linear::parse_blocked_by(r.structured.as_ref(), &r.text))
    }

    /// User `user_id`'s photo URL, when Linear has one on its own hosts.
    pub(crate) async fn avatar_url(&self, user_id: &str) -> Result<Option<String>, LinearError> {
        let r = self.call(Tool::GetUser, linear::get_user_args(user_id)).await?;
        Ok(linear::parse_avatar_url(r.structured.as_ref(), &r.text))
    }

    /// Those of `blocked_by` that still block: not completed, canceled or a
    /// duplicate. A blocker whose state Linear won't give is kept.
    pub(crate) async fn open_blockers(&self, blocked_by: &[linear::Linked]) -> Result<Vec<linear::Linked>, LinearError> {
        let mut open = Vec::new();
        for blocker in blocked_by {
            let still = match self.call(Tool::GetIssue, linear::blocker_args(&blocker.identifier)).await {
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
        self.call(Tool::SaveComment, linear::save_comment_args(issue_id, body)).await.map(|_| ())
    }
}

/// [`ToolCaller`] over Linear's MCP server.
struct McpCaller {
    server: Arc<ContextServer>,
}

impl ToolCaller for McpCaller {
    fn call(&self, name: &str, args: Value) -> BoxFuture<'static, Result<CallResult, LinearError>> {
        let server = self.server.clone();
        let params = CallToolParams { name: name.to_string(), arguments: Some(args), meta: None };
        Box::pin(async move {
            let client = server.client().ok_or(LinearError::SignedOut)?;
            match client.request::<requests::CallTool>(params).await {
                Ok(response) => Ok(CallResult {
                    text: response.text_contents(),
                    structured: response.structured_content,
                    is_error: response.is_error.unwrap_or(false),
                }),
                Err(_) if signed_out(server.auth_challenge().as_ref()) => Err(LinearError::SignedOut),
                Err(e) => Err(LinearError::Call(format!("{e:#}"))),
            }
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

/// The saved sign-in, if there is one that reads.
pub(crate) async fn load_session(cx: &AsyncApp) -> Option<OAuthSession> {
    let read = cx.update(|cx| cx.read_credentials(CREDENTIALS_URL));
    let (_, bytes) = read.await.ok().flatten()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) async fn store_session(session: &OAuthSession, cx: &AsyncApp) -> anyhow::Result<()> {
    let json = serde_json::to_vec(session)?;
    cx.update(|cx| cx.write_credentials(CREDENTIALS_URL, CREDENTIALS_USER, &json)).await
}

pub(crate) async fn delete_session(cx: &AsyncApp) -> anyhow::Result<()> {
    cx.update(|cx| cx.delete_credentials(CREDENTIALS_URL)).await
}

fn server_url() -> url::Url {
    url::Url::parse(linear::SERVER).expect("a valid URL")
}

/// Connect with the saved sign-in: [`LinearError::SignedOut`] when there is
/// none, or Linear no longer takes it. A refreshed token is saved again.
pub(crate) async fn connect(epoch: SignInEpoch, cx: &mut AsyncApp) -> Result<LinearConn, LinearError> {
    let connected = epoch.current();
    let session = load_session(cx).await.ok_or(LinearError::SignedOut)?;
    let http = crate::linear_http::linear_http_client();
    let (refreshed_tx, mut refreshed_rx) = futures::channel::mpsc::unbounded::<OAuthSession>();
    cx.spawn(async move |cx| {
        while let Some(session) = refreshed_rx.next().await {
            // Signed out since: the refreshed session is not saved back.
            if !epoch.is_current(connected) {
                continue;
            }
            if let Err(e) = store_session(&session, cx).await {
                log::warn!("could not save the refreshed Linear sign-in: {e:#}");
            }
        }
    })
    .detach();
    let provider = Arc::new(oauth::McpOAuthTokenProvider::new(session, http.clone(), Some(refreshed_tx)));
    let transport = HttpTransport::new_with_token_provider(
        http,
        linear::SERVER.to_string(),
        Default::default(),
        cx.background_executor().clone(),
        Some(provider),
    );
    let server = Arc::new(ContextServer::new_with_timeout(
        ContextServerId("linear".into()),
        Arc::new(transport),
        Some(CALL_TIMEOUT),
    ));
    if let Err(e) = server.start(cx).await {
        return Err(if signed_out(server.auth_challenge().as_ref()) {
            LinearError::SignedOut
        } else {
            LinearError::Call(format!("could not reach Linear: {e:#}"))
        });
    }
    let client = server.client().ok_or(LinearError::SignedOut)?;
    let tools = client
        .request::<requests::ListTools>(())
        .await
        .map_err(|e| LinearError::Call(format!("could not list Linear's tools: {e:#}")))?
        .tools
        .into_iter()
        .map(|t| t.name)
        .collect();
    Ok(LinearConn::new(Arc::new(McpCaller { server }), tools))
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
/// registration, PKCE, a loopback callback) and save the session. Every
/// address Linear names for it must be on `linear.app`.
pub(crate) async fn sign_in(cx: &mut AsyncApp) -> anyhow::Result<()> {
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
    store_session(&session, cx).await.context("could not save the Linear sign-in")
}

/// The app's Linear state: whether it is signed in (unknown until read),
/// whether a sign-in is under way, and New Task's picker.
#[derive(Default)]
pub(crate) struct LinearState {
    pub(crate) signed_in: Option<bool>,
    pub(crate) signing_in: bool,
    /// The open connection, kept between the picker's calls.
    conn: Option<LinearConn>,
    /// The picker's last results, and why there are none.
    pub(crate) results: Vec<Ticket>,
    pub(crate) note: Option<String>,
    /// `note` only says the search found nothing: GitHub's rows make it moot.
    pub(crate) none_found: bool,
    /// Label colors (`0xRRGGBB` by name), read with the first search of a
    /// sign-in; a label missing here is drawn without its color.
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
    /// The current sign-in ([`SignInEpoch`]).
    epoch: SignInEpoch,
}

impl LinearState {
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
        return conn.tickets(Some(label), None).await;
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
    found.extend(conn.tickets(None, Some(query)).await?);
    let mut seen = std::collections::HashSet::new();
    found.retain(|t| seen.insert(t.identifier.clone()));
    Ok(found)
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

/// The connection to use: the kept one, else a new one.
async fn conn_or_connect(kept: Option<LinearConn>, epoch: SignInEpoch, cx: &mut AsyncApp) -> Result<LinearConn, LinearError> {
    match kept {
        Some(conn) => Ok(conn),
        None => connect(epoch, cx).await,
    }
}

impl super::HarnessWorkspace {
    /// Read whether a Linear sign-in is saved (no call to Linear).
    pub(crate) fn linear_check_signed_in(&mut self, cx: &mut gpui::Context<Self>) {
        cx.spawn(async move |ws, cx| {
            let saved = load_session(cx).await.is_some();
            ws.update(cx, |ws, cx| {
                ws.linear.signed_in = Some(saved);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// **Sign in with Linear**: the browser flow, then signed in.
    pub(crate) fn linear_sign_in(&mut self, cx: &mut gpui::Context<Self>) {
        if self.linear.signing_in {
            return;
        }
        self.linear.signing_in = true;
        self.set_note("Signing in to Linear in your browser…".to_string());
        cx.notify();
        cx.spawn(async move |ws, cx| {
            let result = sign_in(cx).await;
            ws.update(cx, |ws, cx| {
                ws.linear.signing_in = false;
                match result {
                    Ok(()) => {
                        // Connections of an earlier sign-in end with it.
                        ws.linear.epoch.end();
                        ws.linear.conn = None;
                        // The new sign-in may be another workspace.
                        ws.linear.label_colors.clear();
                        ws.linear.avatars.clear();
                        ws.linear.signed_in = Some(true);
                        ws.set_note("Signed in to Linear.".to_string());
                    }
                    Err(e) => ws.set_error_note(format!("Linear sign-in failed: {e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// **Sign out**: forget the saved sign-in.
    pub(crate) fn linear_sign_out(&mut self, cx: &mut gpui::Context<Self>) {
        // No refresh begun before this is saved after it, and no call reuses
        // the old connection.
        self.linear.epoch.end();
        self.linear.conn = None;
        cx.spawn(async move |ws, cx| {
            let result = delete_session(cx).await;
            ws.update(cx, |ws, cx| {
                match result {
                    Ok(()) => {
                        ws.linear.signed_in = Some(false);
                        ws.set_note(SIGNED_OUT_NOTE.to_string());
                    }
                    Err(e) => ws.set_error_note(format!("Could not sign out of Linear: {e:#}")),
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
        let kept = self.linear.conn.clone();
        let epoch = self.linear.epoch.clone();
        let need_colors = self.linear.label_colors.is_empty();
        cx.notify();
        cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            if ws.update(cx, |ws, _| ws.linear.seq != seq).unwrap_or(true) {
                return;
            }
            let (conn, found, colors) = match conn_or_connect(kept, epoch, cx).await {
                Ok(conn) => {
                    let found = search(&conn, &label, &query).await;
                    // Colors are a nicety: without them labels are still listed.
                    let colors = match (&found, need_colors) {
                        (Ok(_), true) => conn.label_colors().await.unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    (Some(conn), found, colors)
                }
                Err(e) => (None, Err(e), Vec::new()),
            };
            ws.update(cx, |ws, cx| {
                if ws.linear.seq != seq {
                    return;
                }
                ws.linear.loading = false;
                if conn.is_some() {
                    ws.linear.conn = conn;
                }
                ws.linear.label_colors.extend(colors);
                match found {
                    Ok(found) => {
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
                    Err(_) => return,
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
                        Err(_) => return,
                    },
                    Err(_) => return,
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
        self.linear.loading = true;
        self.linear.note = None;
        let kept = self.linear.conn.clone();
        let epoch = self.linear.epoch.clone();
        cx.notify();
        cx.spawn_in(window, async move |ws, cx| {
            let (conn, found) = match conn_or_connect(kept, epoch, cx).await {
                Ok(conn) => {
                    // Picked, a ticket's `blocked_by` holds only what blocks
                    // it right now.
                    let found = match conn.ticket(&identifier).await {
                        Ok(Some(mut ticket)) => match conn.open_blockers(&ticket.blocked_by).await {
                            Ok(open) => {
                                ticket.blocked_by = open;
                                Ok(Some(ticket))
                            }
                            Err(e) => Err(e),
                        },
                        other => other,
                    };
                    (Some(conn), found)
                }
                Err(e) => (None, Err(e)),
            };
            ws.update_in(cx, |ws, window, cx| {
                if ws.linear.seq != seq {
                    return;
                }
                ws.linear.loading = false;
                if conn.is_some() {
                    ws.linear.conn = conn;
                }
                match found {
                    Ok(Some(ticket)) => {
                        ws.linear.blockers.insert(ticket.identifier.clone(), ticket.blocked_by.clone());
                        ws.apply_picked(Picked::Linear(ticket), window, cx);
                    }
                    Ok(None) => {
                        ws.linear.note = Some(format!("Linear has no ticket {identifier}."));
                        ws.linear.none_found = false;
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

    /// A picker call failed: say why in the picker.
    fn linear_failed(&mut self, e: LinearError, cx: &mut gpui::Context<Self>) {
        if e == LinearError::SignedOut {
            self.linear_signed_out(cx);
        }
        self.linear.conn = None;
        self.linear.note = Some(e.to_string());
        self.linear.none_found = false;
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
            let kept = self.linear.conn.clone();
            let epoch = self.linear.epoch.clone();
            cx.spawn(async move |ws, cx| {
                let posted = match conn_or_connect(kept, epoch, cx).await {
                    Ok(conn) => conn.comment(&ticket.id, &body).await.map(|()| conn),
                    Err(e) => Err(e),
                };
                ws.update(cx, |ws, cx| {
                    match posted {
                        Ok(conn) => ws.linear.conn = Some(conn),
                        Err(LinearError::SignedOut) => {
                            ws.linear_signed_out(cx);
                            ws.set_error_note(format!("Signed out of Linear; {} didn't get its comment.", ticket.identifier));
                        }
                        Err(e) => {
                            ws.linear.conn = None;
                            ws.set_error_note(format!("Couldn't comment on {} in Linear ({e}).", ticket.identifier));
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// A call came back [`LinearError::SignedOut`]: the saved sign-in no
    /// longer works, so it goes, and Settings says signed out.
    pub(crate) fn linear_signed_out(&mut self, cx: &mut gpui::Context<Self>) {
        self.linear.signed_in = Some(false);
        self.linear.epoch.end();
        self.linear.conn = None;
        // gh may keep the picker open: its Linear rows can't be picked now.
        self.linear.results.clear();
        self.linear.highlight = 0;
        cx.spawn(async move |_, cx| {
            if let Err(e) = delete_session(cx).await {
                log::warn!("could not forget the Linear sign-in: {e:#}");
            }
        })
        .detach();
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

    const ALL: [&str; 3] = ["get_issue", "list_issues", "save_comment"];

    #[test]
    fn tools_are_called_with_the_builders_args() {
        let list = json!({"issues": [
            {"id": "u1", "identifier": "ENG-1", "title": "One"},
            {"id": "u2", "identifier": "ENG-2", "title": "Two"}
        ]});
        let one = json!({"id": "u1", "identifier": "ENG-1", "title": "One", "description": "d"});
        let (conn, caller) = conn(
            vec![
                ("list_issues", text(list)),
                ("get_issue", text(one)),
                ("save_comment", text(json!({"success": true}))),
            ],
            &ALL,
        );
        let tickets = futures::executor::block_on(conn.tickets(Some("factory"), None)).unwrap();
        assert_eq!(tickets.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["ENG-1", "ENG-2"]);
        let ticket = futures::executor::block_on(conn.ticket("ENG-1")).unwrap().expect("a ticket");
        assert_eq!(ticket.description, "d");
        futures::executor::block_on(conn.comment("u1", "hi")).unwrap();
        let calls = caller.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                ("list_issues".to_string(), json!({"label": "factory", "limit": 50})),
                ("get_issue".to_string(), json!({"id": "ENG-1", "includeRelations": true})),
                ("save_comment".to_string(), json!({"issueId": "u1", "body": "hi"})),
            ]
        );
    }

    #[test]
    fn a_team_key_also_lists_the_teams_tickets() {
        let list = json!({"issues": [{"id": "MIN-5", "uuid": "u5", "title": "Five"}], "hasNextPage": false});
        let (c, caller) = conn(vec![("list_issues", text(list))], &ALL);
        let found = futures::executor::block_on(search(&c, "factory", "MIN")).unwrap();
        // Each ticket once, though both calls found it.
        assert_eq!(found.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["MIN-5"]);
        let calls = caller.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                ("list_issues".to_string(), json!({"team": "MIN", "limit": 50})),
                ("list_issues".to_string(), json!({"query": "MIN", "limit": 50})),
            ]
        );
        // A ticket number, however typed: the ticket, the team's tickets it
        // starts (MIN-5 while typing MIN-51), and the text search.
        let (c, caller) = conn(
            vec![
                ("get_issue", Ok(CallResult { structured: None, text: "Issue not found".into(), is_error: true })),
                ("list_issues", text(json!({"issues": [
                    {"id": "MIN-51", "uuid": "u51", "title": "Fifty-one"},
                    {"id": "MIN-6", "uuid": "u6", "title": "Six"}
                ]}))),
            ],
            &ALL,
        );
        let found = futures::executor::block_on(search(&c, "factory", "min 5")).unwrap();
        assert_eq!(found.iter().map(|t| t.identifier.as_str()).collect::<Vec<_>>(), ["MIN-51", "MIN-6"]);
        let calls = caller.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                ("get_issue".to_string(), json!({"id": "MIN-5", "includeRelations": true})),
                ("list_issues".to_string(), json!({"team": "MIN", "limit": 50})),
                ("list_issues".to_string(), json!({"query": "min 5", "limit": 50})),
            ]
        );
        // Words with a space are only a text search.
        let (c, caller) = conn(vec![("list_issues", text(json!({"issues": []})))], &ALL);
        futures::executor::block_on(search(&c, "factory", "fix login")).unwrap();
        assert_eq!(caller.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn label_colors_are_read_by_name() {
        let labels = json!({"labels": [{"name": "Bug", "color": "#EB5757"}], "hasNextPage": false});
        let (c, caller) = conn(vec![("list_issue_labels", text(labels))], &["list_issue_labels"]);
        let colors = futures::executor::block_on(c.label_colors()).unwrap();
        assert_eq!(colors, [("Bug".to_string(), 0xEB5757)]);
        assert_eq!(caller.calls.lock().unwrap()[0], ("list_issue_labels".to_string(), json!({"limit": 250})));
    }

    #[test]
    fn only_open_blockers_block() {
        let mut t = picked("MIN-5");
        t.blocked_by = vec![linear::Linked { identifier: "MIN-6".into(), title: "Test 2".into() }];
        let answer = |state: &str| text(json!({"id": "MIN-6", "title": "Test 2", "statusType": state}));
        let (c, caller) = conn(vec![("get_issue", answer("completed"))], &ALL);
        assert!(futures::executor::block_on(c.open_blockers(&t.blocked_by)).unwrap().is_empty());
        assert_eq!(
            caller.calls.lock().unwrap()[0],
            ("get_issue".to_string(), json!({"id": "MIN-6", "fields": ["id", "title", "statusType"]}))
        );
        let (c, _) = conn(vec![("get_issue", answer("started"))], &ALL);
        assert_eq!(futures::executor::block_on(c.open_blockers(&t.blocked_by)).unwrap(), t.blocked_by);
        // Linear won't say: it still blocks.
        let refused = Ok(CallResult { structured: None, text: "Could not find referenced Issue.".into(), is_error: true });
        let (c, _) = conn(vec![("get_issue", refused)], &ALL);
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
        let relations = json!({"id": "MIN-5", "relations": {"blockedBy": [{"id": "MIN-6", "title": "Test 2"}]}});
        let user = json!({"id": "user-1", "avatarUrl": "https://public.linear.app/a.png"});
        let (c, caller) = conn(vec![("get_issue", text(relations)), ("get_user", text(user))], &["get_issue", "get_user"]);
        let blocked = futures::executor::block_on(c.relations("MIN-5")).unwrap();
        assert_eq!(blocked, [linear::Linked { identifier: "MIN-6".into(), title: "Test 2".into() }]);
        let url = futures::executor::block_on(c.avatar_url("user-1")).unwrap();
        assert_eq!(url.as_deref(), Some("https://public.linear.app/a.png"));
        assert_eq!(
            caller.calls.lock().unwrap().clone(),
            [
                ("get_issue".to_string(), json!({"id": "MIN-5", "fields": ["id", "relations"]})),
                ("get_user".to_string(), json!({"query": "user-1"})),
            ]
        );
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
        let (conn, _) = conn(vec![("get_issue", failed)], &ALL);
        match futures::executor::block_on(conn.ticket("ENG-404")) {
            Err(LinearError::Call(reason)) => assert!(reason.contains("Issue not found"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_missing_tool_is_named() {
        let (conn, caller) = conn(vec![], &["get_issue", "list_issues"]);
        match futures::executor::block_on(conn.comment("u1", "hi")) {
            Err(LinearError::MissingTool(name)) => assert_eq!(name, "save_comment"),
            other => panic!("{other:?}"),
        }
        assert!(caller.calls.lock().unwrap().is_empty(), "nothing was called");
    }

    #[test]
    fn an_invalid_token_signs_out() {
        use context_server::oauth::{BearerError, WwwAuthenticate};
        let challenge = |error| WwwAuthenticate { resource_metadata: None, scope: None, error, error_description: None };
        assert!(signed_out(Some(&challenge(Some(BearerError::InvalidToken)))));
        assert!(signed_out(Some(&challenge(None))), "any 401 the token couldn't fix");
        assert!(!signed_out(None));
        // And a call that comes back signed out says so.
        let (conn, _) = conn(vec![("list_issues", Err(LinearError::SignedOut))], &ALL);
        assert_eq!(futures::executor::block_on(conn.tickets(None, Some("x"))), Err(LinearError::SignedOut));
    }

    fn picked(identifier: &str) -> linear::Ticket {
        linear::Ticket {
            id: format!("id-{identifier}"),
            identifier: identifier.into(),
            title: "t".into(),
            description: String::new(),
            url: String::new(),
            labels: vec![],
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
        let question = linear::Event::Question { attempt: 2, text: "Which DB?".into() };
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
}
