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

/// How many tickets the picker lists at most.
const LIST_LIMIT: u32 = 25;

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

    /// The ticket `identifier` in full; `None` when Linear answered with no
    /// ticket.
    pub(crate) async fn ticket(&self, identifier: &str) -> Result<Option<Ticket>, LinearError> {
        let r = self.call(Tool::GetIssue, linear::get_issue_args(identifier)).await?;
        Ok(linear::parse_ticket(r.structured.as_ref(), &r.text))
    }

    /// Post `body` as a comment on the ticket with Linear id `issue_id`.
    pub(crate) async fn comment(&self, issue_id: &str, body: &str) -> Result<(), LinearError> {
        self.call(Tool::CreateComment, linear::create_comment_args(issue_id, body)).await.map(|_| ())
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
pub(crate) async fn connect(cx: &mut AsyncApp) -> Result<LinearConn, LinearError> {
    let session = load_session(cx).await.ok_or(LinearError::SignedOut)?;
    let http = crate::linear_http::linear_http_client();
    let (refreshed_tx, mut refreshed_rx) = futures::channel::mpsc::unbounded::<OAuthSession>();
    cx.spawn(async move |cx| {
        while let Some(session) = refreshed_rx.next().await {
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
    let discovery = oauth::discover(&http, &url, &challenge).await.context("Linear's sign-in could not be found")?;
    let authorize = &discovery.auth_server_metadata.authorization_endpoint;
    if !linear::host_allowed(authorize.scheme(), authorize.host_str().unwrap_or("")) {
        anyhow::bail!("Linear named a sign-in page off linear.app ({authorize}); not opened");
    }
    let resource = oauth::canonical_server_uri(&discovery.resource_metadata.resource);
    let pkce = oauth::generate_pkce_challenge();
    // The state is another PKCE verifier: random, and only this flow knows it.
    let state = oauth::generate_pkce_challenge().verifier;
    let (redirect_uri, callback) = oauth::start_callback_server().context("could not listen for Linear's answer")?;
    let registration = oauth::resolve_client_registration(&http, &discovery, &redirect_uri)
        .await
        .context("Linear did not register openOrchestra")?;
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
    let callback = callback.await.context("Linear's answer could not be read")?;
    if callback.state != state {
        anyhow::bail!("Linear's answer was not for this sign-in");
    }
    let tokens = oauth::exchange_code(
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
    .context("Linear did not complete the sign-in")?;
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

    /// A call came back [`LinearError::SignedOut`]: the saved sign-in no
    /// longer works, so it goes, and Settings says signed out.
    pub(crate) fn linear_signed_out(&mut self, cx: &mut gpui::Context<Self>) {
        self.linear.signed_in = Some(false);
        cx.spawn(async move |_, cx| {
            if let Err(e) = delete_session(cx).await {
                log::warn!("could not forget the Linear sign-in: {e:#}");
            }
        })
        .detach();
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

    const ALL: [&str; 3] = ["get_issue", "list_issues", "create_comment"];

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
                ("create_comment", text(json!({"success": true}))),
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
                ("list_issues".to_string(), json!({"label": "factory", "limit": 25})),
                ("get_issue".to_string(), json!({"id": "ENG-1"})),
                ("create_comment".to_string(), json!({"issueId": "u1", "body": "hi"})),
            ]
        );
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
            Err(LinearError::MissingTool(name)) => assert_eq!(name, "create_comment"),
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
}
