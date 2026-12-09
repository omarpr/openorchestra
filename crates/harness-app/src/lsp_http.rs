//! Allow-listed HTTP client for Zed's language-server and managed-Node downloads.
//!
//! openOrchestra keeps Zed's telemetry, collab, and auto-update traffic blocked
//! (`BlockedHttpClient` used to block everything), but blocking every outbound
//! request also stopped Zed from:
//! - downloading its managed Node.js runtime (`nodejs.org`) when a user has no
//!   system Node or has Node < 22 (breaking `vtsls` / TypeScript and every other
//!   Node-based LSP), and
//! - fetching GitHub-release language servers (`eslint`, `rust-analyzer`,
//!   `gopls`, `ruff`, `ty`, `clangd`, …) when they are not already on `PATH`.
//!
//! Like [`crate::linear_http`], this wraps Zed's reqwest client so only HTTPS
//! `GET`/`HEAD` requests to the exact download hosts Zed's language adapters
//! and `node_runtime` use are permitted, re-checking every redirect hop against
//! the same allow-list.

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use http_client::{
    AsyncBody, HttpClient, Method, RedirectPolicy, Request, Response, StatusCode, Uri, http,
};

/// Maximum redirect hops followed while downloading a server archive.
const MAX_REDIRECTS: usize = 5;

/// Hosts Zed's `node_runtime` and built-in `languages` adapters download from.
const ALLOWED_HOSTS: &[&str] = &[
    "nodejs.org",
    "api.github.com",
    "github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Whether `scheme` and `host` are permitted for language-server or Node downloads.
pub(crate) fn host_allowed(scheme: &str, host: &str) -> bool {
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    ALLOWED_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

/// Sends only allow-listed HTTPS `GET`/`HEAD` requests through `inner`,
/// validating every redirect hop against [`host_allowed`].
pub(crate) struct LspHttpClient {
    inner: Arc<dyn HttpClient>,
}

impl LspHttpClient {
    pub(crate) fn wrapping(inner: Arc<dyn HttpClient>) -> Self {
        Self { inner }
    }
}

/// The process's LSP/Node download client: one reqwest client, wrapped.
pub(crate) fn lsp_http_client() -> Arc<dyn HttpClient> {
    static CLIENT: OnceLock<Arc<dyn HttpClient>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let inner: Arc<dyn HttpClient> =
                match reqwest_client::ReqwestClient::user_agent("openOrchestra") {
                    Ok(client) => Arc::new(client),
                    Err(e) => {
                        log::warn!(
                            "could not make the LSP HTTP client ({e}); automatic LSP downloads stay off"
                        );
                        Arc::new(http_client::BlockedHttpClient::new())
                    }
                };
            Arc::new(LspHttpClient::wrapping(inner))
        })
        .clone()
}

fn validate_request(req: &Request<AsyncBody>) -> anyhow::Result<()> {
    let method = req.method();
    if method != Method::GET && method != Method::HEAD {
        anyhow::bail!("refusing {method} request on LSP download client");
    }
    let uri = req.uri();
    let scheme = uri.scheme_str().unwrap_or("");
    let host = uri.host().unwrap_or("");
    if !host_allowed(scheme, host) {
        anyhow::bail!(
            "refusing to reach {scheme}://{host}: only language-server download hosts are allowed"
        );
    }
    Ok(())
}

fn redirect_target(current: &Uri, location: &str) -> anyhow::Result<Uri> {
    let base = http_client::Url::parse(&current.to_string())?;
    let resolved = base.join(location)?;
    let uri: Uri = resolved.as_str().parse()?;
    Ok(uri)
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn redirect_budget(policy: Option<&RedirectPolicy>) -> usize {
    match policy {
        None | Some(RedirectPolicy::NoFollow) => 0,
        Some(RedirectPolicy::FollowLimit(limit)) => (*limit as usize).min(MAX_REDIRECTS),
        Some(RedirectPolicy::FollowAll) => MAX_REDIRECTS,
    }
}

impl HttpClient for LspHttpClient {
    fn user_agent(&self) -> Option<&http::HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        self.inner.proxy()
    }

    fn send(
        &self,
        mut req: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        if let Err(err) = validate_request(&req) {
            return Box::pin(async move { Err(err) });
        }

        let max_hops = redirect_budget(req.extensions().get::<RedirectPolicy>());
        let method = req.method().clone();
        let mut current_uri = req.uri().clone();
        let headers = req.headers().clone();
        let inner = self.inner.clone();

        // Always disable automatic redirects on the inner client so every hop
        // is validated against `host_allowed` before being followed.
        req.extensions_mut().insert(RedirectPolicy::NoFollow);

        Box::pin(async move {
            let mut response = inner.send(req).await?;
            let mut hops = 0;

            while hops < max_hops && is_redirect(response.status()) {
                let Some(location) = response
                    .headers()
                    .get(http::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    break;
                };
                let next_uri = redirect_target(&current_uri, location)?;
                let next_scheme = next_uri.scheme_str().unwrap_or("");
                let next_host = next_uri.host().unwrap_or("");
                if !host_allowed(next_scheme, next_host) {
                    anyhow::bail!(
                        "refusing redirect to {next_scheme}://{next_host}: only language-server download hosts are allowed"
                    );
                }

                let same_host = current_uri
                    .host()
                    .is_some_and(|h| h.eq_ignore_ascii_case(next_host));
                let mut builder = Request::builder().method(method.clone()).uri(next_uri.clone());
                for (name, value) in &headers {
                    // Never forward credentials across hosts.
                    if !same_host
                        && (name == http::header::AUTHORIZATION || name == http::header::COOKIE)
                    {
                        continue;
                    }
                    builder = builder.header(name, value);
                }
                let mut next_req = builder.body(AsyncBody::empty())?;
                next_req.extensions_mut().insert(RedirectPolicy::NoFollow);

                current_uri = next_uri;
                hops += 1;
                response = inner.send(next_req).await?;
            }

            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct StubClient {
        seen: Mutex<Vec<(String, Option<RedirectPolicy>)>>,
        responses: Mutex<VecDeque<Response<AsyncBody>>>,
    }

    impl StubClient {
        fn ok_only() -> Self {
            Self {
                seen: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::new()),
            }
        }

        fn with_responses(responses: Vec<Response<AsyncBody>>) -> Self {
            Self {
                seen: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }
    }

    impl HttpClient for StubClient {
        fn user_agent(&self) -> Option<&http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(
            &self,
            req: Request<AsyncBody>,
        ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let policy = req.extensions().get::<RedirectPolicy>().cloned();
            self.seen
                .lock()
                .unwrap()
                .push((req.uri().to_string(), policy));
            let resp = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Response::builder().status(200).body(AsyncBody::empty()).unwrap());
            Box::pin(async move { Ok(resp) })
        }
    }

    fn send_get(
        client: &LspHttpClient,
        url: &str,
        policy: RedirectPolicy,
    ) -> anyhow::Result<Response<AsyncBody>> {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri(url)
            .body(AsyncBody::empty())
            .unwrap();
        req.extensions_mut().insert(policy);
        futures::executor::block_on(client.send(req))
    }

    #[test]
    fn refuses_telemetry_non_https_post_and_unknown_hosts() {
        let inner = Arc::new(StubClient::ok_only());
        let client = LspHttpClient::wrapping(inner.clone());

        for url in [
            "http://localhost/telemetry",
            "https://zed.dev/api/telemetry",
            "https://example.com/file.tar.gz",
            "http://nodejs.org/dist/v24.22.1/node.tar.gz",
            "https://github.com.evil.com/release.tar.gz",
            "https://evil-nodejs.org/dist/node.tar.gz",
        ] {
            let err = match send_get(&client, url, RedirectPolicy::FollowAll) {
                Ok(_) => panic!("{url} should have been refused"),
                Err(e) => e,
            };
            assert!(
                err.to_string().contains("only language-server download hosts are allowed"),
                "{url}: {err}"
            );
        }

        let post = Request::builder()
            .method(Method::POST)
            .uri("https://api.github.com/repos/rust-lang/rust-analyzer/releases")
            .body(AsyncBody::empty())
            .unwrap();
        let err = match futures::executor::block_on(client.send(post)) {
            Ok(_) => panic!("POST should have been refused"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("refusing POST"));

        assert!(inner.seen.lock().unwrap().is_empty(), "blocked requests must never reach inner");
    }

    #[test]
    fn allows_official_download_hosts_and_follows_allowed_redirects() {
        let redirect = Response::builder()
            .status(StatusCode::FOUND)
            .header(
                http::header::LOCATION,
                "https://release-assets.githubusercontent.com/asset.tar.gz",
            )
            .body(AsyncBody::empty())
            .unwrap();
        let ok = Response::builder()
            .status(StatusCode::OK)
            .body(AsyncBody::empty())
            .unwrap();
        let inner = Arc::new(StubClient::with_responses(vec![redirect, ok]));
        let client = LspHttpClient::wrapping(inner.clone());

        let resp = send_get(
            &client,
            "https://github.com/microsoft/vscode-eslint/archive/refs/tags/release%2F3.0.24.tar.gz",
            RedirectPolicy::FollowAll,
        )
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let seen = inner.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[1].0,
            "https://release-assets.githubusercontent.com/asset.tar.gz"
        );
        assert!(
            seen.iter()
                .all(|(_, policy)| matches!(policy, Some(RedirectPolicy::NoFollow))),
            "inner client must never follow redirects on its own"
        );
    }

    #[test]
    fn rejects_redirect_to_disallowed_host() {
        let redirect = Response::builder()
            .status(StatusCode::FOUND)
            .header(http::header::LOCATION, "https://evil.example.com/payload")
            .body(AsyncBody::empty())
            .unwrap();
        let inner = Arc::new(StubClient::with_responses(vec![redirect]));
        let client = LspHttpClient::wrapping(inner.clone());

        let err = match send_get(
            &client,
            "https://github.com/rust-lang/rust-analyzer/releases/download/latest/ra.gz",
            RedirectPolicy::FollowAll,
        ) {
            Ok(_) => panic!("redirect to evil.example.com should have been refused"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("refusing redirect"));
        assert_eq!(inner.seen.lock().unwrap().len(), 1);
    }
}
