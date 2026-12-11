//! The Linear sign-in: the app's own token provider ([`LinearTokens`]),
//! when a failed call means Linear ended the sign-in ([`classify`]), and
//! the record that remembers the user signed in ([`SignInRecord`]), so the
//! app can say so when the sign-in is gone.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use context_server::oauth::{self, OAuthSession, OAuthTokenProvider, WwwAuthenticate};
use futures::future::BoxFuture;

/// Why the sign-in is gone when the app only knows the entry went.
pub(crate) const REMOVED_ELSEWHERE: &str = "the Keychain entry was removed outside this app";

/// The OAuth errors that mean Linear no longer takes the sign-in. Any other
/// failure to renew it may pass, so the sign-in is kept.
const REJECTIONS: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];

/// Which saved sign-in a session is: its refresh token, else its access
/// token. Never shown or logged.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionKey(String);

impl SessionKey {
    pub(crate) fn of(session: &OAuthSession) -> Self {
        match &session.tokens.refresh_token {
            Some(refresh) => SessionKey(format!("refresh:{refresh}")),
            None => SessionKey(format!("access:{}", session.tokens.access_token)),
        }
    }
}

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKey([redacted])")
    }
}

/// How one attempt to renew the sign-in went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// Linear gave new tokens, for this session.
    Refreshed(SessionKey),
    /// Another instance had saved a newer sign-in: this one took it.
    Adopted(SessionKey),
    /// Linear refused the refresh token (an OAuth error code).
    Rejected { code: String, key: SessionKey },
    /// The session has no refresh token to renew it with.
    NoRefreshToken(SessionKey),
    /// The saved sign-in is gone: nothing was renewed or saved.
    Gone,
    /// Linear couldn't be reached or answered oddly: try again later.
    Transient(String),
}

impl Refresh {
    /// Whether the call should be sent again with the new token.
    fn renewed(&self) -> bool {
        matches!(self, Refresh::Refreshed(_) | Refresh::Adopted(_))
    }
}

/// What a failed call means for the sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Linear ended the sign-in: why, and which saved session it refused
    /// (`None` when there was none to refuse).
    SignedOut { reason: String, rejected: Option<SessionKey> },
    /// The sign-in is kept: the call can be tried again.
    Call(String),
}

/// What a call that failed with `challenge` (Linear's 401, if it answered
/// one) means, given the renewal that came last (`last`) and how many
/// renewals finished while the call ran (`attempts`). `None` when it wasn't
/// about the sign-in at all.
///
/// Only Linear ending the sign-in signs out: a refused refresh token, a
/// session with none, or a 401 right after a fresh renewal that was this
/// call's own. Anything else keeps the sign-in.
pub(crate) fn classify(challenge: Option<&WwwAuthenticate>, attempts: u64, last: Option<&Refresh>) -> Option<Failure> {
    challenge?;
    let signed_out = |reason: &str, rejected: Option<&SessionKey>| Failure::SignedOut {
        reason: reason.to_string(),
        rejected: rejected.cloned(),
    };
    Some(match last {
        Some(Refresh::Rejected { code, key }) => signed_out(&format!("Linear ended the sign-in ({code})"), Some(key)),
        Some(Refresh::NoRefreshToken(key)) => signed_out("Linear refused the sign-in and it can't be renewed", Some(key)),
        Some(Refresh::Gone) => signed_out(REMOVED_ELSEWHERE, None),
        Some(Refresh::Refreshed(key) | Refresh::Adopted(key)) if attempts == 1 => {
            signed_out("Linear refused the renewed sign-in", Some(key))
        }
        Some(Refresh::Refreshed(_) | Refresh::Adopted(_)) | None => {
            Failure::Call("Linear asked for the sign-in again while it was being renewed. Try again.".to_string())
        }
        Some(Refresh::Transient(why)) => Failure::Call(format!("Couldn't renew the Linear sign-in ({why}). Try again.")),
    })
}

/// Where the saved sign-in lives (the Keychain, or a fake in tests).
pub(crate) trait SessionStore: Send + Sync {
    /// The saved sign-in: `Ok(None)` when there is none, `Err` when it
    /// exists but can't be read.
    fn load(&self) -> BoxFuture<'static, Result<Option<OAuthSession>, String>>;
    /// Save a renewed sign-in (skipped once the sign-in it belongs to ended).
    fn save(&self, session: OAuthSession) -> BoxFuture<'static, Result<(), String>>;
}

/// The renewals so far: how many finished, and how the last one went.
#[derive(Debug, Default)]
struct RefreshLog {
    generation: u64,
    last: Option<Refresh>,
}

/// The app's token provider for Linear, one per sign-in and shared by all
/// its connections. One renewal runs at a time: a caller that waited for
/// one under way takes its result instead of renewing again with the same
/// refresh token. Before renewing it re-reads the saved sign-in, so a newer
/// one another instance saved is taken, not overwritten.
pub(crate) struct LinearTokens {
    session: Mutex<OAuthSession>,
    http: Arc<dyn http_client::HttpClient>,
    store: Arc<dyn SessionStore>,
    renewing: futures::lock::Mutex<()>,
    log: Mutex<RefreshLog>,
    /// The sign-in ([`super::linear::SignInEpoch`]) it belongs to.
    epoch: u64,
}

impl LinearTokens {
    pub(crate) fn new(
        session: OAuthSession,
        http: Arc<dyn http_client::HttpClient>,
        store: Arc<dyn SessionStore>,
        epoch: u64,
    ) -> Self {
        LinearTokens {
            session: Mutex::new(session),
            http,
            store,
            renewing: futures::lock::Mutex::new(()),
            log: Mutex::new(RefreshLog::default()),
            epoch,
        }
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// How many renewals have finished.
    pub(crate) fn generation(&self) -> u64 {
        self.log.lock().unwrap().generation
    }

    /// How many renewals have finished, and how the last one went.
    pub(crate) fn last_refresh(&self) -> (u64, Option<Refresh>) {
        let log = self.log.lock().unwrap();
        (log.generation, log.last.clone())
    }

    /// Renew once: take a newer saved sign-in, else ask Linear.
    async fn renew(&self) -> Refresh {
        let mine = self.session.lock().unwrap().clone();
        match self.store.load().await {
            Ok(None) => return Refresh::Gone,
            Ok(Some(saved)) if SessionKey::of(&saved) != SessionKey::of(&mine) => {
                let key = SessionKey::of(&saved);
                *self.session.lock().unwrap() = saved;
                return Refresh::Adopted(key);
            }
            Ok(Some(_)) => {}
            // Renewing the one in memory may still work; a read error is
            // never a reason to drop the sign-in.
            Err(e) => log::warn!("couldn't re-read the Linear sign-in before renewing it ({e})"),
        }
        let Some(refresh_token) = mine.tokens.refresh_token.clone() else {
            return Refresh::NoRefreshToken(SessionKey::of(&mine));
        };
        let renewed = oauth::refresh_tokens(
            &self.http,
            &mine.token_endpoint,
            &refresh_token,
            &mine.client_registration.client_id,
            &oauth::canonical_server_uri(&mine.resource),
            mine.client_registration.client_secret.as_deref(),
        )
        .await;
        match renewed {
            Ok(mut tokens) => {
                if tokens.refresh_token.is_none() {
                    tokens.refresh_token = Some(refresh_token);
                }
                let session = {
                    let mut session = self.session.lock().unwrap();
                    session.tokens = tokens;
                    session.clone()
                };
                let key = SessionKey::of(&session);
                if let Err(e) = self.store.save(session).await {
                    log::warn!("couldn't save the renewed Linear sign-in ({e})");
                }
                Refresh::Refreshed(key)
            }
            Err(e) => match e.downcast_ref::<oauth::OAuthTokenError>() {
                Some(refused) if REJECTIONS.contains(&refused.error.as_str()) => {
                    Refresh::Rejected { code: refused.error.clone(), key: SessionKey::of(&mine) }
                }
                _ => Refresh::Transient(format!("{e:#}")),
            },
        }
    }
}

/// Whether `tokens` expire within 30 seconds (Zed's margin).
fn expired(tokens: &oauth::OAuthTokens) -> bool {
    tokens
        .expires_at
        .is_some_and(|at| SystemTime::now().checked_add(Duration::from_secs(30)).is_some_and(|soon| at <= soon))
}

#[async_trait::async_trait]
impl OAuthTokenProvider for LinearTokens {
    fn access_token(&self) -> Option<String> {
        let session = self.session.lock().unwrap();
        (!expired(&session.tokens)).then(|| session.tokens.access_token.clone())
    }

    async fn try_refresh(&self) -> anyhow::Result<bool> {
        let seen = self.generation();
        let _one_at_a_time = self.renewing.lock().await;
        {
            let log = self.log.lock().unwrap();
            if log.generation != seen {
                // Renewed while this caller waited: its result serves.
                return Ok(log.last.as_ref().is_some_and(Refresh::renewed));
            }
        }
        let outcome = self.renew().await;
        match &outcome {
            Refresh::Rejected { code, .. } => log::warn!("Linear refused to renew the sign-in ({code})"),
            Refresh::Transient(why) => log::warn!("couldn't renew the Linear sign-in ({why})"),
            Refresh::Gone => log::warn!("the Linear sign-in is gone ({REMOVED_ELSEWHERE})"),
            Refresh::NoRefreshToken(_) => log::warn!("the Linear sign-in has no refresh token"),
            Refresh::Refreshed(_) | Refresh::Adopted(_) => {}
        }
        let renewed = outcome.renewed();
        let mut log = self.log.lock().unwrap();
        log.generation += 1;
        log.last = Some(outcome);
        Ok(renewed)
    }
}

/// After Linear refused session `rejected`, what to do with the saved
/// sign-in, as re-read (`saved`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterRejection {
    /// It is still the refused one: delete it.
    Delete,
    /// It is another (another instance renewed or signed in): keep it.
    Adopt,
    /// There is none any more.
    AlreadyGone,
    /// It can't be read: left as it is.
    Unreadable(String),
}

pub(crate) fn after_rejection(
    saved: &Result<Option<OAuthSession>, String>,
    rejected: Option<&SessionKey>,
) -> AfterRejection {
    match saved {
        Err(e) => AfterRejection::Unreadable(e.clone()),
        Ok(None) => AfterRejection::AlreadyGone,
        Ok(Some(saved)) if rejected == Some(&SessionKey::of(saved)) => AfterRejection::Delete,
        Ok(Some(_)) => AfterRejection::Adopt,
    }
}

/// How a sign-in ended, as the record keeps it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Ended {
    pub(crate) reason: String,
    /// When, RFC 3339.
    pub(crate) at: String,
    /// Whether the toast said so already (once per ending).
    #[serde(default)]
    pub(crate) announced: bool,
}

/// `~/.openorchestra/linear-sign-in.json`: whether the user signed in to
/// Linear, and how that sign-in ended if Linear or something else ended
/// it. No tokens. Its own file, as an older build rewrites `prefs.json`
/// without fields it doesn't know.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SignInRecord {
    #[serde(default)]
    pub(crate) signed_in: bool,
    #[serde(default)]
    pub(crate) ended: Option<Ended>,
}

impl SignInRecord {
    pub(crate) fn signed_in() -> Self {
        SignInRecord { signed_in: true, ended: None }
    }

    pub(crate) fn signed_out() -> Self {
        SignInRecord { signed_in: false, ended: None }
    }
}

pub(crate) fn record_path(data_dir: &Path) -> PathBuf {
    data_dir.join("linear-sign-in.json")
}

/// The record: a missing or unreadable file is no record.
pub(crate) fn read_record(path: &Path) -> SignInRecord {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Write the record (private, and atomic: a temp file renamed).
pub(crate) fn write_record(path: &Path, record: &SignInRecord) {
    let written = serde_json::to_vec_pretty(record)
        .map_err(std::io::Error::other)
        .and_then(|json| crate::state_files::write_private(path, &json));
    if let Err(e) = written {
        log::warn!("could not save {}: {e}", path.display());
    }
}

/// What the Keychain holds for the sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Keychain {
    Present,
    Missing,
    Unreadable(String),
}

impl Keychain {
    pub(crate) fn of(read: &Result<Option<OAuthSession>, String>) -> Self {
        match read {
            Ok(Some(_)) => Keychain::Present,
            Ok(None) => Keychain::Missing,
            Err(e) => Keychain::Unreadable(e.clone()),
        }
    }
}

/// Where the sign-in stands, from the record and the Keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    SignedIn,
    /// The user was signed in and the sign-in is gone: warn, and raise the
    /// toast when `toast`.
    Gone { ended: Ended, toast: bool },
    /// Never signed in, or signed out on purpose: no warning.
    SignedOut,
    /// The entry is there but can't be read: nothing is deleted.
    Unreadable(String),
}

/// Where the sign-in stands (launch, and each time New Task opens), and
/// the record to write when it changed. `now` dates an ending first seen
/// here.
pub(crate) fn standing(record: &SignInRecord, keychain: &Keychain, now: &str) -> (Standing, Option<SignInRecord>) {
    let changed = |new: SignInRecord| (new != *record).then_some(new);
    match keychain {
        Keychain::Present => (Standing::SignedIn, changed(SignInRecord::signed_in())),
        Keychain::Missing if record.signed_in => {
            let ended = record.ended.clone().unwrap_or_else(|| Ended {
                reason: REMOVED_ELSEWHERE.to_string(),
                at: now.to_string(),
                announced: false,
            });
            let toast = !ended.announced;
            let announced = Ended { announced: true, ..ended.clone() };
            let write = changed(SignInRecord { signed_in: true, ended: Some(announced) });
            (Standing::Gone { ended, toast }, write)
        }
        Keychain::Missing => (Standing::SignedOut, None),
        Keychain::Unreadable(e) => (Standing::Unreadable(e.clone()), None),
    }
}

/// The toast for a sign-in that ended (`also` adds what it cost).
pub(crate) fn ended_toast(reason: &str, also: Option<&str>) -> String {
    match also {
        Some(also) => format!("Signed out of Linear ({reason}). {also} Sign in again in Settings → Factory."),
        None => format!("Signed out of Linear ({reason}). Sign in again in Settings → Factory."),
    }
}

/// `at` (RFC 3339) in local time, for Settings: `Dec 11 at 18:14`.
pub(crate) fn ended_at_label(at: &str) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    Some(at.with_timezone(&chrono::Local).format("%b %-d at %H:%M").to_string())
}

pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use context_server::oauth::{OAuthClientRegistration, OAuthTokens};
    use futures::FutureExt as _;
    use http_client::{AsyncBody, HttpClient, Request, Response};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn challenge() -> WwwAuthenticate {
        WwwAuthenticate { resource_metadata: None, scope: None, error: None, error_description: None }
    }

    fn session(refresh: Option<&str>, access: &str) -> OAuthSession {
        OAuthSession {
            token_endpoint: url::Url::parse("https://mcp.linear.app/token").unwrap(),
            resource: url::Url::parse("https://mcp.linear.app/mcp").unwrap(),
            client_registration: OAuthClientRegistration { client_id: "client".into(), client_secret: None },
            tokens: OAuthTokens {
                access_token: access.into(),
                refresh_token: refresh.map(str::to_string),
                expires_at: None,
            },
        }
    }

    fn key(refresh: &str) -> SessionKey {
        SessionKey::of(&session(Some(refresh), "a"))
    }

    #[test]
    fn a_refresh_that_could_not_reach_linear_keeps_the_sign_in() {
        let failed = classify(Some(&challenge()), 1, Some(&Refresh::Transient("timed out".into())));
        assert_eq!(failed, Some(Failure::Call("Couldn't renew the Linear sign-in (timed out). Try again.".into())));
    }

    #[test]
    fn only_linear_ending_the_sign_in_signs_out() {
        let c = Some(challenge());
        let c = c.as_ref();
        // Not about the sign-in.
        assert_eq!(classify(None, 1, Some(&Refresh::Rejected { code: "invalid_grant".into(), key: key("r") })), None);
        // Refused refresh token: signed out, naming the code and the session.
        assert_eq!(
            classify(c, 1, Some(&Refresh::Rejected { code: "invalid_grant".into(), key: key("r") })),
            Some(Failure::SignedOut { reason: "Linear ended the sign-in (invalid_grant)".into(), rejected: Some(key("r")) })
        );
        // No refresh token to renew with.
        let no_refresh = SessionKey::of(&session(None, "a"));
        assert!(matches!(
            classify(c, 1, Some(&Refresh::NoRefreshToken(no_refresh))),
            Some(Failure::SignedOut { rejected: Some(_), .. })
        ));
        // The entry went: nothing to delete.
        assert_eq!(
            classify(c, 1, Some(&Refresh::Gone)),
            Some(Failure::SignedOut { reason: REMOVED_ELSEWHERE.into(), rejected: None })
        );
        // A 401 right after this call's own renewal.
        assert_eq!(
            classify(c, 1, Some(&Refresh::Refreshed(key("new")))),
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(key("new")) })
        );
        // The renewal may have been another call's: kept.
        assert!(matches!(classify(c, 2, Some(&Refresh::Refreshed(key("new")))), Some(Failure::Call(_))));
        assert!(matches!(classify(c, 0, Some(&Refresh::Adopted(key("new")))), Some(Failure::Call(_))));
        // A challenge with no renewal at all: kept.
        assert!(matches!(classify(c, 0, None), Some(Failure::Call(_))));
    }

    #[test]
    fn a_rejection_deletes_only_the_refused_session() {
        let refused = key("old");
        assert_eq!(after_rejection(&Ok(Some(session(Some("old"), "a"))), Some(&refused)), AfterRejection::Delete);
        // Another instance renewed it: kept.
        assert_eq!(after_rejection(&Ok(Some(session(Some("newer"), "b"))), Some(&refused)), AfterRejection::Adopt);
        // Signed in again elsewhere after the entry went.
        assert_eq!(after_rejection(&Ok(Some(session(Some("x"), "a"))), None), AfterRejection::Adopt);
        assert_eq!(after_rejection(&Ok(None), Some(&refused)), AfterRejection::AlreadyGone);
        // Unreadable: never deleted.
        assert_eq!(
            after_rejection(&Err("bad json".into()), Some(&refused)),
            AfterRejection::Unreadable("bad json".into())
        );
    }

    #[test]
    fn tokens_are_never_shown() {
        let shown = format!("{:?}", Refresh::Rejected { code: "invalid_grant".into(), key: key("secret-refresh") });
        assert!(!shown.contains("secret-refresh"), "{shown}");
    }

    const NOW: &str = "2026-12-11T23:14:32Z";

    #[test]
    fn the_standing_table() {
        let none = SignInRecord::default();
        let was_in = SignInRecord::signed_in();
        // Record yes, entry present: signed in, nothing written.
        assert_eq!(standing(&was_in, &Keychain::Present, NOW), (Standing::SignedIn, None));
        // Record yes, entry missing: gone, the toast once, the record says it was.
        let (now, write) = standing(&was_in, &Keychain::Missing, NOW);
        let ended = Ended { reason: REMOVED_ELSEWHERE.into(), at: NOW.into(), announced: false };
        assert_eq!(now, Standing::Gone { ended: ended.clone(), toast: true });
        let written = write.expect("the ending is recorded");
        assert_eq!(written.ended, Some(Ended { announced: true, ..ended.clone() }));
        assert!(written.signed_in, "still a warning, not a deliberate sign-out");
        // Next time: the warning stays, no toast, nothing to write.
        assert_eq!(
            standing(&written, &Keychain::Missing, "later"),
            (Standing::Gone { ended: Ended { announced: true, ..ended }, toast: false }, None)
        );
        // Record no (or none), entry present: signed in, recorded quietly.
        assert_eq!(standing(&none, &Keychain::Present, NOW), (Standing::SignedIn, Some(SignInRecord::signed_in())));
        assert_eq!(
            standing(&SignInRecord::signed_out(), &Keychain::Present, NOW),
            (Standing::SignedIn, Some(SignInRecord::signed_in()))
        );
        // Signed in again elsewhere after an ending: the warning clears.
        assert_eq!(standing(&written, &Keychain::Present, NOW), (Standing::SignedIn, Some(SignInRecord::signed_in())));
        // Record no, entry missing: signed out, no warning.
        assert_eq!(standing(&none, &Keychain::Missing, NOW), (Standing::SignedOut, None));
        assert_eq!(standing(&SignInRecord::signed_out(), &Keychain::Missing, NOW), (Standing::SignedOut, None));
        // Unreadable: neither, and nothing written.
        assert_eq!(
            standing(&was_in, &Keychain::Unreadable("bad".into()), NOW),
            (Standing::Unreadable("bad".into()), None)
        );
        // An ending this app recorded keeps its own reason.
        let mine = SignInRecord {
            signed_in: true,
            ended: Some(Ended { reason: "Linear ended the sign-in (invalid_grant)".into(), at: NOW.into(), announced: true }),
        };
        let (now, write) = standing(&mine, &Keychain::Missing, "later");
        assert_eq!(now, Standing::Gone { ended: mine.ended.clone().unwrap(), toast: false });
        assert_eq!(write, None);
    }

    #[test]
    fn the_record_round_trips_and_a_bad_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(&dir.path().join(".openorchestra"));
        assert_eq!(read_record(&path), SignInRecord::default(), "missing");
        let record = SignInRecord {
            signed_in: true,
            ended: Some(Ended { reason: "Linear ended the sign-in (invalid_grant)".into(), at: NOW.into(), announced: true }),
        };
        write_record(&path, &record);
        assert_eq!(read_record(&path), record);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("token"), "{text}");
        // No temp file left beside it.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from("linear-sign-in.json")]);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(read_record(&path), SignInRecord::default(), "corrupt");
        // A deliberate sign-out leaves no warning behind.
        write_record(&path, &SignInRecord::signed_out());
        assert_eq!(standing(&read_record(&path), &Keychain::Missing, NOW).0, Standing::SignedOut);
    }

    #[test]
    fn the_toast_and_the_time_read_well() {
        assert_eq!(
            ended_toast("Linear ended the sign-in (invalid_grant)", None),
            "Signed out of Linear (Linear ended the sign-in (invalid_grant)). Sign in again in Settings → Factory."
        );
        assert_eq!(
            ended_toast(REMOVED_ELSEWHERE, Some("MIN-5 didn't get its comment.")),
            "Signed out of Linear (the Keychain entry was removed outside this app). MIN-5 didn't get its comment. Sign in again in Settings → Factory."
        );
        assert!(ended_at_label(NOW).is_some_and(|l| l.contains(" at ")));
        assert_eq!(ended_at_label("yesterday"), None);
        assert!(ended_at_label(&now_rfc3339()).is_some());
    }

    /// A saved sign-in in memory, counting reads and saves.
    struct FakeStore {
        saved: Mutex<Result<Option<OAuthSession>, String>>,
        saves: AtomicUsize,
    }

    impl FakeStore {
        fn holding(session: Option<OAuthSession>) -> Arc<Self> {
            Arc::new(FakeStore { saved: Mutex::new(Ok(session)), saves: AtomicUsize::new(0) })
        }

        fn refresh_token(&self) -> Option<String> {
            self.saved.lock().unwrap().clone().ok().flatten().and_then(|s| s.tokens.refresh_token)
        }
    }

    impl SessionStore for FakeStore {
        fn load(&self) -> BoxFuture<'static, Result<Option<OAuthSession>, String>> {
            let saved = self.saved.lock().unwrap().clone();
            async move { saved }.boxed()
        }
        fn save(&self, session: OAuthSession) -> BoxFuture<'static, Result<(), String>> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            *self.saved.lock().unwrap() = Ok(Some(session));
            async { Ok(()) }.boxed()
        }
    }

    /// Linear's token endpoint: answers each request with `answer` after
    /// yielding once (so two renewals really overlap), counting requests.
    struct FakeLinear {
        answer: Box<dyn Fn() -> anyhow::Result<(u16, String)> + Send + Sync>,
        requests: AtomicUsize,
    }

    impl HttpClient for FakeLinear {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, _req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            let answer = (self.answer)();
            async move {
                let mut yielded = false;
                futures::future::poll_fn(|cx| {
                    if yielded {
                        std::task::Poll::Ready(())
                    } else {
                        yielded = true;
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                })
                .await;
                let (status, body) = answer?;
                Ok(Response::builder().status(status).body(AsyncBody::from(body))?)
            }
            .boxed()
        }
    }

    fn linear(answer: impl Fn() -> anyhow::Result<(u16, String)> + Send + Sync + 'static) -> Arc<FakeLinear> {
        Arc::new(FakeLinear { answer: Box::new(answer), requests: AtomicUsize::new(0) })
    }

    fn tokens(store: &Arc<FakeStore>, http: &Arc<FakeLinear>, session: OAuthSession) -> LinearTokens {
        LinearTokens::new(session, http.clone(), store.clone(), 7)
    }

    fn renewed() -> anyhow::Result<(u16, String)> {
        Ok((200, r#"{"access_token":"a2","refresh_token":"r2","token_type":"Bearer","expires_in":3600}"#.into()))
    }

    #[test]
    fn a_network_error_is_transient() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(|| Err(anyhow::anyhow!("connection reset")));
        let t = tokens(&store, &http, s);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert!(matches!(t.last_refresh(), (1, Some(Refresh::Transient(why))) if why.contains("connection reset")));
        // A server error too.
        let s = session(Some("r1"), "a1");
        let http = linear(|| Ok((503, "busy".into())));
        let t = tokens(&store, &http, s);
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert!(matches!(t.last_refresh().1, Some(Refresh::Transient(_))));
        assert_eq!(store.saves.load(Ordering::SeqCst), 0, "nothing saved");
    }

    #[test]
    fn invalid_grant_is_a_rejection() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(|| Ok((400, r#"{"error":"invalid_grant","error_description":"expired"}"#.into())));
        let t = tokens(&store, &http, s.clone());
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(
            t.last_refresh().1,
            Some(Refresh::Rejected { code: "invalid_grant".into(), key: SessionKey::of(&s) })
        );
        // Another OAuth error isn't Linear ending the sign-in.
        let http = linear(|| Ok((400, r#"{"error":"temporarily_unavailable"}"#.into())));
        let t = tokens(&store, &http, s);
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert!(matches!(t.last_refresh().1, Some(Refresh::Transient(_))));
    }

    #[test]
    fn a_renewal_is_saved_once_and_used() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(renewed);
        let t = tokens(&store, &http, s);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        assert_eq!(store.refresh_token().as_deref(), Some("r2"));
        assert_eq!(store.saves.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn two_callers_make_one_token_request() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(renewed);
        let t = tokens(&store, &http, s);
        let (a, b) = futures::executor::block_on(futures::future::join(t.try_refresh(), t.try_refresh()));
        assert!(a.unwrap() && b.unwrap(), "both retry with the new token");
        assert_eq!(http.requests.load(Ordering::SeqCst), 1, "one renewal");
        assert_eq!(store.saves.load(Ordering::SeqCst), 1);
        assert_eq!(t.generation(), 1);
        // Both failing: still one request, and both see the failure.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(|| Err(anyhow::anyhow!("offline")));
        let t = tokens(&store, &http, s);
        let (a, b) = futures::executor::block_on(futures::future::join(t.try_refresh(), t.try_refresh()));
        assert!(!a.unwrap() && !b.unwrap());
        assert_eq!(http.requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_newer_saved_sign_in_is_taken_not_renewed() {
        let mine = session(Some("r1"), "a1");
        // Another instance renewed it since.
        let store = FakeStore::holding(Some(session(Some("r2"), "a2")));
        let http = linear(|| Ok((400, r#"{"error":"invalid_grant"}"#.into())));
        let t = tokens(&store, &http, mine);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(http.requests.load(Ordering::SeqCst), 0, "Linear not asked");
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        assert!(matches!(t.last_refresh().1, Some(Refresh::Adopted(_))));
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_removed_entry_is_not_renewed_or_saved() {
        let store = FakeStore::holding(None);
        let http = linear(renewed);
        let t = tokens(&store, &http, session(Some("r1"), "a1"));
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.last_refresh().1, Some(Refresh::Gone));
        assert_eq!(http.requests.load(Ordering::SeqCst), 0);
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
        // An unreadable entry: the one in memory is renewed, and saved over it.
        let store = Arc::new(FakeStore { saved: Mutex::new(Err("locked".into())), saves: AtomicUsize::new(0) });
        let t = tokens(&store, &http, session(Some("r1"), "a1"));
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
    }

    #[test]
    fn an_expired_token_is_not_offered() {
        let mut s = session(Some("r1"), "a1");
        s.tokens.expires_at = Some(SystemTime::now() + Duration::from_secs(10));
        let store = FakeStore::holding(Some(s.clone()));
        let t = tokens(&store, &linear(renewed), s);
        assert_eq!(t.access_token(), None);
        assert_eq!(t.epoch(), 7);
    }
}
