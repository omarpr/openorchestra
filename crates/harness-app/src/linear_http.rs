//! The one HTTP client in the app that reaches the network: Zed's reqwest
//! client, wrapped so it sends only to Linear (`https`, `linear.app` or a
//! subdomain) and follows no redirect. The Linear MCP connection and its
//! OAuth sign-in use it; everything else keeps Zed's blocked client.

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use http_client::{AsyncBody, HttpClient, RedirectPolicy, Request, Response};

/// Sends only to Linear, through `inner`.
pub(crate) struct LinearHttpClient {
    inner: Arc<dyn HttpClient>,
}

impl LinearHttpClient {
    pub(crate) fn wrapping(inner: Arc<dyn HttpClient>) -> Self {
        LinearHttpClient { inner }
    }
}

/// The process's Linear client: one reqwest client, wrapped.
pub(crate) fn linear_http_client() -> Arc<dyn HttpClient> {
    static CLIENT: OnceLock<Arc<dyn HttpClient>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let inner: Arc<dyn HttpClient> = match reqwest_client::ReqwestClient::user_agent("openOrchestra") {
                Ok(client) => Arc::new(client),
                Err(e) => {
                    log::warn!("could not make the Linear HTTP client ({e}); Linear stays unreachable");
                    Arc::new(http_client::BlockedHttpClient::new())
                }
            };
            Arc::new(LinearHttpClient::wrapping(inner))
        })
        .clone()
}

impl HttpClient for LinearHttpClient {
    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        self.inner.proxy()
    }

    fn send(&self, mut req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let uri = req.uri();
        let (scheme, host) = (uri.scheme_str().unwrap_or(""), uri.host().unwrap_or(""));
        if !linear::host_allowed(scheme, host) {
            let refused = anyhow::anyhow!("refusing to reach {scheme}://{host}: only linear.app is allowed");
            return Box::pin(async move { Err(refused) });
        }
        // A redirect could lead anywhere: none is followed.
        req.extensions_mut().insert(RedirectPolicy::NoFollow);
        self.inner.send(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records what reached it and answers 200.
    struct Recorder(Mutex<Vec<(String, Option<RedirectPolicy>)>>);

    impl HttpClient for Recorder {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(
            &self,
            req: Request<AsyncBody>,
        ) -> futures::future::BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let policy = req.extensions().get::<RedirectPolicy>().cloned();
            self.0.lock().unwrap().push((req.uri().to_string(), policy));
            Box::pin(async { Ok(Response::builder().status(200).body(AsyncBody::empty())?) })
        }
    }

    fn get(client: &LinearHttpClient, url: &str) -> anyhow::Result<Response<AsyncBody>> {
        let req = Request::builder()
            .uri(url)
            .body(AsyncBody::empty())
            .unwrap();
        futures::executor::block_on(client.send(req))
    }

    #[test]
    fn refuses_other_hosts() {
        let inner = Arc::new(Recorder(Mutex::new(Vec::new())));
        let client = LinearHttpClient::wrapping(inner.clone());
        for url in [
            "https://example.com/x",
            "http://mcp.linear.app/mcp",
            "https://linear.app.evil.com/",
            "https://evil-linear.app/",
        ] {
            let refused = match get(&client, url) {
                Ok(_) => panic!("{url} was sent"),
                Err(e) => e.to_string(),
            };
            assert!(refused.contains("only linear.app is allowed"), "{url}: {refused}");
        }
        assert!(inner.0.lock().unwrap().is_empty(), "nothing was sent");
        // Linear's own hosts go through, never following a redirect.
        assert!(get(&client, "https://mcp.linear.app/mcp").is_ok());
        assert!(get(&client, "https://linear.app/.well-known/oauth-authorization-server").is_ok());
        let sent = inner.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|(_, policy)| matches!(policy, Some(RedirectPolicy::NoFollow))), "{:?}", sent.len());
    }
}
