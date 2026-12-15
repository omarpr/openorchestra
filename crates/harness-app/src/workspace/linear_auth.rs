//! The Linear sign-in: the app's own token provider ([`LinearTokens`]),
//! when a failed call means Linear ended the sign-in ([`classify`]), the
//! lock every change to the saved sign-in takes ([`CredentialLock`]), and
//! the record that remembers the user signed in ([`SignInRecord`]), so the
//! app can say so when the sign-in is gone.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use context_server::oauth::{self, OAuthSession, OAuthTokenProvider, WwwAuthenticate};
use context_server::transport::Transport;
use futures::future::{BoxFuture, LocalBoxFuture};
use http_client::{AsyncBody, HttpClient, Request, Response};

/// Why the sign-in is gone when the app only knows the entry went.
pub(crate) const REMOVED_ELSEWHERE: &str = "the Keychain entry was removed outside this app";

/// The OAuth errors that mean Linear no longer takes the sign-in. Any other
/// failure to renew it may pass, so the sign-in is kept.
const REJECTIONS: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];

/// Which saved sign-in a session is: a SHA-256 digest of its client
/// registration, access token and refresh token, so a new bearer with the
/// same refresh token is another session. Never shown or logged; the
/// record keeps the digest of a refused one, never a token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionKey(String);

impl SessionKey {
    pub(crate) fn of(session: &OAuthSession) -> Self {
        use sha2::{Digest as _, Sha256};
        let registration = &session.client_registration;
        let parts = [
            Some(registration.client_id.as_str()),
            registration.client_secret.as_deref(),
            Some(session.tokens.access_token.as_str()),
            session.tokens.refresh_token.as_deref(),
        ];
        let mut digest = Sha256::new();
        for part in parts {
            // Each part framed by its presence and length, so no two
            // sessions share a digest by shifting text between parts.
            match part {
                Some(part) => {
                    digest.update([1]);
                    digest.update((part.len() as u64).to_le_bytes());
                    digest.update(part.as_bytes());
                }
                None => digest.update([0]),
            }
        }
        SessionKey(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// The digest, for the record.
    pub(crate) fn digest(&self) -> &str {
        &self.0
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
    /// Linear refused the refresh token (an OAuth error code, on a 4xx).
    Rejected { code: String, key: SessionKey },
    /// The session has no refresh token to renew it with.
    NoRefreshToken(SessionKey),
    /// The saved sign-in is gone (or this app's sign-in ended): nothing was
    /// renewed or saved, and the provider is retired.
    Gone,
    /// Linear couldn't be reached or answered oddly: try again later. Says
    /// only the status and a checked OAuth code, never a body.
    Transient(String),
}

impl Refresh {
    /// Whether the call should be sent again with the new token.
    fn renewed(&self) -> bool {
        matches!(self, Refresh::Refreshed(_) | Refresh::Adopted(_))
    }
}

/// A 401 Linear answered to a call: whether the bearer it refused was one
/// Linear's token endpoint had issued to this provider (and still its
/// current token), and for which session; and whether that bearer was
/// issued by a renewal that finished during the call (`fresh`), not one an
/// earlier call renewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) issued: Option<SessionKey>,
    pub(crate) fresh: bool,
}

/// The sessions Linear's refusal ends: the one it refused (`key`) and, when
/// that one was a renewal saving failed to keep, the saved session it was
/// renewed from (`renewed_from`). Either one, still saved, is the ended
/// sign-in, never a newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) key: SessionKey,
    pub(crate) renewed_from: Option<SessionKey>,
}

impl Refused {
    /// Linear refused `key`, renewed from no other session.
    pub(crate) fn of(key: SessionKey) -> Self {
        Refused { key, renewed_from: None }
    }

    /// Whether the saved session `key` is one this refusal ended.
    pub(crate) fn ends(&self, key: &SessionKey) -> bool {
        self.key == *key || self.renewed_from.as_ref() == Some(key)
    }
}

/// What a failed call means for the sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Linear ended the sign-in: why, and which saved session it refused
    /// (`None` when there was none to refuse).
    SignedOut { reason: String, rejected: Option<Refused> },
    /// The sign-in is kept: the call can be tried again.
    Call(String),
}

/// What a call that failed with `challenge` (Linear's 401, if the transport
/// gave up on one) means, given the last renewal that finished while it
/// ran (`renewal`) and the last 401 Linear answered while it ran
/// (`refusal`). `None` when it wasn't about the sign-in at all.
///
/// Only Linear ending the sign-in signs out: a refused refresh token, a
/// session with none, or a 401 to a bearer Linear had just issued. A 401
/// to a bearer this provider started with or took from another instance,
/// or one sent with no bearer, keeps the sign-in. A renewal that couldn't
/// reach Linear keeps it too, unless Linear had refused a bearer issued
/// during this call (`fresh`): that refusal stands, whatever the retry's
/// renewal met.
pub(crate) fn classify(
    challenge: Option<&WwwAuthenticate>,
    renewal: Option<&Refresh>,
    refusal: Option<&Refusal>,
) -> Option<Failure> {
    challenge?;
    let signed_out = |reason: &str, rejected: Option<&SessionKey>| Failure::SignedOut {
        reason: reason.to_string(),
        rejected: rejected.cloned().map(Refused::of),
    };
    Some(match renewal {
        Some(Refresh::Rejected { code, key }) => signed_out(&format!("Linear ended the sign-in ({code})"), Some(key)),
        Some(Refresh::NoRefreshToken(key)) => signed_out("Linear refused the sign-in and it can't be renewed", Some(key)),
        Some(Refresh::Gone) => signed_out(REMOVED_ELSEWHERE, None),
        Some(Refresh::Transient(why)) => match refusal {
            Some(Refusal { issued: Some(key), fresh: true }) => signed_out("Linear refused the renewed sign-in", Some(key)),
            _ => Failure::Call(format!("Couldn't renew the Linear sign-in ({why}). Try again.")),
        },
        Some(Refresh::Refreshed(_) | Refresh::Adopted(_)) | None => match refusal {
            Some(Refusal { issued: Some(key), .. }) => signed_out("Linear refused the renewed sign-in", Some(key)),
            _ => Failure::Call("Linear asked for the sign-in again while it was being renewed. Try again.".to_string()),
        },
    })
}

// ---- The lock -----------------------------------------------------------

/// How long one wait for the lock lasts, and how many waits at most.
const LOCK_BACKOFF: Duration = Duration::from_millis(25);
const LOCK_TRIES: u32 = 800;

pub(crate) fn lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("linear-sign-in.lock")
}

/// The lock a renewal holds from its read of the saved sign-in through
/// saving what Linear issued, in this instance and the other, so two never
/// send Linear the same refresh token (Linear would refuse the second once
/// it rotated it). Always taken before [`lock_path`]'s, never after; sign
/// in and Sign out don't take it, so they never wait on Linear.
pub(crate) fn renew_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("linear-renew.lock")
}

/// How long a renewal waits for Linear's token endpoint while it holds the
/// renewal lock: as long as any call to Linear, since giving up after
/// Linear rotated the token loses the sign-in. Another renewal waiting
/// longer than its 20 seconds for the lock is only "try again".
pub(crate) const RENEW_DEADLINE: Duration = Duration::from_secs(30);

/// The lock every change to the saved sign-in (and the record) takes, in
/// this process and the other instance, so a compare and the change it
/// decides are one step. Released when dropped. Each holder opens the file
/// itself, so two tasks of one process exclude each other too. Builds from
/// before it don't take it.
pub(crate) struct CredentialLock {
    _file: std::fs::File,
}

impl CredentialLock {
    /// The lock if it is free now, `None` if another holds it.
    pub(crate) fn try_take(path: &Path) -> std::io::Result<Option<Self>> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(CredentialLock { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// The lock, waiting (with `sleep`, never blocking a thread) while
    /// another holds it; an error after about 20 seconds, and then nothing
    /// is changed.
    pub(crate) async fn take<F: std::future::Future<Output = ()>>(
        path: &Path,
        sleep: impl Fn(Duration) -> F,
    ) -> Result<Self, String> {
        for _ in 0..LOCK_TRIES {
            match Self::try_take(path) {
                Ok(Some(lock)) => return Ok(lock),
                Ok(None) => sleep(LOCK_BACKOFF).await,
                Err(e) => return Err(format!("couldn't lock {}: {e}", path.display())),
            }
        }
        Err("another openOrchestra kept the Linear sign-in busy".to_string())
    }
}

// ---- The saved sign-in --------------------------------------------------

/// A read of the saved sign-in: `Ok(None)` when there is none, `Err` when
/// it exists but can't be read.
pub(crate) type SavedRead = Result<Option<OAuthSession>, String>;

/// The saved sign-in's entry itself (the Keychain, or a fake in tests),
/// with no lock: the steps below run while the caller holds
/// [`CredentialLock`].
pub(crate) trait Vault {
    fn read(&self) -> LocalBoxFuture<'static, SavedRead>;
    fn write(&self, session: OAuthSession) -> LocalBoxFuture<'static, Result<(), String>>;
    fn remove(&self) -> LocalBoxFuture<'static, Result<(), String>>;
}

/// How saving a renewed sign-in over `expected` went.
#[derive(Debug, Clone)]
pub(crate) enum Saved {
    Written,
    /// Another sign-in is saved now: kept, and nothing written.
    Replaced(Box<OAuthSession>),
    /// There is none any more (signed out elsewhere, or this sign-in
    /// ended): nothing written.
    Gone,
    /// It can't be read: nothing written.
    Unreadable(String),
    Failed(String),
}

/// Save `session` only while the saved sign-in is still `expected`.
pub(crate) async fn save_if_same(vault: &dyn Vault, expected: &SessionKey, session: OAuthSession) -> Saved {
    match vault.read().await {
        Ok(Some(saved)) if SessionKey::of(&saved) == *expected => match vault.write(session).await {
            Ok(()) => Saved::Written,
            Err(e) => Saved::Failed(e),
        },
        Ok(Some(other)) => Saved::Replaced(Box::new(other)),
        Ok(None) => Saved::Gone,
        Err(e) => Saved::Unreadable(e),
    }
}

/// After Linear refused `rejected`: delete the saved sign-in only if it is
/// still one that refusal ended (the refused session, or the saved one a
/// refused renewal kept only in memory was renewed from), and say what was
/// found and done. A removal the store refused is
/// [`AfterRejection::NotRemoved`], naming the session still saved, never
/// `Delete`.
///
/// A saved session whose ending `record` keeps (refused before, and the
/// Keychain kept it) is still refused, whatever the call saw.
pub(crate) async fn delete_if_refused(
    vault: &dyn Vault,
    rejected: Option<&Refused>,
    record: &SignInRecord,
) -> AfterRejection {
    let saved = vault.read().await;
    let ended = match &saved {
        Ok(Some(session)) => Some(SessionKey::of(session))
            .filter(|key| still_refused(record, key) || rejected.is_some_and(|r| r.ends(key))),
        _ => None,
    };
    let then = after_rejection(&saved, ended.as_ref());
    if then == AfterRejection::Delete
        && let Some(key) = ended
        && let Err(e) = vault.remove().await
    {
        log::warn!("could not forget the Linear sign-in: {e}");
        return AfterRejection::NotRemoved(e, key);
    }
    then
}

/// **Sign out** (the caller holds the lock): delete the saved sign-in,
/// never one that can't be read, and record that the user signed out in the
/// record at `path`. The record is written first, so no instance ever takes
/// the removal for a lost sign-in; when it can't be written nothing is
/// removed. When the entry can't be removed the record from before is put
/// back, so a refused session it kept stays refused.
pub(crate) async fn sign_out(vault: &dyn Vault, path: &Path) -> Result<(), String> {
    let saved = vault.read().await;
    if let Err(e) = &saved {
        return Err(format!(
            "Couldn't read the Linear sign-in from the Keychain ({e}), so it was left as it is. Signing in again replaces it."
        ));
    }
    let before = read_record(path);
    let after = SignInRecord::signed_out();
    if before != after {
        write_record(path, &after)
            .map_err(|e| format!("Could not sign out of Linear: couldn't save that you signed out ({e}). Nothing was changed."))?;
    }
    if !matches!(saved, Ok(Some(_))) {
        return Ok(());
    }
    match vault.remove().await {
        Ok(()) => Ok(()),
        // Gone already (another instance signed out meanwhile): signed out too.
        Err(_) if matches!(vault.read().await, Ok(None)) => Ok(()),
        Err(e) => {
            if before != after && write_record(path, &before).is_err() {
                log::warn!("couldn't put the Linear sign-in record back after a failed sign-out");
            }
            Err(format!("Could not sign out of Linear: {e}"))
        }
    }
}

/// Where the provider keeps the saved sign-in (the Keychain, under the
/// lock, or a fake in tests).
pub(crate) trait SessionStore: Send + Sync {
    /// The renewal lock ([`renew_lock_path`]), held while the guard lives;
    /// `Err` when another kept it too long.
    fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>>;
    /// The saved sign-in.
    fn load(&self) -> BoxFuture<'static, SavedRead>;
    /// Save a renewed sign-in over `expected` ([`save_if_same`], under the
    /// lock); [`Saved::Gone`] once the sign-in it belongs to ended here.
    fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved>;
}

/// A held renewal lock: released when dropped.
pub(crate) type RenewGuard = Box<dyn std::any::Any + Send>;

/// A timer: resolves after the duration.
pub(crate) type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

// ---- The token provider -------------------------------------------------

/// The renewals so far: how many finished, and how the last one went.
#[derive(Debug, Default)]
struct RefreshLog {
    generation: u64,
    last: Option<Refresh>,
}

/// The 401s Linear answered so far: how many, and the last: the session
/// whose issued bearer it refused, if any, and the renewal that issued it.
#[derive(Debug, Default)]
struct RefusalLog {
    count: u64,
    last: Option<(Option<SessionKey>, u64)>,
}

/// The session in use.
struct Held {
    session: OAuthSession,
    /// Which session the saved sign-in is, as far as this provider knows:
    /// the one in use, unless saving its renewal failed.
    saved: SessionKey,
    /// The renewals kept only in memory since `saved` was saved or taken
    /// (saving each failed): each was renewed from `saved`, so Linear
    /// refusing one ends `saved` too ([`Refused::renewed_from`]).
    unsaved: Vec<SessionKey>,
    /// Its access token came from Linear's token endpoint, to this provider.
    issued: bool,
    /// The renewal (its generation, counted from 1) that issued it; 0 when
    /// none did.
    issued_at: u64,
    /// The saved sign-in went: no token is offered any more.
    retired: bool,
}

/// Where a call began: the renewals and 401s up to then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    renewals: u64,
    refusals: u64,
}

/// What the saved sign-in is, checked before a call is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SavedCheck {
    /// The one in use.
    Same,
    /// It can't be read, so whether the one in use is still the saved one
    /// isn't known: nothing is sent until a read says so (another instance
    /// may have signed out, or in as someone else). The provider is kept.
    Unverified(String),
    /// Another instance saved another: it is used from now on.
    Adopted,
    /// There is none: the provider is retired.
    Gone,
}

/// The app's token provider for Linear, one per sign-in and shared by all
/// its connections. One renewal runs at a time: a caller that waited for
/// one under way takes its result instead of renewing again with the same
/// refresh token. Before renewing it re-reads the saved sign-in, so a newer
/// one another instance saved is taken, not overwritten, and it saves a
/// renewal only over the sign-in it renewed.
pub(crate) struct LinearTokens {
    held: Mutex<Held>,
    http: Arc<dyn HttpClient>,
    store: Arc<dyn SessionStore>,
    renewing: futures::lock::Mutex<()>,
    log: Mutex<RefreshLog>,
    refusals: Mutex<RefusalLog>,
    /// The sign-in ([`super::linear::SignInEpoch`]) it belongs to.
    epoch: u64,
    /// Bounds the token request ([`RENEW_DEADLINE`]).
    sleep: Sleep,
    /// Whether its sign-in is still the app's: false once the app signed
    /// out or in again (its [`super::linear::SignInEpoch`] moved on). Then
    /// it offers no token, renews nothing and sends nothing.
    live: Live,
    /// Where an ending it finds is said ([`Ending`]), whether or not a call
    /// still waits for it.
    endings: Option<futures::channel::mpsc::UnboundedSender<Ending>>,
}

/// Whether a provider's sign-in is still the app's.
pub(crate) type Live = Arc<dyn Fn() -> bool + Send + Sync>;

/// Linear ended the sign-in (or the saved one is gone), as a renewal or a
/// connection that gave up on a 401 found: why, the saved session it
/// refused, and the sign-in ([`super::linear::SignInEpoch`]) it was. Said
/// to the app however long the call that met it waited, so a call that
/// timed out first (or no call at all) still leaves the warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ending {
    pub(crate) reason: String,
    pub(crate) rejected: Option<Refused>,
    pub(crate) epoch: u64,
}

impl LinearTokens {
    pub(crate) fn new(
        session: OAuthSession,
        http: Arc<dyn HttpClient>,
        store: Arc<dyn SessionStore>,
        epoch: u64,
        sleep: Sleep,
    ) -> Self {
        LinearTokens {
            held: Mutex::new(Held {
                saved: SessionKey::of(&session),
                unsaved: Vec::new(),
                session,
                issued: false,
                issued_at: 0,
                retired: false,
            }),
            http,
            store,
            renewing: futures::lock::Mutex::new(()),
            log: Mutex::new(RefreshLog::default()),
            refusals: Mutex::new(RefusalLog::default()),
            epoch,
            sleep,
            live: Arc::new(|| true),
            endings: None,
        }
    }

    /// Belonging to the sign-in `live` says is current.
    pub(crate) fn with_live(mut self, live: Live) -> Self {
        self.live = live;
        self
    }

    /// Saying each ending it finds to `endings`.
    pub(crate) fn reporting_to(mut self, endings: futures::channel::mpsc::UnboundedSender<Ending>) -> Self {
        self.endings = Some(endings);
        self
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether its sign-in is still the app's ([`Live`]).
    pub(crate) fn live(&self) -> bool {
        (self.live)()
    }

    /// Say `failure` when it ends the sign-in and the sign-in is still the
    /// app's (one the app ended itself needs no word).
    pub(crate) fn report(&self, failure: Option<Failure>) {
        let Some(Failure::SignedOut { reason, rejected }) = failure.map(|f| self.with_renewed_from(f)) else {
            return;
        };
        if let Some(endings) = self.endings.as_ref().filter(|_| self.live()) {
            endings.unbounded_send(Ending { reason, rejected, epoch: self.epoch }).ok();
        }
    }

    /// How many renewals have finished.
    pub(crate) fn generation(&self) -> u64 {
        self.log.lock().unwrap().generation
    }

    /// How many renewals have finished, and how the last one went.
    #[cfg(test)]
    pub(crate) fn last_refresh(&self) -> (u64, Option<Refresh>) {
        let log = self.log.lock().unwrap();
        (log.generation, log.last.clone())
    }

    /// Where a call begins.
    pub(crate) fn mark(&self) -> Mark {
        Mark { renewals: self.generation(), refusals: self.refusals.lock().unwrap().count }
    }

    /// What a call begun at `mark` that failed with `challenge` means for
    /// the sign-in ([`classify`]).
    pub(crate) fn failure_since(&self, mark: Mark, challenge: Option<&WwwAuthenticate>) -> Option<Failure> {
        let renewal = {
            let log = self.log.lock().unwrap();
            (log.generation > mark.renewals).then(|| log.last.clone()).flatten()
        };
        let refusal = {
            let refusals = self.refusals.lock().unwrap();
            (refusals.count > mark.refusals).then(|| refusals.last.clone()).flatten()
        };
        // Only a refused bearer that is still the session in use counts as
        // its refusal: one another instance's session replaced since is moot.
        let current = SessionKey::of(&self.session());
        let refusal = refusal.map(|(issued, at)| Refusal {
            issued: issued.filter(|key| *key == current),
            fresh: at > mark.renewals,
        });
        classify(challenge, renewal.as_ref(), refusal.as_ref()).map(|f| self.with_renewed_from(f))
    }

    /// `failure`, naming the saved session a refused renewal kept only in
    /// memory was renewed from ([`Refused::renewed_from`]), so the cleanup
    /// deletes that one, never takes it for a newer sign-in.
    fn with_renewed_from(&self, failure: Failure) -> Failure {
        match failure {
            Failure::SignedOut { reason, rejected: Some(Refused { key, renewed_from: None }) } => {
                let held = self.held.lock().unwrap();
                let renewed_from = held.unsaved.contains(&key).then(|| held.saved.clone());
                Failure::SignedOut { reason, rejected: Some(Refused { key, renewed_from }) }
            }
            other => other,
        }
    }

    /// Linear answered 401 to a request sent with `bearer`.
    fn note_refused(&self, bearer: Option<&str>) {
        let (issued, at) = {
            let held = self.held.lock().unwrap();
            let issued = (held.issued && bearer == Some(held.session.tokens.access_token.as_str()))
                .then(|| SessionKey::of(&held.session));
            (issued, held.issued_at)
        };
        let mut refusals = self.refusals.lock().unwrap();
        refusals.count += 1;
        refusals.last = Some((issued, at));
    }

    fn session(&self) -> OAuthSession {
        self.held.lock().unwrap().session.clone()
    }

    /// The bearer a request may go out with now: the session in use's
    /// access token, none once retired.
    fn bearer(&self) -> Option<String> {
        if !self.live() {
            return None;
        }
        let held = self.held.lock().unwrap();
        (!held.retired).then(|| held.session.tokens.access_token.clone())
    }

    fn saved_key(&self) -> SessionKey {
        self.held.lock().unwrap().saved.clone()
    }

    /// Use `session`, which is what is saved now (another instance's).
    fn adopt(&self, session: OAuthSession) {
        let mut held = self.held.lock().unwrap();
        held.saved = SessionKey::of(&session);
        held.unsaved.clear();
        held.session = session;
        held.issued = false;
    }

    /// Use `session`, which Linear just issued; `saved` when it was saved.
    /// Called by the renewal under way, which finishes as the next
    /// generation.
    fn use_renewed(&self, session: OAuthSession, saved: bool) {
        let issued_at = self.generation() + 1;
        let mut held = self.held.lock().unwrap();
        let key = SessionKey::of(&session);
        if saved {
            held.saved = key;
            held.unsaved.clear();
        } else {
            held.unsaved.push(key);
        }
        held.session = session;
        held.issued = true;
        held.issued_at = issued_at;
    }

    fn retire(&self) {
        self.held.lock().unwrap().retired = true;
    }

    /// No token is offered or renewed any more: the saved sign-in went, or
    /// the app's sign-in moved on.
    pub(crate) fn retired(&self) -> bool {
        self.held.lock().unwrap().retired || !self.live()
    }

    /// Before a call: is the saved sign-in still the one in use? Another
    /// instance's is taken; none retires the provider, so no call sends its
    /// token again; one that can't be read sends nothing for now
    /// ([`SavedCheck::Unverified`]). A renewal whose save failed is saved
    /// now, over the session it was renewed from. Waits for a renewal under
    /// way.
    pub(crate) async fn check_saved(&self) -> SavedCheck {
        let _one_at_a_time = self.renewing.lock().await;
        if self.retired() {
            return SavedCheck::Gone;
        }
        match self.store.load().await {
            Ok(None) => {
                self.retire();
                // Said here, not left to the call that asked: it may have
                // stopped waiting already (Zed's RPC timer), and then nothing
                // else would say it. The app's own sign-out says nothing
                // ([`Self::report`]), and its cleanup tells a sign-out
                // elsewhere (no warning) from a removed entry (warned).
                self.report(Some(Failure::SignedOut { reason: REMOVED_ELSEWHERE.to_string(), rejected: None }));
                SavedCheck::Gone
            }
            Ok(Some(saved)) if SessionKey::of(&saved) != self.saved_key() => {
                self.adopt(saved);
                SavedCheck::Adopted
            }
            Ok(Some(_)) => self.save_unsaved().await,
            Err(e) => {
                log::warn!("couldn't re-read the Linear sign-in before a call ({e})");
                SavedCheck::Unverified(e)
            }
        }
    }

    /// The saved sign-in is still the one the session in use was renewed
    /// from: when saving that renewal failed, save it again now (the lock
    /// and the compare are the store's, so a Sign out, a sign-in or another
    /// instance's renewal since still wins). No token request is made.
    async fn save_unsaved(&self) -> SavedCheck {
        let (expected, session) = {
            let held = self.held.lock().unwrap();
            if held.unsaved.is_empty() {
                return SavedCheck::Same;
            }
            (held.saved.clone(), held.session.clone())
        };
        let key = SessionKey::of(&session);
        match self.store.save_if(expected, session).await {
            Saved::Written => {
                let mut held = self.held.lock().unwrap();
                if SessionKey::of(&held.session) == key {
                    held.saved = key;
                    held.unsaved.clear();
                }
                SavedCheck::Same
            }
            // The compare's read failed: which session is saved isn't known
            // now, so nothing is sent. The renewal stays in memory, saved on
            // a later check.
            Saved::Unreadable(e) => {
                log::warn!("couldn't re-read the Linear sign-in to save its renewal ({e})");
                SavedCheck::Unverified(e)
            }
            // Read, but the write failed: the saved session is still the one
            // the renewal came from. Kept in memory, tried again before the
            // next call.
            Saved::Failed(e) => {
                log::warn!("still couldn't save the renewed Linear sign-in ({e})");
                SavedCheck::Same
            }
            Saved::Replaced(other) => {
                self.adopt(*other);
                SavedCheck::Adopted
            }
            Saved::Gone => {
                self.retire();
                self.report(Some(Failure::SignedOut { reason: REMOVED_ELSEWHERE.to_string(), rejected: None }));
                SavedCheck::Gone
            }
        }
    }

    /// Renew once: take a newer saved sign-in (renewing it too if it has
    /// expired), else ask Linear. Holds the renewal lock throughout, so
    /// another instance renewing meanwhile is waited for and its renewal
    /// taken, never raced with the same refresh token.
    async fn renew(&self) -> Refresh {
        if self.retired() {
            return Refresh::Gone;
        }
        let _renewing = match self.store.renewing().await {
            Ok(guard) => guard,
            // Never a reason to drop the sign-in.
            Err(e) => return Refresh::Transient(e),
        };
        if self.retired() {
            return Refresh::Gone;
        }
        let mine = self.session();
        let mine = match self.store.load().await {
            Ok(None) => {
                self.retire();
                return Refresh::Gone;
            }
            Ok(Some(saved)) if SessionKey::of(&saved) != self.saved_key() => {
                self.adopt(saved.clone());
                if !expired(&saved.tokens) || saved.tokens.refresh_token.is_none() {
                    return Refresh::Adopted(SessionKey::of(&saved));
                }
                // Expired already: renewed here, or no call could use it.
                saved
            }
            Ok(Some(_)) => mine,
            // Never a reason to drop the sign-in, nor to renew the one in
            // memory: another instance may have renewed it already, and
            // Linear would refuse the refresh token it replaced.
            Err(e) => {
                log::warn!("couldn't re-read the Linear sign-in before renewing it ({e})");
                return Refresh::Transient(format!("couldn't read it from the Keychain: {e}"));
            }
        };
        // The sign-in may have ended while the saved one was read (Sign out,
        // or another sign-in): Linear never gets its refresh token then.
        if self.retired() {
            return Refresh::Gone;
        }
        let Some(refresh_token) = mine.tokens.refresh_token.clone() else {
            return Refresh::NoRefreshToken(SessionKey::of(&mine));
        };
        let tap = Arc::new(StatusTap::new(self.http.clone(), self.live.clone()));
        let http: Arc<dyn HttpClient> = tap.clone();
        let resource = oauth::canonical_server_uri(&mine.resource);
        let request = oauth::refresh_tokens(
            &http,
            &mine.token_endpoint,
            &refresh_token,
            &mine.client_registration.client_id,
            &resource,
            mine.client_registration.client_secret.as_deref(),
        );
        // Bounded, as the renewal lock is held meanwhile.
        let deadline = (self.sleep)(RENEW_DEADLINE);
        let renewed = match futures::future::select(std::pin::pin!(request), deadline).await {
            futures::future::Either::Left((renewed, _)) => renewed,
            futures::future::Either::Right(_) => {
                return Refresh::Transient(format!(
                    "Linear didn't answer within {} seconds",
                    RENEW_DEADLINE.as_secs()
                ));
            }
        };
        let mut tokens = match renewed {
            Ok(tokens) => tokens,
            Err(e) => {
                let secrets = [refresh_token.as_str(), mine.tokens.access_token.as_str()];
                return refresh_failed(tap.status(), &e, SessionKey::of(&mine), &secrets);
            }
        };
        if tokens.refresh_token.is_none() {
            tokens.refresh_token = Some(refresh_token);
        }
        let session = OAuthSession { tokens, ..mine.clone() };
        let key = SessionKey::of(&session);
        match self.store.save_if(self.saved_key(), session.clone()).await {
            Saved::Written => {
                self.use_renewed(session, true);
                Refresh::Refreshed(key)
            }
            // Kept in memory: this app can go on with it, and the saved one
            // (older) isn't taken for another instance's.
            Saved::Unreadable(e) | Saved::Failed(e) => {
                log::warn!("couldn't save the renewed Linear sign-in ({e})");
                self.use_renewed(session, false);
                Refresh::Refreshed(key)
            }
            // Another instance renewed it or signed in meanwhile: theirs wins.
            Saved::Replaced(other) => {
                let key = SessionKey::of(&other);
                self.adopt(*other);
                Refresh::Adopted(key)
            }
            // Signed out meanwhile: the renewal is dropped, never saved back.
            Saved::Gone => {
                self.retire();
                Refresh::Gone
            }
        }
    }
}

/// What a failed token request means: a rejection only when Linear said so
/// with a 4xx; anything else may pass. The reason says the status and a
/// checked OAuth code, never the body or a token (`secrets`).
fn refresh_failed(status: Option<u16>, e: &anyhow::Error, key: SessionKey, secrets: &[&str]) -> Refresh {
    let code = e.downcast_ref::<oauth::OAuthTokenError>().map(|t| t.error.as_str()).filter(|c| is_oauth_code(c));
    match (status, code) {
        (Some(status), Some(code)) if (400..500).contains(&status) && REJECTIONS.contains(&code) => {
            Refresh::Rejected { code: code.to_string(), key }
        }
        (Some(status), _) if !(200..300).contains(&status) => Refresh::Transient(match code {
            Some(code) => format!("Linear answered {status}, {code}"),
            None => format!("Linear answered {status}"),
        }),
        (Some(_), _) => Refresh::Transient("Linear's answer didn't read as a sign-in".to_string()),
        // Never answered: what the connection said, bounded.
        (None, _) => Refresh::Transient(bounded(&e.to_string(), secrets)),
    }
}

/// The OAuth error codes RFC 6749 and RFC 6750 name: only these are shown,
/// so an `error` field echoing anything else (a token) never is.
const OAUTH_CODES: [&str; 12] = [
    "invalid_request",
    "invalid_client",
    "invalid_grant",
    "unauthorized_client",
    "unsupported_grant_type",
    "invalid_scope",
    "access_denied",
    "unsupported_response_type",
    "server_error",
    "temporarily_unavailable",
    "invalid_token",
    "insufficient_scope",
];

fn is_oauth_code(code: &str) -> bool {
    OAUTH_CODES.contains(&code)
}

/// `text` on one line, at most 120 characters, with `secrets` redacted.
fn bounded(text: &str, secrets: &[&str]) -> String {
    let mut text = text.to_string();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        text = text.replace(secret, "[redacted]");
    }
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(120).collect()
}

/// Whether `tokens` expire within 30 seconds (Zed's margin).
fn expired(tokens: &oauth::OAuthTokens) -> bool {
    tokens
        .expires_at
        .is_some_and(|at| SystemTime::now().checked_add(Duration::from_secs(30)).is_some_and(|soon| at <= soon))
}

#[async_trait::async_trait]
impl OAuthTokenProvider for LinearTokens {
    /// The token to send: none once retired, or (Zed's margin) when it is
    /// about to expire and can be renewed first. One that can't be renewed
    /// (no refresh token) is offered whatever its expiry, so only Linear
    /// refusing it ends the sign-in.
    fn access_token(&self) -> Option<String> {
        if !self.live() {
            return None;
        }
        let held = self.held.lock().unwrap();
        let tokens = &held.session.tokens;
        let renewable = tokens.refresh_token.is_some();
        (!held.retired && !(renewable && expired(tokens))).then(|| tokens.access_token.clone())
    }

    async fn try_refresh(&self) -> anyhow::Result<bool> {
        Ok(self.refresh_after(self.generation()).await)
    }
}

impl LinearTokens {
    /// Renew, unless a renewal finished since generation `seen` (then its
    /// result serves). An outcome that ends the sign-in by itself (a
    /// refused refresh token, or the entry gone) is said ([`Self::report`])
    /// here, not left to the call that asked.
    pub(crate) async fn refresh_after(&self, seen: u64) -> bool {
        let _one_at_a_time = self.renewing.lock().await;
        {
            let log = self.log.lock().unwrap();
            if log.generation != seen {
                // Renewed while this caller waited: its result serves.
                return log.last.as_ref().is_some_and(Refresh::renewed);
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
        // No refresh token is no ending by itself (a renewal Zed asks for
        // ahead of a call, offline say): only Linear refusing the access
        // token is, which the transport says ([`Reporting`]).
        let ending = matches!(outcome, Refresh::Rejected { .. } | Refresh::Gone)
            .then(|| classify(Some(&any_challenge()), Some(&outcome), None));
        {
            let mut log = self.log.lock().unwrap();
            log.generation += 1;
            log.last = Some(outcome);
        }
        // Said once the renewal is logged, so whoever hears it sees the
        // renewal finished. Final whatever the transport does next: no
        // renewal follows.
        if let Some(ending) = ending {
            self.report(ending);
        }
        renewed
    }
}

/// A 401 with nothing more said, to classify a renewal by itself.
fn any_challenge() -> WwwAuthenticate {
    WwwAuthenticate { resource_metadata: None, scope: None, error: None, error_description: None }
}

/// Runs a future to its end on its own task, whoever waits for it.
pub(crate) type Spawn = Arc<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;

/// [`LinearTokens`] as a transport's token provider, each renewal run on
/// its own task ([`Spawn`]): a call that timed out, or its connection
/// dropped meanwhile, never stops a renewal halfway (after Linear rotated
/// the refresh token, or before an ending it found is said).
pub(crate) struct Detached {
    tokens: Arc<LinearTokens>,
    spawn: Spawn,
}

impl Detached {
    pub(crate) fn new(tokens: Arc<LinearTokens>, spawn: Spawn) -> Self {
        Detached { tokens, spawn }
    }
}

#[async_trait::async_trait]
impl OAuthTokenProvider for Detached {
    fn access_token(&self) -> Option<String> {
        self.tokens.access_token()
    }

    async fn try_refresh(&self) -> anyhow::Result<bool> {
        let seen = self.tokens.generation();
        let tokens = self.tokens.clone();
        let (done, renewed) = futures::channel::oneshot::channel();
        (self.spawn)(Box::pin(async move {
            done.send(tokens.refresh_after(seen).await).ok();
        }));
        Ok(renewed.await.unwrap_or(false))
    }
}

/// How long a send (with its renewals and its one retry) is followed after
/// the call that made it stopped waiting: two renewals, each waiting for
/// the renewal lock and for Linear, and the requests around them.
pub(crate) const SEND_DEADLINE: Duration = Duration::from_secs(180);

/// A connection's transport, saying an ending when it gives up on a 401
/// ([`LinearTokens::failure_since`], over that send's renewals and 401s),
/// whether or not a call still waits: a 401 to a bearer Linear had just
/// issued is final only there. Each send runs on its own task ([`Spawn`]),
/// so a call that timed out, or Zed dropping the connection then, never
/// stops it before its retry's answer is read and an ending said. The
/// provider's gate still holds: once its sign-in ended, the retry is not
/// sent and nothing is said.
pub(crate) struct Reporting {
    inner: Arc<dyn Transport>,
    tokens: Arc<LinearTokens>,
    spawn: Spawn,
}

impl Reporting {
    pub(crate) fn new(inner: Arc<dyn Transport>, tokens: Arc<LinearTokens>, spawn: Spawn) -> Self {
        Reporting { inner, tokens, spawn }
    }
}

#[async_trait::async_trait]
impl Transport for Reporting {
    async fn send(&self, message: String) -> anyhow::Result<()> {
        let (inner, tokens) = (self.inner.clone(), self.tokens.clone());
        let (done, sent) = futures::channel::oneshot::channel();
        (self.spawn)(Box::pin(async move {
            // Zed's client sends one message at a time, so what happens from
            // here to the answer is this send's.
            let mark = tokens.mark();
            let send = inner.send(message);
            let deadline = (tokens.sleep)(SEND_DEADLINE);
            let result = match futures::future::select(send, deadline).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => Err(anyhow::anyhow!(
                    "Linear didn't answer within {} seconds",
                    SEND_DEADLINE.as_secs()
                )),
            };
            if result.is_err() {
                tokens.report(tokens.failure_since(mark, inner.auth_challenge().as_ref()));
            }
            done.send(result).ok();
        }));
        sent.await.unwrap_or_else(|_| Err(anyhow::anyhow!("the connection to Linear closed")))
    }

    fn receive(&self) -> std::pin::Pin<Box<dyn futures::Stream<Item = String> + Send>> {
        self.inner.receive()
    }

    fn receive_err(&self) -> std::pin::Pin<Box<dyn futures::Stream<Item = String> + Send>> {
        self.inner.receive_err()
    }

    fn set_protocol_version(&self, version: &str) {
        self.inner.set_protocol_version(version);
    }

    fn auth_challenge(&self) -> Option<WwwAuthenticate> {
        self.inner.auth_challenge()
    }
}

/// The HTTP client a connection's transport sends through: `inner`, telling
/// the provider which bearer each 401 refused, so a failed call is
/// classified by the token Linear actually refused ([`Refusal`]), and
/// `deliveries` what Linear answered each watched tool call.
pub(crate) struct Watched {
    inner: Arc<dyn HttpClient>,
    tokens: Arc<LinearTokens>,
    deliveries: Arc<Deliveries>,
}

impl Watched {
    pub(crate) fn new(inner: Arc<dyn HttpClient>, tokens: Arc<LinearTokens>, deliveries: Arc<Deliveries>) -> Self {
        Watched { inner, tokens, deliveries }
    }
}

/// Whether Linear took a tool call that failed, as far as the HTTP requests
/// that carried it show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// No request carried it: it never left the app.
    Unsent,
    /// Every request that carried it was answered 401: Linear refused it.
    Refused,
    /// Linear may have taken it: a request carrying it was answered
    /// otherwise, or not at all (or another call had the same body).
    Unsure,
}

/// The tool calls of one connection whose delivery is watched: each by its
/// `params` as sent, with the last status Linear answered each JSON-RPC
/// request carrying them (`None` while unanswered). Zed's client fails
/// every call waiting on the connection when one request gets a final
/// 401, so a call's own error doesn't say whether Linear took it; this
/// does.
#[derive(Default)]
pub(crate) struct Deliveries {
    next: std::sync::atomic::AtomicU64,
    watches: Mutex<std::collections::HashMap<u64, WatchedCall>>,
}

/// A request that couldn't be matched to a watched call: never answered,
/// so every call watched then is [`Delivery::Unsure`].
const UNMATCHED: &str = "unmatched";

struct WatchedCall {
    params: serde_json::Value,
    sends: std::collections::HashMap<String, Option<u16>>,
}

impl Deliveries {
    /// Watch the call with `params` (as serialized for `tools/call`).
    pub(crate) fn watch(&self, params: serde_json::Value) -> u64 {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let call = WatchedCall { params, sends: Default::default() };
        self.watches.lock().unwrap().insert(id, call);
        id
    }

    /// Stop watching call `id`: whether Linear took it.
    pub(crate) fn finish(&self, id: u64) -> Delivery {
        let Some(call) = self.watches.lock().unwrap().remove(&id) else {
            return Delivery::Unsure;
        };
        if call.sends.is_empty() {
            Delivery::Unsent
        } else if call.sends.values().all(|status| *status == Some(401)) {
            Delivery::Refused
        } else {
            Delivery::Unsure
        }
    }

    /// A request is going out with `body` (`None` when it can't be read):
    /// the watched calls it carries, and its JSON-RPC id. A request that
    /// might carry one but can't be matched makes every watched call
    /// [`Delivery::Unsure`], so a mismatch never leads to a resend.
    fn sending(&self, body: Option<&[u8]>) -> Option<(Vec<u64>, String)> {
        let mut watches = self.watches.lock().unwrap();
        if watches.is_empty() {
            return None;
        }
        let message = body.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
        let method = message.as_ref().map(|m| m.get("method").and_then(|m| m.as_str()));
        // A message that is surely no tool call (a notification, the tool list).
        if matches!(method, Some(Some(method)) if method != "tools/call") {
            return None;
        }
        let call = message.as_ref().and_then(|m| Some((m.get("id")?.to_string(), m.get("params")?)));
        let carried: Vec<u64> = match call {
            Some((ref rpc_id, params)) => watches
                .iter_mut()
                .filter(|(_, call)| call.params == *params)
                .map(|(id, call)| {
                    call.sends.insert(rpc_id.clone(), None);
                    *id
                })
                .collect(),
            None => Vec::new(),
        };
        match call {
            Some((rpc_id, _)) if !carried.is_empty() => Some((carried, rpc_id)),
            _ => {
                for call in watches.values_mut() {
                    call.sends.insert(UNMATCHED.to_string(), None);
                }
                None
            }
        }
    }

    /// Linear answered `status` to request `rpc_id` carrying `carried`.
    fn answered(&self, carried: &[u64], rpc_id: &str, status: u16) {
        let mut watches = self.watches.lock().unwrap();
        for id in carried {
            if let Some(call) = watches.get_mut(id) {
                call.sends.insert(rpc_id.to_string(), Some(status));
            }
        }
    }
}

impl HttpClient for Watched {
    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        self.inner.proxy()
    }

    fn send(&self, mut req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let ended = || anyhow::anyhow!("the Linear sign-in this connection used has ended");
        // Its sign-in ended here (Sign out, or a new sign-in) while this
        // request waited its turn: nothing is sent, with or without a
        // bearer, and the call it carries stays unsent.
        if self.tokens.retired() {
            return Box::pin(async move { Err(ended()) });
        }
        let (inner, tokens, deliveries) = (self.inner.clone(), self.tokens.clone(), self.deliveries.clone());
        Box::pin(async move {
            // Checked again as it leaves, not only before the call: the
            // other instance may have signed out (or in) while it queued
            // behind another request. None saved (or one Linear refused)
            // sends nothing; another instance's sign-in is sent instead; one
            // that can't be read sends nothing for now, and the call it
            // carries stays unsent.
            match tokens.check_saved().await {
                SavedCheck::Gone => return Err(ended()),
                SavedCheck::Unverified(e) => return Err(anyhow::anyhow!("{}", unverified(&e))),
                SavedCheck::Same | SavedCheck::Adopted => {}
            }
            if tokens.retired() {
                return Err(ended());
            }
            let auth = http_client::http::header::AUTHORIZATION;
            let built = req.headers().get(&auth).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
            let bearer = match (built.map(str::to_string), tokens.bearer()) {
                (None, _) => None,
                (Some(built), Some(now)) if built == now => Some(now),
                // The bearer was built from a session no longer in use.
                (Some(_), Some(now)) => {
                    let value = http_client::http::HeaderValue::from_str(&format!("Bearer {now}"))?;
                    req.headers_mut().insert(auth, value);
                    Some(now)
                }
                (Some(_), None) => return Err(ended()),
            };
            // Zed's transport sends each message as bytes in memory.
            let carried = match &req.body().0 {
                http_client::Inner::Bytes(bytes) => deliveries.sending(Some(bytes.get_ref())),
                http_client::Inner::Empty => None,
                _ => deliveries.sending(None),
            };
            let response = inner.send(req).await?;
            let status = response.status().as_u16();
            if status == 401 {
                tokens.note_refused(bearer.as_deref());
            }
            if let Some((carried, rpc_id)) = carried {
                deliveries.answered(&carried, &rpc_id, status);
            }
            Ok(response)
        })
    }
}

/// Why nothing was sent while the saved sign-in can't be read
/// ([`SavedCheck::Unverified`]): "try again", never an ending.
pub(crate) fn unverified(e: &str) -> String {
    format!("Couldn't read the Linear sign-in from the Keychain ({e}), so nothing was sent to Linear. Try again.")
}

/// `inner`, keeping the status of the last answer (the token request's:
/// Zed's refresh helper drops it). Sends nothing once the sign-in it renews
/// is no longer the app's (`live`), checked as the request leaves.
struct StatusTap {
    inner: Arc<dyn HttpClient>,
    status: Arc<Mutex<Option<u16>>>,
    live: Live,
}

impl StatusTap {
    fn new(inner: Arc<dyn HttpClient>, live: Live) -> Self {
        StatusTap { inner, status: Arc::new(Mutex::new(None)), live }
    }

    fn status(&self) -> Option<u16> {
        *self.status.lock().unwrap()
    }
}

impl HttpClient for StatusTap {
    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        self.inner.proxy()
    }

    fn send(&self, req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        if !(self.live)() {
            return Box::pin(async { Err(anyhow::anyhow!("the Linear sign-in being renewed has ended")) });
        }
        let sent = self.inner.send(req);
        let status = self.status.clone();
        Box::pin(async move {
            let response = sent.await?;
            *status.lock().unwrap() = Some(response.status().as_u16());
            Ok(response)
        })
    }
}

/// After Linear refused session `rejected`, what to do with the saved
/// sign-in, as re-read (`saved`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterRejection {
    /// It is still the refused one: delete it.
    Delete,
    /// It is still the refused one (this one), and the Keychain refused to
    /// remove it: the ending stays recorded with its digest while it is
    /// there.
    NotRemoved(String, SessionKey),
    /// It is another (another instance renewed or signed in): keep it.
    Adopt,
    /// There is none any more.
    AlreadyGone,
    /// It can't be read: left as it is.
    Unreadable(String),
}

impl AfterRejection {
    /// Whether the refusal its cleanup handled can be let go from memory
    /// ([`Unrecorded`]): its session is removed, none is saved, or another
    /// is; or, still saved, its ending is in the record on disk
    /// (`recorded`). An entry that can't be read settles nothing.
    pub(crate) fn settles(&self, recorded: bool) -> bool {
        match self {
            AfterRejection::Delete | AfterRejection::AlreadyGone | AfterRejection::Adopt => true,
            AfterRejection::NotRemoved(..) => recorded,
            AfterRejection::Unreadable(_) => false,
        }
    }
}

pub(crate) fn after_rejection(saved: &SavedRead, rejected: Option<&SessionKey>) -> AfterRejection {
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
    /// The digest ([`SessionKey::digest`]) of the session Linear refused,
    /// when known: while that session is still saved (the Keychain didn't
    /// let it be removed), the sign-in stays ended. Never a token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refused: Option<String>,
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

/// Write the record (private, and atomic: a temp file renamed). A failure
/// is logged and returned: an ending whose record wasn't written is kept
/// in memory until one is ([`Unrecorded`]).
pub(crate) fn write_record(path: &Path, record: &SignInRecord) -> Result<(), String> {
    let written = serde_json::to_vec_pretty(record)
        .map_err(std::io::Error::other)
        .and_then(|json| crate::state_files::write_private(path, &json));
    written.map_err(|e| {
        log::warn!("could not save {}: {e}", path.display());
        e.to_string()
    })
}

/// What the Keychain holds for the sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Keychain {
    /// A sign-in, and which.
    Present(SessionKey),
    Missing,
    Unreadable(String),
}

impl Keychain {
    pub(crate) fn of(read: &Result<Option<OAuthSession>, String>) -> Self {
        match read {
            Ok(Some(session)) => Keychain::Present(SessionKey::of(session)),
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
    let gone = |ended: Ended| {
        let toast = !ended.announced;
        let announced = Ended { announced: true, ..ended.clone() };
        let write = changed(SignInRecord { signed_in: true, ended: Some(announced) });
        (Standing::Gone { ended, toast }, write)
    };
    match keychain {
        // The session Linear refused, still saved: still ended.
        Keychain::Present(key) if still_refused(record, key) => gone(record.ended.clone().expect("checked")),
        // Any other: signed in (again).
        Keychain::Present(_) => (Standing::SignedIn, changed(SignInRecord::signed_in())),
        Keychain::Missing if record.signed_in => gone(record.ended.clone().unwrap_or_else(|| Ended {
            reason: REMOVED_ELSEWHERE.to_string(),
            at: now.to_string(),
            announced: false,
            refused: None,
        })),
        Keychain::Missing => (Standing::SignedOut, None),
        Keychain::Unreadable(e) => (Standing::Unreadable(e.clone()), None),
    }
}

/// An ending a standing check showed (its toast raised) but couldn't
/// write to the record, and which record file it was ([`record_stamp`]):
/// kept in memory so the next check neither announces nor dates it again,
/// and writes it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unwritten {
    pub(crate) ended: Ended,
    pub(crate) stamp: RecordStamp,
}

/// Which record file is there: when it was last changed and the file
/// itself (device and inode). Every write renames a new file over the
/// record, a different file from the one it replaces, so a sign-in made
/// since (here or elsewhere) has another stamp even within the same clock
/// tick. Unix only: see [`record_stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct RecordStamp {
    modified: SystemTime,
    file: (u64, u64),
}

/// The record file's stamp, `None` when there is none or it can't be
/// read: a kept ending is then never reused (announcing a loss twice is
/// better than hiding another). Always `None` off Unix: Windows has no
/// file id in stable std, and a file renamed over the record can take the
/// old one's creation time (NTFS tunneling), so the change time alone
/// can't tell another sign-in's record from this one.
pub(crate) fn record_stamp(path: &Path) -> Option<RecordStamp> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(RecordStamp { modified: meta.modified().ok()?, file: (meta.dev(), meta.ino()) })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// `record`, with the ending a failed write left unwritten (`unwritten`),
/// only while it is still that sign-in's: the record file is unchanged
/// since (`stamp`, now), still says signed in with no ending, and the
/// entry is still missing. A sign-in made since (here or elsewhere)
/// rewrote the file, so its own loss is announced and dated anew. The
/// record unchanged otherwise.
pub(crate) fn with_unwritten(
    record: &SignInRecord,
    unwritten: Option<&Unwritten>,
    stamp: Option<RecordStamp>,
    keychain: &Keychain,
) -> SignInRecord {
    match unwritten {
        Some(u) if Some(u.stamp) == stamp && record.signed_in && record.ended.is_none() && *keychain == Keychain::Missing => {
            SignInRecord { signed_in: true, ended: Some(Ended { announced: true, ..u.ended.clone() }) }
        }
        _ => record.clone(),
    }
}

/// What a standing check keeps for the next one: the Gone ending it
/// showed but couldn't write (`failed`), or, when the Keychain couldn't be
/// read (that check learned nothing), the one kept `before`. Nothing once
/// the sign-in is found signed in, signed out or its ending written.
pub(crate) fn keep_unwritten(before: Option<Unwritten>, standing: &Standing, failed: Option<Unwritten>) -> Option<Unwritten> {
    match standing {
        Standing::Unreadable(_) => before,
        Standing::Gone { .. } => failed,
        Standing::SignedIn | Standing::SignedOut => None,
    }
}

/// The saved sign-in as a connection may use it: a session whose ending
/// `record` keeps (Linear refused it, and the Keychain didn't let it go) is
/// none, so no call or renewal sends it again.
pub(crate) fn usable(read: SavedRead, record: &SignInRecord) -> SavedRead {
    match read {
        Ok(Some(session)) if still_refused(record, &SessionKey::of(&session)) => Ok(None),
        other => other,
    }
}

/// An ending this app found that may not be recorded yet: the sessions
/// Linear's refusal ended, and the ending to record for them. Kept in
/// memory from the moment it is found until a step holding the lock
/// records it, removes the session, or finds another one saved, so a
/// cleanup that is still waiting for the lock, or gave up on it, never
/// lets the refused session count as signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unrecorded {
    pub(crate) refused: Refused,
    pub(crate) ended: Ended,
}

/// `record`, with the ending of a refusal in `pending` that ended the saved
/// session (`saved`), when `record` doesn't keep it already. The record
/// unchanged when the saved session is another, none, or unreadable.
pub(crate) fn with_unrecorded(record: &SignInRecord, pending: &[Unrecorded], saved: &SavedRead) -> SignInRecord {
    let Ok(Some(session)) = saved else {
        return record.clone();
    };
    let key = SessionKey::of(session);
    if still_refused(record, &key) {
        return record.clone();
    }
    match pending.iter().find(|p| p.refused.ends(&key)) {
        Some(p) => SignInRecord {
            signed_in: true,
            ended: Some(Ended { refused: Some(key.digest().to_string()), ..p.ended.clone() }),
        },
        None => record.clone(),
    }
}

/// Whether the saved session `key` is the one whose ending `record` keeps.
pub(crate) fn still_refused(record: &SignInRecord, key: &SessionKey) -> bool {
    record.signed_in
        && record.ended.as_ref().and_then(|e| e.refused.as_deref()) == Some(key.digest())
}

/// What recording an ending (`reason`, at `now`; `refused`, the session
/// Linear refused) does to `record`: the record to write, the ending to
/// show, and whether to raise the toast. An ending already recorded for
/// this sign-in (another instance's, or the standing check's) keeps its
/// reason and time, and its toast is raised once only. `None` for the
/// ending when the user had signed out on purpose (or never signed in).
pub(crate) fn record_ending(
    record: &SignInRecord,
    reason: &str,
    now: &str,
    refused: Option<&SessionKey>,
) -> (Option<SignInRecord>, Option<Ended>, bool) {
    if !record.signed_in {
        return (None, None, false);
    }
    let digest = refused.map(|k| k.digest().to_string());
    let same_ending = |e: &Ended| match (&e.refused, &digest) {
        (Some(was), Some(now)) => was == now,
        _ => true,
    };
    let (ended, toast) = match record.ended.clone().filter(same_ending) {
        Some(was) => {
            let toast = !was.announced;
            (Ended { announced: true, refused: was.refused.or(digest), ..was }, toast)
        }
        None => (Ended { reason: reason.to_string(), at: now.to_string(), announced: true, refused: digest }, true),
    };
    let new = SignInRecord { signed_in: true, ended: Some(ended.clone()) };
    ((new != *record).then_some(new), Some(ended), toast)
}

/// Record an ending in the record at `path` ([`record_ending`]; the
/// caller holds the lock): the ending to show, whether to raise the toast,
/// and whether the record on disk keeps it now. Not when it couldn't be
/// written, nor when the user had signed out on purpose (no ending).
pub(crate) fn record_ended(path: &Path, reason: &str, now: &str, refused: Option<&SessionKey>) -> (Option<Ended>, bool, bool) {
    let record = read_record(path);
    let (write, ended, toast) = record_ending(&record, reason, now, refused);
    let recorded = ended.is_some() && write.is_none_or(|record| write_record(path, &record).is_ok());
    (ended, toast, recorded)
}

/// The standing check's step under the lock, over the saved sign-in
/// (`vault`) and the record at `path`: the endings `pending` holds that
/// aren't recorded yet are recorded, and a refused session still saved is
/// removed if it can be. Returns the saved sign-in as it is now, and
/// whether `pending` is settled: its ending is on disk, its session is
/// removed, or the session saved is another (or none). Never while the
/// entry can't be read, nor while the refused session stays and its ending
/// couldn't be written: then the endings stay in memory.
pub(crate) async fn settle_pending(vault: &dyn Vault, path: &Path, pending: &[Unrecorded]) -> (SavedRead, bool) {
    let mut saved = vault.read().await;
    let read = saved.is_ok();
    let on_disk = read_record(path);
    let record = with_unrecorded(&on_disk, pending, &saved);
    let recorded = record == on_disk || write_record(path, &record).is_ok();
    let mut removed = false;
    if let Ok(Some(session)) = &saved
        && still_refused(&record, &SessionKey::of(session))
    {
        match vault.remove().await {
            Ok(()) => {
                removed = true;
                saved = vault.read().await;
            }
            Err(e) => log::warn!("still couldn't forget the refused Linear sign-in: {e}"),
        }
    }
    (saved, read && (recorded || removed))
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

    fn expired_session(refresh: &str, access: &str) -> OAuthSession {
        let mut s = session(Some(refresh), access);
        s.tokens.expires_at = Some(SystemTime::now() + Duration::from_secs(5));
        s
    }

    fn key(refresh: &str) -> SessionKey {
        SessionKey::of(&session(Some(refresh), "a"))
    }

    fn issued(refresh: &str) -> Refusal {
        Refusal { issued: Some(key(refresh)), fresh: false }
    }

    #[test]
    fn a_refresh_that_could_not_reach_linear_keeps_the_sign_in() {
        let failed = classify(Some(&challenge()), Some(&Refresh::Transient("timed out".into())), None);
        assert_eq!(failed, Some(Failure::Call("Couldn't renew the Linear sign-in (timed out). Try again.".into())));
    }

    #[test]
    fn only_linear_ending_the_sign_in_signs_out() {
        let c = Some(challenge());
        let c = c.as_ref();
        let rejected = Refresh::Rejected { code: "invalid_grant".into(), key: key("r") };
        // Not about the sign-in.
        assert_eq!(classify(None, Some(&rejected), None), None);
        // Refused refresh token: signed out, naming the code and the session.
        assert_eq!(
            classify(c, Some(&rejected), None),
            Some(Failure::SignedOut { reason: "Linear ended the sign-in (invalid_grant)".into(), rejected: Some(Refused::of(key("r"))) })
        );
        // No refresh token to renew with.
        let no_refresh = SessionKey::of(&session(None, "a"));
        assert!(matches!(
            classify(c, Some(&Refresh::NoRefreshToken(no_refresh)), None),
            Some(Failure::SignedOut { rejected: Some(_), .. })
        ));
        // The entry went: nothing to delete.
        assert_eq!(
            classify(c, Some(&Refresh::Gone), None),
            Some(Failure::SignedOut { reason: REMOVED_ELSEWHERE.into(), rejected: None })
        );
        // A 401 to the bearer Linear had just issued.
        assert_eq!(
            classify(c, Some(&Refresh::Refreshed(key("new"))), Some(&issued("new"))),
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(Refused::of(key("new"))) })
        );
        // A 401 to a bearer it started with, took from another instance, or
        // none at all: kept.
        let other = Refusal { issued: None, fresh: false };
        assert!(matches!(classify(c, Some(&Refresh::Refreshed(key("new"))), Some(&other)), Some(Failure::Call(_))));
        assert!(matches!(classify(c, Some(&Refresh::Adopted(key("new"))), Some(&other)), Some(Failure::Call(_))));
        assert!(matches!(classify(c, None, None), Some(Failure::Call(_))));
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

    fn present() -> Keychain {
        Keychain::Present(key("r1"))
    }

    #[test]
    fn a_new_bearer_with_the_same_refresh_token_is_another_session() {
        let old = session(Some("r1"), "a1");
        let new = session(Some("r1"), "a2");
        assert_ne!(SessionKey::of(&old), SessionKey::of(&new));
        // Another client registration too.
        let mut other_client = old.clone();
        other_client.client_registration.client_id = "other".into();
        assert_ne!(SessionKey::of(&old), SessionKey::of(&other_client));
        // No refresh token is not an empty one.
        assert_ne!(SessionKey::of(&session(None, "a1")), SessionKey::of(&session(Some(""), "a1")));
        // A session read back from the Keychain's JSON is the same one.
        let mut dated = expired_session("r1", "a1");
        dated.tokens.expires_at = Some(SystemTime::UNIX_EPOCH + Duration::from_millis(1_797_030_727_123));
        let back: OAuthSession = serde_json::from_slice(&serde_json::to_vec(&dated).unwrap()).unwrap();
        assert_eq!(SessionKey::of(&back), SessionKey::of(&dated));
        // The digest shows no token.
        let digest = SessionKey::of(&old).digest().to_string();
        assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()), "{digest}");
    }

    #[test]
    fn another_instances_new_bearer_is_taken_and_never_deleted() {
        // The other instance got a new bearer; Linear kept the refresh token.
        let mine = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(session(Some("r1"), "a2")));
        let t = tokens(&store, &linear(renewed), mine.clone());
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Adopted);
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        // A 401 to the old bearer: the cleanup keeps the new one.
        let refused = SessionKey::of(&mine);
        assert_eq!(futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(refused.clone())), &SignInRecord::default())), AfterRejection::Adopt);
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        // And a renewal of the old one isn't saved over it.
        let saved = futures::executor::block_on(save_if_same(&*store, &refused, session(Some("r2"), "a3")));
        assert!(matches!(saved, Saved::Replaced(_)));
    }

    /// Linear rotating refresh tokens: `r1` is renewed once, as `a2`/`r2`;
    /// sent again afterwards it is refused (`invalid_grant`). The first
    /// answer waits for `gate`.
    struct RotatingLinear {
        used: Mutex<Vec<String>>,
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl HttpClient for RotatingLinear {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, mut req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let mut body = String::new();
            futures::AsyncReadExt::read_to_string(req.body_mut(), &mut body).now_or_never().unwrap().unwrap();
            let refresh = url::form_urlencoded::parse(body.as_bytes())
                .find(|(k, _)| k == "refresh_token")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let reused = {
                let mut used = self.used.lock().unwrap();
                let reused = used.contains(&refresh);
                used.push(refresh.clone());
                reused
            };
            let gate = self.gate.lock().unwrap().take();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                let (status, body) =
                    if reused { (400, r#"{"error":"invalid_grant"}"#.to_string()) } else { renewed(&refresh)? };
                Ok(Response::builder().status(status).body(AsyncBody::from(body))?)
            }
            .boxed()
        }
    }

    #[test]
    fn two_instances_never_renew_the_same_refresh_token() {
        use futures::task::LocalSpawnExt as _;
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let http = Arc::new(RotatingLinear { used: Mutex::new(Vec::new()), gate: Mutex::new(Some(gate)) });
        // Two instances: each its own provider, one Keychain and one lock.
        let a = Arc::new(LinearTokens::new(s.clone(), http.clone(), store.clone(), 1, never()));
        let b = Arc::new(LinearTokens::new(s, http.clone(), store.clone(), 1, never()));
        let mut pool = futures::executor::LocalPool::new();
        let spawner = pool.spawner();
        let results = Arc::new(Mutex::new(Vec::new()));
        for (name, t) in [("a", a.clone()), ("b", b.clone())] {
            let results = results.clone();
            spawner
                .spawn_local(async move {
                    let renewed = t.try_refresh().await.unwrap();
                    results.lock().unwrap().push((name, renewed));
                })
                .unwrap();
            // A's token request is out (and its answer delayed) before B starts.
            pool.run_until_stalled();
        }
        assert_eq!(http.used.lock().unwrap().len(), 1, "B waits for A's renewal, not racing it");
        open_gate.send(()).unwrap();
        pool.run();
        assert_eq!(*http.used.lock().unwrap(), ["r1"], "r1 is sent once");
        assert_eq!(*results.lock().unwrap(), [("a", true), ("b", true)]);
        assert_eq!(store.refresh_token().as_deref(), Some("r2"), "A's renewal is saved");
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        assert!(matches!(b.last_refresh().1, Some(Refresh::Adopted(_))), "B takes it");
        assert_eq!(b.access_token().as_deref(), Some("a2"));
    }

    #[test]
    fn a_token_request_that_never_answers_gives_up_and_keeps_the_sign_in() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        // Never opened (its sender kept, so it never closes either).
        let (_never_opened, gate) = futures::channel::oneshot::channel::<()>();
        let http = Arc::new(RotatingLinear { used: Mutex::new(Vec::new()), gate: Mutex::new(Some(gate)) });
        let fired: Sleep = Arc::new(|_| futures::future::ready(()).boxed());
        let t = Arc::new(LinearTokens::new(s, http, store.clone(), 1, fired));
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.last_refresh().1, Some(Refresh::Transient("Linear didn't answer within 30 seconds".into())));
        assert_eq!(store.saves.load(Ordering::SeqCst) + store.removes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_refused_session_the_keychain_kept_stays_ended() {
        let refused = SessionKey::of(&session(Some("refresh-secret"), "access-secret"));
        let store = FakeStore::holding(Some(session(Some("refresh-secret"), "access-secret")));
        store.refuse_removes.store(true, Ordering::SeqCst);
        let then = futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(refused.clone())), &SignInRecord::default()));
        assert_eq!(then, AfterRejection::NotRemoved("removal refused".into(), refused.clone()));
        // Recorded with its digest.
        let (write, ended, toast) = record_ending(&SignInRecord::signed_in(), "Linear ended the sign-in (invalid_grant)", NOW, Some(&refused));
        assert!(toast);
        let record = write.expect("recorded");
        assert_eq!(ended.as_ref().and_then(|e| e.refused.as_deref()), Some(refused.digest()));
        // The next check still finds it: still ended, not signed in.
        let (now, _) = standing(&record, &Keychain::Present(refused.clone()), "later");
        assert!(matches!(now, Standing::Gone { toast: false, .. }), "{now:?}");
        // A sign-in that replaced it (this app, another or an older build): signed in.
        let other = Keychain::Present(SessionKey::of(&session(Some("r9"), "a9")));
        assert_eq!(standing(&record, &other, "later"), (Standing::SignedIn, Some(SignInRecord::signed_in())));
        // Gone at last: still ended, with its own reason.
        let (now, _) = standing(&record, &Keychain::Missing, "later");
        assert!(matches!(now, Standing::Gone { ended, .. } if ended.reason.contains("invalid_grant")));
        // The record never holds a token.
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("secret"), "{json}");
    }

    #[test]
    fn one_ending_is_said_once_however_many_notice_it() {
        let refused = SessionKey::of(&session(Some("r1"), "a1"));
        // The first observer (an instance that deleted the entry) records it.
        let reason = "Linear ended the sign-in (invalid_grant)";
        let (write, ended, toast) = record_ending(&SignInRecord::signed_in(), reason, NOW, Some(&refused));
        assert!(toast);
        let record = write.unwrap();
        // A second (a cached call finding the entry gone): same reason and
        // time, no second toast, nothing to write.
        let (write, again, toast) = record_ending(&record, REMOVED_ELSEWHERE, "later", None);
        assert!(!toast);
        assert_eq!(write, None);
        assert_eq!(again, ended);
        // The standing check recorded it first (unannounced by a call):
        // the call's cleanup keeps its reason, and the toast is raised once.
        let (_, write) = standing(&SignInRecord::signed_in(), &Keychain::Missing, NOW);
        let checked = write.unwrap();
        let (write, ended, toast) = record_ending(&checked, reason, "later", Some(&refused));
        assert!(!toast, "the standing check said it already");
        assert_eq!(ended.as_ref().map(|e| (e.reason.as_str(), e.at.as_str())), Some((REMOVED_ELSEWHERE, NOW)));
        assert_eq!(write.and_then(|r| r.ended).and_then(|e| e.refused), Some(refused.digest().to_string()));
        // A deliberate sign-out: nothing recorded or said.
        assert_eq!(record_ending(&SignInRecord::signed_out(), reason, NOW, None), (None, None, false));
        // Another session refused after a new sign-in by an older build
        // (the record still has the old ending): a new ending.
        let newer = SessionKey::of(&session(Some("r9"), "a9"));
        let (_, ended, toast) = record_ending(&record, reason, "later", Some(&newer));
        assert!(toast);
        assert_eq!(ended.map(|e| e.at), Some("later".to_string()));
    }

    /// A tools/call request carrying `params` as JSON-RPC request `id`.
    fn tool_call(id: u64, params: &serde_json::Value, bearer: &str) -> Request<AsyncBody> {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params});
        Request::builder()
            .method("POST")
            .uri("https://mcp.linear.app/mcp")
            .header("Authorization", format!("Bearer {bearer}"))
            .body(AsyncBody::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    #[test]
    fn a_call_is_refused_only_when_every_request_carrying_it_got_a_401() {
        let comment = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started."}});
        let search = serde_json::json!({"name": "list_issues", "arguments": {"query": "x"}});
        // Linear takes the comment (`ok`), and refuses anything sent with `bad`.
        let http = linear_mcp(renewed, |bearer| if bearer == Some("bad") { 401 } else { 200 });
        // Each request goes out with the bearer of the session in use (and
        // saved) then: `ok`'s, or `bad`'s.
        let send = |deliveries: &Arc<Deliveries>, req: Request<AsyncBody>| {
            let bearer = req.headers()["Authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_string();
            let s = session(Some("r1"), &bearer);
            let t = tokens(&FakeStore::holding(Some(s.clone())), &http, s);
            futures::executor::block_on(Watched::new(http.clone(), t, deliveries.clone()).send(req)).unwrap()
        };
        // The comment was accepted; then another request got the final 401
        // and Zed failed every call waiting: Linear may have taken it.
        // (Every call is watched, as McpCaller watches each.)
        let deliveries = Arc::new(Deliveries::default());
        let watch = deliveries.watch(comment.clone());
        let searching = deliveries.watch(search.clone());
        send(&deliveries, tool_call(5, &comment, "ok"));
        send(&deliveries, tool_call(6, &search, "bad"));
        send(&deliveries, tool_call(6, &search, "bad"));
        assert_eq!(deliveries.finish(watch), Delivery::Unsure);
        assert_eq!(deliveries.finish(searching), Delivery::Refused);
        // Refused, and refused again after the renewal: not taken.
        let watch = deliveries.watch(comment.clone());
        send(&deliveries, tool_call(7, &comment, "bad"));
        send(&deliveries, tool_call(7, &comment, "bad"));
        assert_eq!(deliveries.finish(watch), Delivery::Refused);
        // Refused, then taken after the renewal.
        let watch = deliveries.watch(comment.clone());
        send(&deliveries, tool_call(8, &comment, "bad"));
        send(&deliveries, tool_call(8, &comment, "ok"));
        assert_eq!(deliveries.finish(watch), Delivery::Unsure);
        // Never sent (the connection died first).
        let watch = deliveries.watch(comment.clone());
        let searching = deliveries.watch(search.clone());
        send(&deliveries, tool_call(9, &search, "bad"));
        assert_eq!(deliveries.finish(watch), Delivery::Unsent);
        deliveries.finish(searching);
        // Two calls with the same body: either request may be either's.
        let first = deliveries.watch(comment.clone());
        let second = deliveries.watch(comment.clone());
        send(&deliveries, tool_call(10, &comment, "ok"));
        send(&deliveries, tool_call(11, &comment, "bad"));
        assert_eq!(deliveries.finish(first), Delivery::Unsure);
        assert_eq!(deliveries.finish(second), Delivery::Unsure);
        // Nothing is kept once a call is done.
        assert!(deliveries.watches.lock().unwrap().is_empty());
    }

    #[test]
    fn the_params_watched_are_the_params_zed_sends() {
        use context_server::types::CallToolParams;
        let args = serde_json::json!({"issueId": "u1", "body": "Run started."});
        let params = CallToolParams { name: "save_comment".into(), arguments: Some(args), meta: None };
        let deliveries = Deliveries::default();
        let watch = deliveries.watch(serde_json::to_value(&params).unwrap());
        // As Zed's client writes a request.
        let request = serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": params});
        let carried = deliveries.sending(Some(&serde_json::to_vec(&request).unwrap()));
        assert_eq!(carried, Some((vec![watch], "3".to_string())));
    }

    #[test]
    fn a_request_that_cant_be_matched_makes_every_watched_call_unsure() {
        let comment = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started."}});
        let call = |params: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": params}))
                .unwrap()
        };
        // A tool call matching no watch (the params as sent differ, or a
        // timed-out call is sent late): never taken for "unsent".
        let deliveries = Deliveries::default();
        let watch = deliveries.watch(comment.clone());
        let other = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started!"}});
        assert_eq!(deliveries.sending(Some(&call(other))), None);
        assert_eq!(deliveries.finish(watch), Delivery::Unsure);
        // A body that can't be read.
        let watch = deliveries.watch(comment.clone());
        assert_eq!(deliveries.sending(None), None);
        assert_eq!(deliveries.finish(watch), Delivery::Unsure);
        let watch = deliveries.watch(comment.clone());
        assert_eq!(deliveries.sending(Some(b"not json")), None);
        assert_eq!(deliveries.finish(watch), Delivery::Unsure);
        // Messages that are surely no tool call change nothing.
        let watch = deliveries.watch(comment);
        let listed = serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"});
        assert_eq!(deliveries.sending(Some(&serde_json::to_vec(&listed).unwrap())), None);
        let note = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 4}});
        assert_eq!(deliveries.sending(Some(&serde_json::to_vec(&note).unwrap())), None);
        assert_eq!(deliveries.finish(watch), Delivery::Unsent);
        // No watch: nothing is read.
        assert_eq!(deliveries.sending(None), None);
        assert!(deliveries.watches.lock().unwrap().is_empty());
    }

    #[test]
    fn the_standing_table() {
        let none = SignInRecord::default();
        let was_in = SignInRecord::signed_in();
        // Record yes, entry present: signed in, nothing written.
        assert_eq!(standing(&was_in, &present(), NOW), (Standing::SignedIn, None));
        // Record yes, entry missing: gone, the toast once, the record says it was.
        let (now, write) = standing(&was_in, &Keychain::Missing, NOW);
        let ended = Ended { reason: REMOVED_ELSEWHERE.into(), at: NOW.into(), announced: false, refused: None };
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
        assert_eq!(standing(&none, &present(), NOW), (Standing::SignedIn, Some(SignInRecord::signed_in())));
        assert_eq!(
            standing(&SignInRecord::signed_out(), &present(), NOW),
            (Standing::SignedIn, Some(SignInRecord::signed_in()))
        );
        // Signed in again elsewhere after an ending: the warning clears.
        assert_eq!(standing(&written, &present(), NOW), (Standing::SignedIn, Some(SignInRecord::signed_in())));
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
            ended: Some(Ended { reason: "Linear ended the sign-in (invalid_grant)".into(), at: NOW.into(), announced: true, refused: None }),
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
            ended: Some(Ended { reason: "Linear ended the sign-in (invalid_grant)".into(), at: NOW.into(), announced: true, refused: None }),
        };
        write_record(&path, &record).unwrap();
        assert_eq!(read_record(&path), record);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("token"), "{text}");
        // No temp file left beside it.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from("linear-sign-in.json")]);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(read_record(&path), SignInRecord::default(), "corrupt");
        // A deliberate sign-out leaves no warning behind.
        write_record(&path, &SignInRecord::signed_out()).unwrap();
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

    #[test]
    fn the_lock_keeps_out_a_second_holder_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = lock_path(&dir.path().join(".openorchestra"));
        let held = CredentialLock::try_take(&path).unwrap().expect("free at first");
        assert!(CredentialLock::try_take(&path).unwrap().is_none(), "held: a second holder waits");
        // One that waits gives up, changing nothing.
        let sleeps = AtomicUsize::new(0);
        let waited = futures::executor::block_on(CredentialLock::take(&path, |_| {
            sleeps.fetch_add(1, Ordering::SeqCst);
            futures::future::ready(())
        }));
        assert!(waited.is_err());
        assert_eq!(sleeps.load(Ordering::SeqCst), LOCK_TRIES as usize);
        drop(held);
        // Free again. Another test's process, forked while the lock was
        // held, keeps a copy of its descriptor until it execs (the file is
        // close-on-exec), so allow a moment, as any waiter would.
        let free = (0..400).any(|_| {
            let taken = CredentialLock::try_take(&path).unwrap().is_some();
            if !taken {
                std::thread::sleep(Duration::from_millis(5));
            }
            taken
        });
        assert!(free, "free again");
    }

    type OnRead = Box<dyn FnMut(&mut SavedRead) + Send>;
    type TokenAnswer = Box<dyn Fn(&str) -> anyhow::Result<(u16, String)> + Send + Sync>;
    type McpAnswer = Box<dyn Fn(Option<&str>) -> u16 + Send + Sync>;

    /// The saved sign-in in memory, for [`Vault`] and [`SessionStore`],
    /// counting writes and removals; `on_read` runs before each read
    /// answers (another instance acting then).
    struct FakeStore {
        saved: Mutex<SavedRead>,
        saves: AtomicUsize,
        removes: AtomicUsize,
        on_read: Mutex<Option<OnRead>>,
        refuse_writes: std::sync::atomic::AtomicBool,
        refuse_removes: std::sync::atomic::AtomicBool,
        /// The renewal lock, shared by every provider over this store (the
        /// two instances).
        renew_lock: Arc<futures::lock::Mutex<()>>,
    }

    impl FakeStore {
        fn holding(session: Option<OAuthSession>) -> Arc<Self> {
            Self::reading(Ok(session))
        }

        fn reading(saved: SavedRead) -> Arc<Self> {
            Arc::new(FakeStore {
                saved: Mutex::new(saved),
                saves: AtomicUsize::new(0),
                removes: AtomicUsize::new(0),
                on_read: Mutex::new(None),
                refuse_writes: std::sync::atomic::AtomicBool::new(false),
                refuse_removes: std::sync::atomic::AtomicBool::new(false),
                renew_lock: Arc::new(futures::lock::Mutex::new(())),
            })
        }

        fn set(&self, saved: SavedRead) {
            *self.saved.lock().unwrap() = saved;
        }

        fn refresh_token(&self) -> Option<String> {
            self.saved.lock().unwrap().clone().ok().flatten().and_then(|s| s.tokens.refresh_token)
        }

        fn read_now(&self) -> SavedRead {
            let mut saved = self.saved.lock().unwrap();
            if let Some(on_read) = self.on_read.lock().unwrap().as_mut() {
                on_read(&mut saved);
            }
            saved.clone()
        }
    }

    impl Vault for FakeStore {
        fn read(&self) -> LocalBoxFuture<'static, SavedRead> {
            let saved = self.read_now();
            async move { saved }.boxed_local()
        }
        fn write(&self, session: OAuthSession) -> LocalBoxFuture<'static, Result<(), String>> {
            if self.refuse_writes.load(Ordering::SeqCst) {
                return async { Err("write refused".to_string()) }.boxed_local();
            }
            self.saves.fetch_add(1, Ordering::SeqCst);
            self.set(Ok(Some(session)));
            async { Ok(()) }.boxed_local()
        }
        fn remove(&self) -> LocalBoxFuture<'static, Result<(), String>> {
            if self.refuse_removes.load(Ordering::SeqCst) {
                return async { Err("removal refused".to_string()) }.boxed_local();
            }
            self.removes.fetch_add(1, Ordering::SeqCst);
            self.set(Ok(None));
            async { Ok(()) }.boxed_local()
        }
    }

    impl SessionStore for FakeStore {
        fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
            let lock = self.renew_lock.clone();
            async move { Ok(Box::new(lock.lock_owned().await) as RenewGuard) }.boxed()
        }
        fn load(&self) -> BoxFuture<'static, SavedRead> {
            let saved = self.read_now();
            async move { saved }.boxed()
        }
        fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved> {
            // The fake's steps are ready at once.
            let saved = save_if_same(self, &expected, session).now_or_never().expect("ready");
            async move { saved }.boxed()
        }
    }

    /// Linear: its token endpoint answers each request with `answer` (given
    /// the refresh token sent), and its MCP endpoint with `mcp` (given the
    /// bearer sent), each after yielding once (so two renewals really
    /// overlap), counting token requests.
    struct FakeLinear {
        answer: TokenAnswer,
        mcp: McpAnswer,
        requests: AtomicUsize,
        /// Requests to the MCP endpoint (calls).
        calls: AtomicUsize,
    }

    impl HttpClient for FakeLinear {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, mut req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let answer = if req.uri().path() == "/token" {
                self.requests.fetch_add(1, Ordering::SeqCst);
                let mut body = String::new();
                futures::AsyncReadExt::read_to_string(req.body_mut(), &mut body).now_or_never().unwrap().unwrap();
                let refresh = url::form_urlencoded::parse(body.as_bytes())
                    .find(|(k, _)| k == "refresh_token")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                (self.answer)(&refresh)
            } else {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let bearer = req
                    .headers()
                    .get("Authorization")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "));
                Ok(((self.mcp)(bearer), "{}".to_string()))
            };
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

    fn linear(answer: impl Fn(&str) -> anyhow::Result<(u16, String)> + Send + Sync + 'static) -> Arc<FakeLinear> {
        linear_mcp(answer, |_| 200)
    }

    fn linear_mcp(
        answer: impl Fn(&str) -> anyhow::Result<(u16, String)> + Send + Sync + 'static,
        mcp: impl Fn(Option<&str>) -> u16 + Send + Sync + 'static,
    ) -> Arc<FakeLinear> {
        Arc::new(FakeLinear {
            answer: Box::new(answer),
            mcp: Box::new(mcp),
            requests: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        })
    }

    fn tokens(store: &Arc<FakeStore>, http: &Arc<FakeLinear>, session: OAuthSession) -> Arc<LinearTokens> {
        Arc::new(LinearTokens::new(session, http.clone(), store.clone(), 7, never()))
    }

    /// A timer that never fires.
    fn never() -> Sleep {
        Arc::new(|_| futures::future::pending().boxed())
    }

    /// Linear renews refresh token `r1` as `a2`/`r2`, `r2` as `a3`/`r3` and so on.
    fn renewed(refresh: &str) -> anyhow::Result<(u16, String)> {
        let n: u32 = refresh.trim_start_matches('r').parse().unwrap_or(0) + 1;
        Ok((200, format!(r#"{{"access_token":"a{n}","refresh_token":"r{n}","token_type":"Bearer","expires_in":3600}}"#)))
    }

    /// One call as Zed v1.32.0's `HttpTransport::send_message` makes it, as
    /// far as the sign-in goes: renew first when there is no usable token,
    /// send, and on a 401 renew and send once more. `true` when it gave up
    /// on a 401 (the transport's challenge), an error when a request failed.
    async fn zed_send(t: &Arc<LinearTokens>, http: &Arc<dyn HttpClient>) -> anyhow::Result<bool> {
        let watched = Watched::new(http.clone(), t.clone(), Arc::new(Deliveries::default()));
        let send = |token: Option<String>| {
            let mut req = Request::builder().method("POST").uri("https://mcp.linear.app/mcp");
            if let Some(token) = token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            watched.send(req.body(AsyncBody::empty()).unwrap())
        };
        if t.access_token().is_none() {
            t.try_refresh().await.ok();
        }
        if send(t.access_token()).await?.status().as_u16() != 401 {
            return Ok(false);
        }
        if !t.try_refresh().await.unwrap_or(false) {
            return Ok(true);
        }
        Ok(send(t.access_token()).await?.status().as_u16() == 401)
    }

    fn call(t: &Arc<LinearTokens>, http: &Arc<FakeLinear>) -> Option<Failure> {
        let mark = t.mark();
        let http: Arc<dyn HttpClient> = http.clone();
        let challenged = futures::executor::block_on(zed_send(t, &http)).expect("every request answered");
        t.failure_since(mark, challenged.then(challenge).as_ref())
    }

    #[test]
    fn a_network_error_is_transient() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(|_| Err(anyhow::anyhow!("connection reset")));
        let t = tokens(&store, &http, s);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert!(matches!(t.last_refresh(), (1, Some(Refresh::Transient(why))) if why.contains("connection reset")));
        // A server error too.
        let s = session(Some("r1"), "a1");
        let http = linear(|_| Ok((503, "busy".into())));
        let t = tokens(&store, &http, s);
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert_eq!(t.last_refresh().1, Some(Refresh::Transient("Linear answered 503".into())));
        assert_eq!(store.saves.load(Ordering::SeqCst), 0, "nothing saved");
    }

    #[test]
    fn invalid_grant_is_a_rejection() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(|_| Ok((400, r#"{"error":"invalid_grant","error_description":"expired"}"#.into())));
        let t = tokens(&store, &http, s.clone());
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(
            t.last_refresh().1,
            Some(Refresh::Rejected { code: "invalid_grant".into(), key: SessionKey::of(&s) })
        );
        // Another OAuth error isn't Linear ending the sign-in.
        let http = linear(|_| Ok((400, r#"{"error":"temporarily_unavailable"}"#.into())));
        let t = tokens(&store, &http, s);
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert_eq!(
            t.last_refresh().1,
            Some(Refresh::Transient("Linear answered 400, temporarily_unavailable".into()))
        );
    }

    #[test]
    fn a_server_error_is_never_a_rejection_and_its_body_is_never_shown() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        // A 5xx that reads like a rejection: kept.
        let http = linear(|_| Ok((502, r#"{"error":"invalid_grant","error_description":"secret-xyz"}"#.into())));
        let t = tokens(&store, &http, s.clone());
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert_eq!(t.last_refresh().1, Some(Refresh::Transient("Linear answered 502, invalid_grant".into())));
        // A body echoing a secret, as an error or as an odd answer: not shown.
        for answer in [(400, "refresh_token=r1 secret-xyz"), (200, "not json secret-xyz")] {
            let http = linear(move |_| Ok((answer.0, answer.1.to_string())));
            let t = tokens(&store, &http, s.clone());
            futures::executor::block_on(t.try_refresh()).unwrap();
            let shown = format!("{:?}", t.last_refresh().1);
            assert!(!shown.contains("secret") && !shown.contains("r1"), "{shown}");
        }
        // An odd OAuth code is left out.
        let http = linear(|_| Ok((400, r#"{"error":"Bearer r1 secret-xyz"}"#.into())));
        let t = tokens(&store, &http, s.clone());
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert_eq!(t.last_refresh().1, Some(Refresh::Transient("Linear answered 400".into())));
        // So is a code-shaped one that isn't an OAuth code (a short
        // lowercase token echoed back).
        let http = linear(|_| Ok((400, r#"{"error":"lowercase_secret_xyz"}"#.into())));
        let t = tokens(&store, &http, s.clone());
        futures::executor::block_on(t.try_refresh()).unwrap();
        assert_eq!(t.last_refresh().1, Some(Refresh::Transient("Linear answered 400".into())));
        // A connection error that names a token: redacted, and kept short.
        let long = format!("reset while sending r1 {}", "x".repeat(400));
        let http = linear(move |_| Err(anyhow::anyhow!("{long}")));
        let t = tokens(&store, &http, s);
        futures::executor::block_on(t.try_refresh()).unwrap();
        let Some(Refresh::Transient(why)) = t.last_refresh().1 else { panic!() };
        assert!(why.contains("[redacted]") && !why.contains("r1") && why.chars().count() <= 120, "{why}");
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
        let http = linear(|_| Err(anyhow::anyhow!("offline")));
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
        let http = linear(|_| Ok((400, r#"{"error":"invalid_grant"}"#.into())));
        let t = tokens(&store, &http, mine);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(http.requests.load(Ordering::SeqCst), 0, "Linear not asked");
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        assert!(matches!(t.last_refresh().1, Some(Refresh::Adopted(_))));
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_expired_saved_sign_in_is_taken_and_renewed() {
        let mine = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(expired_session("r5", "a5")));
        let http = linear(renewed);
        let t = tokens(&store, &http, mine);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(http.requests.load(Ordering::SeqCst), 1);
        assert_eq!(t.last_refresh().1, Some(Refresh::Refreshed(SessionKey::of(&session(Some("r6"), "a6")))));
        assert_eq!(t.access_token().as_deref(), Some("a6"));
        assert_eq!(store.refresh_token().as_deref(), Some("r6"), "saved over the one it took");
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
        assert_eq!(t.access_token(), None, "retired");
        // An unreadable entry: nothing is renewed (another instance may have
        // renewed it already, and Linear would refuse the refresh token it
        // replaced), nothing is written, and the sign-in is kept.
        let store = FakeStore::reading(Err("locked".into()));
        let t = tokens(&store, &http, session(Some("r1"), "a1"));
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert!(matches!(t.last_refresh().1, Some(Refresh::Transient(why)) if why.contains("locked")));
        assert_eq!(http.requests.load(Ordering::SeqCst), 0, "no token request");
        assert_eq!(t.access_token().as_deref(), Some("a1"), "kept, not retired");
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_renewal_that_could_not_be_saved_is_kept_over_the_older_saved_one() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        store.refuse_writes.store(true, Ordering::SeqCst);
        let http = linear(renewed);
        let t = tokens(&store, &http, s);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(store.refresh_token().as_deref(), Some("r1"), "not saved");
        // The saved one is older, not another instance's: not taken. Saving
        // the renewal is tried again before the call, and fails again.
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        assert_eq!(store.refresh_token().as_deref(), Some("r1"));
        // The Keychain takes writes again: the next call's check saves the
        // renewal, with no token request.
        store.refuse_writes.store(false, Ordering::SeqCst);
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
        assert_eq!(store.refresh_token().as_deref(), Some("r2"));
        assert_eq!(http.requests.load(Ordering::SeqCst), 1);
        // Saved once: the next check writes nothing.
        let saves = store.saves.load(Ordering::SeqCst);
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
        assert_eq!(store.saves.load(Ordering::SeqCst), saves);
        // A new provider (the app relaunched) starts from the rotated one.
        let relaunched = tokens(&store, &http, store.read_now().unwrap().unwrap());
        assert_eq!(relaunched.access_token().as_deref(), Some("a2"));
        // The next renewal uses the newest refresh token, and saves over it.
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(store.refresh_token().as_deref(), Some("r3"));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
    }

    #[test]
    fn a_refused_renewal_that_was_never_saved_ends_the_saved_sign_in_it_came_from() {
        // A (r1) is renewed as B (r2), but saving B fails: A stays saved, and
        // B is used from memory. Linear then refuses B, a token it just
        // issued.
        let a = session(Some("r1"), "a1");
        let (ka, kb) = (SessionKey::of(&a), SessionKey::of(&session(Some("r2"), "a2")));
        let store = FakeStore::holding(Some(a.clone()));
        store.refuse_writes.store(true, Ordering::SeqCst);
        let http = linear_mcp(renewed, |_| 401);
        let t = tokens(&store, &http, a.clone());
        let failed = call(&t, &http);
        assert_eq!(store.refresh_token().as_deref(), Some("r1"), "B was never saved");
        let refused = Refused { key: kb.clone(), renewed_from: Some(ka.clone()) };
        assert_eq!(
            failed,
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(refused.clone()) })
        );
        // A refresh Linear refuses names it too.
        let store = FakeStore::holding(Some(a.clone()));
        store.refuse_writes.store(true, Ordering::SeqCst);
        let http = linear(|r| if r == "r1" { renewed(r) } else { Ok((400, r#"{"error":"invalid_grant"}"#.into())) });
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = LinearTokens::new(a.clone(), http, store.clone(), 3, never()).reporting_to(endings);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        let ending = next_ending(&mut found).expect("said");
        assert_eq!(ending.rejected.as_ref(), Some(&refused));
        // The cleanup: A, unchanged, is that sign-in, so it is deleted and
        // the sign-in ends (never taken for a newer one).
        let then = futures::executor::block_on(delete_if_refused(&*store, Some(&refused), &SignInRecord::signed_in()));
        assert_eq!(then, AfterRejection::Delete);
        assert_eq!(store.removes.load(Ordering::SeqCst), 1);
        // A sign-in saved since in its place (another instance, or the user
        // signing in again) is newer: kept.
        let replaced = FakeStore::holding(Some(session(Some("r9"), "a9")));
        let then = futures::executor::block_on(delete_if_refused(&*replaced, Some(&refused), &SignInRecord::signed_in()));
        assert_eq!(then, AfterRejection::Adopt);
        assert_eq!(replaced.removes.load(Ordering::SeqCst), 0);
        // A, unchanged, that the Keychain won't let go: the ending names A,
        // so the record keeps it ended and no connect uses it again.
        let kept = FakeStore::holding(Some(a.clone()));
        kept.refuse_removes.store(true, Ordering::SeqCst);
        let then = futures::executor::block_on(delete_if_refused(&*kept, Some(&refused), &SignInRecord::signed_in()));
        assert_eq!(then, AfterRejection::NotRemoved("removal refused".into(), ka.clone()));
        let (write, _, toast) = record_ending(&SignInRecord::signed_in(), &ending.reason, NOW, Some(&ka));
        assert!(toast);
        let record = write.expect("recorded");
        assert!(matches!(standing(&record, &Keychain::Present(ka.clone()), "later").0, Standing::Gone { .. }));
        assert!(matches!(usable(Ok(Some(a.clone())), &record), Ok(None)));
        // Naming B alone (what the app did before) took A for a newer
        // sign-in and said the app was signed in again.
        let before = FakeStore::holding(Some(a));
        let then = futures::executor::block_on(delete_if_refused(&*before, Some(&Refused::of(kb)), &SignInRecord::signed_in()));
        assert_eq!(then, AfterRejection::Adopt);
    }

    #[test]
    fn a_sign_out_during_a_renewal_is_not_undone() {
        // Another instance signs out while Linear answers.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let elsewhere = store.clone();
        let http = linear(move |r| {
            elsewhere.set(Ok(None));
            renewed(r)
        });
        let t = tokens(&store, &http, s);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.last_refresh().1, Some(Refresh::Gone));
        assert!(matches!(&*store.saved.lock().unwrap(), Ok(None)), "not saved back");
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
        assert_eq!(t.access_token(), None, "its tokens aren't offered either");
    }

    #[test]
    fn a_sign_in_during_a_renewal_is_not_overwritten() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let elsewhere = store.clone();
        let http = linear(move |r| {
            elsewhere.set(Ok(Some(session(Some("r9"), "a9"))));
            renewed(r)
        });
        let t = tokens(&store, &http, s);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(store.refresh_token().as_deref(), Some("r9"), "the new sign-in stays");
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
        assert_eq!(t.access_token().as_deref(), Some("a9"), "and is used");
        assert!(matches!(t.last_refresh().1, Some(Refresh::Adopted(_))));
    }

    #[test]
    fn a_refused_token_linear_just_issued_signs_out() {
        // The token has expired: renewed before the call, and again on its
        // 401; Linear refuses the second one too.
        let mine = expired_session("r1", "a1");
        let store = FakeStore::holding(Some(mine.clone()));
        let http = linear_mcp(renewed, |_| 401);
        let t = tokens(&store, &http, mine);
        let failed = call(&t, &http);
        assert_eq!(http.requests.load(Ordering::SeqCst), 2);
        let refused = SessionKey::of(&session(Some("r3"), "a3"));
        assert_eq!(
            failed,
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(Refused::of(refused.clone())) })
        );
        // It is the saved one, so it is the one deleted.
        assert_eq!(futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(refused.clone())), &SignInRecord::default())), AfterRejection::Delete);
        assert_eq!(store.removes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_refused_token_from_another_instance_keeps_the_sign_in() {
        // Another instance saved a newer sign-in; Linear refuses its token
        // (and only answers a token this one was issued).
        let mine = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(session(Some("r5"), "a5")));
        let http = linear_mcp(renewed, |bearer| if bearer == Some("a5") || bearer == Some("a1") { 401 } else { 200 });
        let t = tokens(&store, &http, mine);
        // Taken as the request leaves (never sent with a1), refused, renewed
        // and sent again: the call goes through.
        assert_eq!(call(&t, &http), None);
        assert_eq!(store.refresh_token().as_deref(), Some("r6"));
        assert_eq!(http.calls.load(Ordering::SeqCst), 2);
        // Refused again after its renewal too: try again, kept.
        let store = FakeStore::holding(Some(session(Some("r5"), "a5")));
        let http = linear_mcp(|_| Err(anyhow::anyhow!("offline")), |_| 401);
        let t = tokens(&store, &http, session(Some("r1"), "a1"));
        assert!(matches!(call(&t, &http), Some(Failure::Call(_))), "try again");
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        // Its expired session is renewed before it is used, never sent bare.
        let mine = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(expired_session("r5", "a5")));
        let http = linear_mcp(renewed, |bearer| if bearer == Some("a6") { 200 } else { 401 });
        let t = tokens(&store, &http, mine);
        assert_eq!(call(&t, &http), None);
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_sign_out_elsewhere_stops_a_kept_connection() {
        // The token is still good, so no renewal would notice.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let t = tokens(&store, &linear(renewed), s.clone());
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
        store.set(Ok(None));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Gone);
        assert_eq!(t.access_token(), None, "retired: no call sends its token");
        // Another instance's newer sign-in is used instead.
        let t = tokens(&store, &linear(renewed), s);
        store.set(Ok(Some(session(Some("r7"), "a7"))));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Adopted);
        assert_eq!(t.access_token().as_deref(), Some("a7"));
        // An unreadable one keeps the one in use, but can't vouch for it.
        store.set(Err("locked".into()));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Unverified("locked".into()));
        assert_eq!(t.access_token().as_deref(), Some("a7"), "kept, not retired");
    }

    #[test]
    fn cleanup_after_a_rejection_keeps_a_replacement() {
        let refused = key("r1");
        // Replaced (renewed or signed in elsewhere) before the cleanup read.
        let store = FakeStore::holding(Some(session(Some("r1"), "a1")));
        *store.on_read.lock().unwrap() = Some(Box::new(|saved| *saved = Ok(Some(session(Some("r2"), "a2")))));
        assert_eq!(futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(refused.clone())), &SignInRecord::default())), AfterRejection::Adopt);
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        assert_eq!(store.refresh_token().as_deref(), Some("r2"));
        // Unreadable: left as it is.
        let store = FakeStore::reading(Err("bad json".into()));
        assert!(matches!(
            futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(refused.clone())), &SignInRecord::default())),
            AfterRejection::Unreadable(_)
        ));
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn an_ending_whose_record_was_not_written_is_not_announced_again() {
        // The entry went; the standing check showed the ending (toast and
        // all) but couldn't write the record, which still says signed in
        // with no ending.
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        let disk = read_record(&path);
        let (first, write) = standing(&disk, &Keychain::Missing, NOW);
        let Standing::Gone { toast: true, .. } = first else { panic!("{first:?}") };
        let written = write.expect("a write was due, and failed");
        let unwritten = Unwritten { ended: written.ended.clone().unwrap(), stamp: record_stamp(&path).unwrap() };
        // The next check keeps that ending: no toast, the same time, and the
        // record to write again.
        let kept = with_unwritten(&disk, Some(&unwritten), record_stamp(&path), &Keychain::Missing);
        let (again, _) = standing(&kept, &Keychain::Missing, "later");
        assert_eq!(again, Standing::Gone { ended: unwritten.ended.clone(), toast: false });
        assert_eq!(kept, written, "still to be written");
        // A check that can't read the Keychain in between keeps it, so the
        // entry missing again is still that loss: no toast, the same time.
        let (between, _) = standing(&disk, &Keychain::Unreadable("locked".into()), "later");
        let carried = keep_unwritten(Some(unwritten.clone()), &between, None);
        assert_eq!(carried.as_ref(), Some(&unwritten));
        let kept = with_unwritten(&disk, carried.as_ref(), record_stamp(&path), &Keychain::Missing);
        assert_eq!(standing(&kept, &Keychain::Missing, "latest").0, again);
        // Found signed in (or out), or its ending written: dropped.
        assert_eq!(keep_unwritten(Some(unwritten.clone()), &Standing::SignedIn, None), None);
        assert_eq!(keep_unwritten(Some(unwritten.clone()), &Standing::SignedOut, None), None);
        assert_eq!(keep_unwritten(Some(unwritten.clone()), &again, None), None);
        // Another sign-in since rewrote the record (same content, another
        // file), then its entry went too: its own loss, announced and dated
        // anew.
        std::thread::sleep(Duration::from_millis(20));
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        let fresh = with_unwritten(&read_record(&path), Some(&unwritten), record_stamp(&path), &Keychain::Missing);
        assert_eq!(fresh, SignInRecord::signed_in());
        let (new_loss, _) = standing(&fresh, &Keychain::Missing, "later");
        assert!(matches!(new_loss, Standing::Gone { ended: Ended { ref at, .. }, toast: true } if at == "later"));
        // A record that says signed out, or an entry that is there: as it is.
        let stamp = record_stamp(&path);
        let unwritten = Unwritten { stamp: stamp.unwrap(), ..unwritten };
        let out = SignInRecord::signed_out();
        assert_eq!(with_unwritten(&out, Some(&unwritten), stamp, &Keychain::Missing), out);
        assert_eq!(with_unwritten(&disk, Some(&unwritten), stamp, &present()), disk);
        assert_eq!(with_unwritten(&disk, None, stamp, &Keychain::Missing), disk);
        // A stamp that can't be read now (the file gone, or unreadable) is
        // never the same file: announced anew.
        assert_eq!(with_unwritten(&disk, Some(&unwritten), None, &Keychain::Missing), disk);
    }

    #[cfg(not(unix))]
    #[test]
    fn off_unix_an_unwritten_ending_is_never_reused() {
        // No stamp off Unix, so a kept ending is never reused, even for a
        // record rewritten with the very time the old one had: a loss whose
        // record couldn't be written may be announced again, but another
        // sign-in's loss is never hidden.
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        assert_eq!(record_stamp(&path), None);
        let record = SignInRecord::signed_in();
        let (shown, _) = standing(&record, &Keychain::Missing, NOW);
        let Standing::Gone { ended, toast: true } = shown else { panic!("{shown:?}") };
        // An ending kept by a check that did have a stamp (none can, here):
        // still not reused once the stamp can't be had.
        let unwritten = Unwritten { ended: ended.clone(), stamp: RecordStamp { modified, file: (0, 0) } };
        let kept = with_unwritten(&record, Some(&unwritten), record_stamp(&path), &Keychain::Missing);
        assert_eq!(kept, record);
        let (again, _) = standing(&kept, &Keychain::Missing, "later");
        assert!(matches!(again, Standing::Gone { toast: true, ended: Ended { ref at, .. } } if at == "later"));
        assert_eq!(ended.at, NOW);
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_rewritten_at_the_same_time_is_another_record_file() {
        // A sign-in elsewhere rewrote the record with the very time the old
        // file had (a coarse clock, or one set back): still another file.
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        let before = record_stamp(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
        let after = record_stamp(&path).unwrap();
        assert_ne!(after, before);
        let ended = Ended { reason: REMOVED_ELSEWHERE.into(), at: NOW.into(), announced: true, refused: None };
        let unwritten = Unwritten { ended, stamp: before };
        let record = SignInRecord::signed_in();
        assert_eq!(with_unwritten(&record, Some(&unwritten), Some(after), &Keychain::Missing), record);
        // The same file, unchanged: still that loss.
        assert!(with_unwritten(&record, Some(&unwritten), Some(before), &Keychain::Missing).ended.is_some());
    }

    #[test]
    fn sign_out_never_deletes_an_entry_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        let store = FakeStore::reading(Err("it doesn't read as a sign-in".into()));
        let refused = futures::executor::block_on(sign_out(&*store, &path));
        assert!(refused.is_err_and(|e| e.contains("left as it is")));
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        assert_eq!(read_record(&path), SignInRecord::signed_in(), "the record is left as it is too");
        // A readable one is deleted, and the record says so; none is signed
        // out already.
        let store = FakeStore::holding(Some(session(Some("r1"), "a1")));
        assert_eq!(futures::executor::block_on(sign_out(&*store, &path)), Ok(()));
        assert_eq!(store.removes.load(Ordering::SeqCst), 1);
        assert_eq!(read_record(&path), SignInRecord::signed_out());
        assert_eq!(futures::executor::block_on(sign_out(&*store, &path)), Ok(()));
        assert_eq!(store.removes.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_out_whose_record_cannot_be_written_removes_nothing() {
        use std::os::unix::fs::PermissionsExt as _;
        // The record says signed in, and its folder is read-only, so saving
        // that the user signed out fails (not as root, which writes anyway).
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let store = FakeStore::holding(Some(session(Some("r1"), "a1")));
        let failed = futures::executor::block_on(sign_out(&*store, &path));
        // The entry stays, so the next check finds a sign-in, never one lost
        // without a word.
        assert!(failed.is_err_and(|e| e.contains("couldn't save that you signed out")));
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        assert!(matches!(store.read_now(), Ok(Some(_))));
        // No entry (signed out elsewhere, or lost): not said to be signed
        // out while the record still says signed in, so the warning stays.
        let store = FakeStore::holding(None);
        assert!(futures::executor::block_on(sign_out(&*store, &path)).is_err());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(read_record(&path), SignInRecord::signed_in());
    }

    #[test]
    fn a_sign_out_whose_removal_fails_puts_the_record_back() {
        // A refused session the Keychain kept: its ending stays recorded, so
        // it never reads as signed in again after a failed sign-out.
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        let kept = session(Some("r1"), "a1");
        let ended = Ended {
            reason: "Linear ended the sign-in (invalid_grant)".into(),
            at: NOW.into(),
            announced: true,
            refused: Some(SessionKey::of(&kept).digest().to_string()),
        };
        let before = SignInRecord { signed_in: true, ended: Some(ended) };
        write_record(&path, &before).unwrap();
        let store = FakeStore::holding(Some(kept.clone()));
        store.refuse_removes.store(true, Ordering::SeqCst);
        let failed = futures::executor::block_on(sign_out(&*store, &path));
        assert!(failed.is_err_and(|e| e.contains("removal refused")));
        assert_eq!(read_record(&path), before);
        assert!(still_refused(&read_record(&path), &SessionKey::of(&kept)));
    }

    #[test]
    fn nothing_is_sent_while_the_saved_sign_in_cannot_be_read() {
        // Another instance signed out (or in as someone else), and this
        // instance's read of the Keychain fails: a queued request sends
        // nothing with the old bearer, and the call it carries stays unsent.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear(renewed);
        let t = tokens(&store, &http, s);
        let deliveries = Arc::new(Deliveries::default());
        let watched = Watched::new(http.clone(), t.clone(), deliveries.clone());
        let params = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "MIN-5"}});
        let request = |bearer: &str| tool_call(1, &params, bearer);
        store.set(Err("locked".into()));
        let watch = deliveries.watch(params.clone());
        let sent = futures::executor::block_on(watched.send(request("a1")));
        assert!(sent.is_err_and(|e| e.to_string().contains("nothing was sent")));
        assert_eq!(http.calls.load(Ordering::SeqCst), 0, "no request left");
        assert_eq!(deliveries.finish(watch), Delivery::Unsent);
        assert!(!t.retired(), "the sign-in is kept");
        // Readable again, with another instance's sign-in saved meanwhile:
        // that one is sent, never the old bearer.
        store.set(Ok(Some(session(Some("r7"), "a7"))));
        let sent = futures::executor::block_on(watched.send(request("a1"))).unwrap();
        assert_eq!(sent.status().as_u16(), 200);
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.access_token().as_deref(), Some("a7"));
    }

    #[test]
    fn a_failed_read_while_saving_a_stuck_renewal_sends_nothing() {
        // A renewal (r2) couldn't be saved. The next check reads r1 (the one
        // it came from), but the compare-and-save's own read fails: the
        // saved session isn't verified, so nothing is sent, and the renewal
        // stays for a later check to save.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        store.refuse_writes.store(true, Ordering::SeqCst);
        let http = linear(renewed);
        let t = tokens(&store, &http, s);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        store.refuse_writes.store(false, Ordering::SeqCst);
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        *store.on_read.lock().unwrap() = Some(Box::new(move |saved| {
            if counted.fetch_add(1, Ordering::SeqCst) == 1 {
                *saved = Err("locked".into());
            }
        }));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Unverified("locked".into()));
        assert_eq!(t.access_token().as_deref(), Some("a2"), "kept in memory");
        // Readable again: saved now.
        *store.on_read.lock().unwrap() = None;
        store.set(Ok(Some(session(Some("r1"), "a1"))));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Same);
        assert_eq!(store.refresh_token().as_deref(), Some("r2"));
    }

    #[test]
    fn a_refused_fresh_bearer_ends_the_sign_in_even_when_the_retry_cannot_renew() {
        // Expired: renewed before the call (a2), Linear refuses a2 with a
        // 401, and the retry's renewal can't reach Linear (503). Linear
        // refused a bearer it issued during this call: signed out.
        let mine = expired_session("r1", "a1");
        let store = FakeStore::holding(Some(mine.clone()));
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let http = linear_mcp(
            move |refresh| if counted.fetch_add(1, Ordering::SeqCst) == 0 { renewed(refresh) } else { Ok((503, "busy".into())) },
            |_| 401,
        );
        let t = tokens(&store, &http, mine);
        let refused = SessionKey::of(&session(Some("r2"), "a2"));
        assert_eq!(
            call(&t, &http),
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(Refused::of(refused)) })
        );
        assert_eq!(http.requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_bearer_renewed_in_an_earlier_call_refused_with_a_transient_renewal_keeps_the_sign_in() {
        // a2 was issued by a renewal before this call. Linear answers it
        // 401 now and the renewal can't reach Linear: a network blip, not
        // an ending, so the sign-in is kept.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let http = linear_mcp(
            move |refresh| if counted.fetch_add(1, Ordering::SeqCst) == 0 { renewed(refresh) } else { Ok((503, "busy".into())) },
            |_| 401,
        );
        let t = tokens(&store, &http, s);
        assert!(futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.access_token().as_deref(), Some("a2"));
        assert!(matches!(call(&t, &http), Some(Failure::Call(why)) if why.contains("503")));
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn only_a_fresh_refusal_outlasts_a_transient_renewal() {
        let c = Some(challenge());
        let transient = Refresh::Transient("Linear answered 503".into());
        let fresh = Refusal { issued: Some(key("new")), fresh: true };
        assert_eq!(
            classify(c.as_ref(), Some(&transient), Some(&fresh)),
            Some(Failure::SignedOut { reason: "Linear refused the renewed sign-in".into(), rejected: Some(Refused::of(key("new"))) })
        );
        assert!(matches!(classify(c.as_ref(), Some(&transient), Some(&issued("new"))), Some(Failure::Call(_))));
        let bare = Refusal { issued: None, fresh: true };
        assert!(matches!(classify(c.as_ref(), Some(&transient), Some(&bare)), Some(Failure::Call(_))));
    }

    // ---- Endings no call waits for, and requests after the sign-in ended

    /// Runs each renewal on a thread of its own, as the app's executor does.
    fn on_a_thread() -> Spawn {
        Arc::new(|renewal| {
            std::thread::spawn(move || futures::executor::block_on(renewal));
        })
    }

    /// The next ending said to `found`: `None` once every sender is gone
    /// (or none comes within five seconds).
    fn next_ending(found: &mut futures::channel::mpsc::UnboundedReceiver<Ending>) -> Option<Ending> {
        use futures::StreamExt as _;
        for _ in 0..500 {
            if let Some(next) = found.next().now_or_never() {
                return next;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn a_rejection_is_said_after_the_call_that_asked_gave_up() {
        use futures::StreamExt as _;
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        // Linear rotated r1 away already: refused, once the gate opens.
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let used = Mutex::new(vec!["r1".to_string()]);
        let http = Arc::new(RotatingLinear { used, gate: Mutex::new(Some(gate)) });
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s.clone(), http.clone(), store.clone(), 4, never()).reporting_to(endings));
        // The transport asks for a renewal; the call times out (or its
        // connection is dropped) before Linear answers: the ask is dropped.
        let provider = Detached::new(t.clone(), on_a_thread());
        let mut asked = provider.try_refresh();
        assert!(asked.as_mut().now_or_never().is_none(), "the token request waits on Linear");
        drop(asked);
        open_gate.send(()).unwrap();
        // The renewal ran to its end all the same, and said the ending.
        let ending = next_ending(&mut found).expect("the ending is said");
        assert_eq!(
            ending,
            Ending { reason: "Linear ended the sign-in (invalid_grant)".into(), rejected: Some(Refused::of(SessionKey::of(&s))), epoch: 4 }
        );
        assert_eq!(t.generation(), 1);
        // Said once to the app: the warning is recorded and the toast raised
        // once, however many say it (the call too, had it waited).
        let (write, ended, toast) =
            record_ending(&SignInRecord::signed_in(), &ending.reason, NOW, ending.rejected.as_ref().map(|r| &r.key));
        assert!(toast && ended.is_some());
        let (_, _, again) = record_ending(&write.unwrap(), &ending.reason, "later", ending.rejected.as_ref().map(|r| &r.key));
        assert!(!again);
        // Without its own task, dropping the ask stopped the renewal
        // halfway: nothing was said (what the app did before).
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let used = Mutex::new(vec!["r1".to_string()]);
        let http = Arc::new(RotatingLinear { used, gate: Mutex::new(Some(gate)) });
        let (endings, mut unsaid) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s, http, store, 4, never()).reporting_to(endings));
        let mut asked = t.try_refresh();
        assert!(asked.as_mut().now_or_never().is_none());
        drop(asked);
        open_gate.send(()).ok();
        drop(t);
        assert_eq!(futures::executor::block_on(unsaid.next()), None, "stopped, never said");
    }

    /// Zed's transport as far as the sign-in goes ([`zed_send`]): gives up
    /// with the challenge on a final 401.
    struct ZedTransport {
        tokens: Arc<LinearTokens>,
        http: Arc<dyn HttpClient>,
        challenge: Mutex<Option<WwwAuthenticate>>,
    }

    #[async_trait::async_trait]
    impl Transport for ZedTransport {
        async fn send(&self, _: String) -> anyhow::Result<()> {
            *self.challenge.lock().unwrap() = None;
            if zed_send(&self.tokens, &self.http).await? {
                *self.challenge.lock().unwrap() = Some(challenge());
                anyhow::bail!("auth required");
            }
            Ok(())
        }
        fn receive(&self) -> std::pin::Pin<Box<dyn futures::Stream<Item = String> + Send>> {
            Box::pin(futures::stream::empty())
        }
        fn receive_err(&self) -> std::pin::Pin<Box<dyn futures::Stream<Item = String> + Send>> {
            Box::pin(futures::stream::empty())
        }
        fn auth_challenge(&self) -> Option<WwwAuthenticate> {
            self.challenge.lock().unwrap().clone()
        }
    }

    #[test]
    fn a_connection_that_gives_up_on_a_renewed_token_says_so_with_no_call_waiting() {
        // Expired: renewed before the send and again on its 401; Linear
        // refuses the token it just issued. No renewal was refused, so only
        // the transport giving up knows.
        let mine = expired_session("r1", "a1");
        let store = FakeStore::holding(Some(mine.clone()));
        let http = linear_mcp(renewed, |_| 401);
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(mine, http.clone(), store, 5, never()).reporting_to(endings));
        let inner = Arc::new(ZedTransport { tokens: t.clone(), http, challenge: Mutex::new(None) });
        let transport = Reporting::new(inner, t, on_a_thread());
        assert!(futures::executor::block_on(transport.send("{}".into())).is_err());
        let ending = next_ending(&mut found).expect("said by the transport");
        assert_eq!(ending.reason, "Linear refused the renewed sign-in");
        assert_eq!(ending.rejected, Some(Refused::of(SessionKey::of(&session(Some("r3"), "a3")))));
        // A send that went through says nothing.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear_mcp(renewed, |_| 200);
        let (endings, mut quiet) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s, http.clone(), store, 5, never()).reporting_to(endings));
        let transport = Reporting::new(Arc::new(ZedTransport { tokens: t.clone(), http, challenge: Mutex::new(None) }), t, on_a_thread());
        assert!(futures::executor::block_on(transport.send("{}".into())).is_ok());
        drop(transport);
        assert_eq!(next_ending(&mut quiet), None);
    }

    /// Linear's MCP endpoint: 401 to every request, the second (the retry
    /// after a renewal) answered only once `gate` opens.
    struct HeldRetry {
        sent: AtomicUsize,
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl HttpClient for HeldRetry {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, _: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let gate = (self.sent.fetch_add(1, Ordering::SeqCst) == 1).then(|| self.gate.lock().unwrap().take()).flatten();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                Ok(Response::builder().status(401).body(AsyncBody::from("{}".to_string()))?)
            }
            .boxed()
        }
    }

    /// Waits (up to five seconds) until `done` holds.
    fn wait_until(done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never happened");
    }

    #[test]
    fn a_retry_refused_after_the_call_gave_up_still_says_the_ending_once() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let mcp = Arc::new(HeldRetry { sent: AtomicUsize::new(0), gate: Mutex::new(Some(gate)) });
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s, linear(renewed), store, 5, never()).reporting_to(endings));
        let inner = Arc::new(ZedTransport { tokens: t.clone(), http: mcp.clone(), challenge: Mutex::new(None) });
        let transport = Reporting::new(inner, t.clone(), on_a_thread());
        // A 401, a renewal, and the retry with the renewed token is out.
        let mut sending = transport.send("{}".into());
        assert!(sending.as_mut().now_or_never().is_none());
        wait_until(|| mcp.sent.load(Ordering::SeqCst) == 2);
        assert_eq!(t.generation(), 1, "renewed");
        // The RPC times out first: Zed drops the call and the connection.
        drop(sending);
        drop(transport);
        // Linear refuses the token it just issued: said all the same.
        open_gate.send(()).unwrap();
        let ending = next_ending(&mut found).expect("said after the call gave up");
        assert_eq!(ending.reason, "Linear refused the renewed sign-in");
        assert_eq!(ending.rejected, Some(Refused::of(SessionKey::of(&session(Some("r2"), "a2")))));
        assert_eq!(ending.epoch, 5);
        // Recorded and announced once, and said only once.
        let refused = ending.rejected.as_ref().map(|r| &r.key);
        let (write, ended, toast) = record_ending(&SignInRecord::signed_in(), &ending.reason, NOW, refused);
        assert!(toast && ended.is_some());
        let (_, _, again) = record_ending(&write.unwrap(), &ending.reason, "later", refused);
        assert!(!again);
        drop(t);
        assert_eq!(next_ending(&mut found), None);
    }

    #[test]
    fn a_send_followed_after_the_sign_in_ended_sends_and_says_nothing_more() {
        // The renewal after the first 401 waits on Linear; the call gives up
        // meanwhile, and then the app signs out.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let tokens_http = Arc::new(RotatingLinear { used: Mutex::new(Vec::new()), gate: Mutex::new(Some(gate)) });
        let mcp = linear_mcp(renewed, |_| 401);
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive = live.clone();
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(
            LinearTokens::new(s, tokens_http, store, 6, never())
                .with_live(Arc::new(move || alive.load(Ordering::SeqCst)))
                .reporting_to(endings),
        );
        let inner = Arc::new(ZedTransport { tokens: t.clone(), http: mcp.clone(), challenge: Mutex::new(None) });
        let transport = Reporting::new(inner, t.clone(), on_a_thread());
        let mut sending = transport.send("{}".into());
        assert!(sending.as_mut().now_or_never().is_none());
        wait_until(|| mcp.calls.load(Ordering::SeqCst) == 1);
        drop(sending);
        drop(transport);
        live.store(false, Ordering::SeqCst);
        open_gate.send(()).unwrap();
        wait_until(|| t.generation() == 1);
        drop(t);
        // No retry left the app, and nothing was said.
        assert_eq!(next_ending(&mut found), None);
        assert_eq!(mcp.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_ending_the_app_brought_about_is_not_said() {
        // Signed out here: the provider's renewal finds the entry gone, but
        // the app ended that sign-in itself.
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let store = FakeStore::holding(None);
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let alive = live.clone();
        let t = LinearTokens::new(session(Some("r1"), "a1"), linear(renewed), store.clone(), 6, never())
            .with_live(Arc::new(move || alive.load(Ordering::SeqCst)))
            .reporting_to(endings);
        live.store(false, Ordering::SeqCst);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        drop(t);
        assert_eq!(next_ending(&mut found), None);
        // Gone while still the app's sign-in (removed outside it): said.
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = LinearTokens::new(session(Some("r1"), "a1"), linear(renewed), store, 6, never()).reporting_to(endings);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(next_ending(&mut found).map(|e| e.reason), Some(REMOVED_ELSEWHERE.to_string()));
    }

    /// Linear's MCP endpoint, holding its first answer until `gate` opens,
    /// counting every request.
    struct HeldLinear {
        sent: AtomicUsize,
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl HttpClient for HeldLinear {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, _: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate.lock().unwrap().take();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                Ok(Response::builder().status(200).body(AsyncBody::from("{}".to_string()))?)
            }
            .boxed()
        }
    }

    #[test]
    fn a_comment_queued_before_sign_out_is_never_sent() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let http = Arc::new(HeldLinear { sent: AtomicUsize::new(0), gate: Mutex::new(Some(gate)) });
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive = live.clone();
        let t = Arc::new(
            LinearTokens::new(s, linear(renewed), store, 8, never()).with_live(Arc::new(move || alive.load(Ordering::SeqCst))),
        );
        let deliveries = Arc::new(Deliveries::default());
        let watched = Watched::new(http.clone(), t.clone(), deliveries.clone());
        let search = serde_json::json!({"name": "list_issues", "arguments": {"query": "x"}});
        let comment = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started."}});
        // The search is out, its answer held; the comment waits its turn
        // (Zed's transport sends one message at a time).
        let searching = deliveries.watch(search.clone());
        let mut first = watched.send(tool_call(1, &search, "a1"));
        assert!(first.as_mut().now_or_never().is_none());
        let queued = deliveries.watch(comment.clone());
        // Sign out, here: the sign-in this connection used ends.
        live.store(false, Ordering::SeqCst);
        // The comment's turn: nothing goes out, with a bearer or without.
        assert_eq!(t.access_token(), None);
        assert!(futures::executor::block_on(watched.send(tool_call(2, &comment, "a1"))).is_err());
        let bare = Request::builder().method("POST").uri("https://mcp.linear.app/mcp").body(AsyncBody::empty()).unwrap();
        assert!(futures::executor::block_on(watched.send(bare)).is_err());
        assert_eq!(http.sent.load(Ordering::SeqCst), 1, "only the search went out");
        assert_eq!(deliveries.finish(queued), Delivery::Unsent);
        // Nor is it renewed.
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.last_refresh().1, Some(Refresh::Gone));
        open_gate.send(()).unwrap();
        assert!(futures::executor::block_on(first).is_ok());
        deliveries.finish(searching);
    }

    /// The Keychain as the app's store reads it ([`usable`] over the record).
    struct RecordedStore {
        inner: Arc<FakeStore>,
        record: SignInRecord,
    }

    impl SessionStore for RecordedStore {
        fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
            self.inner.renewing()
        }
        fn load(&self) -> BoxFuture<'static, SavedRead> {
            let saved = usable(self.inner.read_now(), &self.record);
            async move { saved }.boxed()
        }
        fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved> {
            self.inner.save_if(expected, session)
        }
    }

    #[test]
    fn a_refused_session_the_keychain_kept_is_never_sent_or_renewed() {
        let refused = session(Some("r1"), "a1");
        let key = SessionKey::of(&refused);
        let store = FakeStore::holding(Some(refused.clone()));
        store.refuse_removes.store(true, Ordering::SeqCst);
        // Linear refused it, and the Keychain didn't let it go.
        let (record, _, _) = record_ending(&SignInRecord::signed_in(), "Linear ended the sign-in (invalid_grant)", NOW, Some(&key));
        let record = record.unwrap();
        assert!(matches!(usable(Ok(Some(refused.clone())), &record), Ok(None)));
        // Another session, or none, is read as it is.
        let other = session(Some("r9"), "a9");
        assert!(matches!(usable(Ok(Some(other)), &record), Ok(Some(_))));
        assert!(matches!(usable(Err("locked".into()), &record), Err(e) if e == "locked"));
        // A provider (a cached one, or the factory's next connect) checks
        // before each call: none to use, nothing sent or renewed.
        let http = linear(renewed);
        let recorded = Arc::new(RecordedStore { inner: store.clone(), record: record.clone() });
        let t = Arc::new(LinearTokens::new(refused, http.clone(), recorded, 9, never()));
        assert_eq!(futures::executor::block_on(t.check_saved()), SavedCheck::Gone);
        assert_eq!(t.access_token(), None);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        let watched = Watched::new(http.clone(), t, Arc::new(Deliveries::default()));
        let comment = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started."}});
        assert!(futures::executor::block_on(watched.send(tool_call(1, &comment, "a1"))).is_err());
        assert_eq!(http.requests.load(Ordering::SeqCst) + http.calls.load(Ordering::SeqCst), 0, "Linear never asked");
        // The cleanup of that "gone" tries the removal again (never takes
        // the refused session for another instance's), and the ending keeps
        // its reason.
        let then = futures::executor::block_on(delete_if_refused(&*store, None, &record));
        assert_eq!(then, AfterRejection::NotRemoved("removal refused".into(), key.clone()));
        let (write, ended, toast) = record_ending(&record, REMOVED_ELSEWHERE, "later", None);
        assert_eq!((write, toast), (None, false));
        assert!(ended.is_some_and(|e| e.reason.contains("invalid_grant")));
        // Once it can go, it goes.
        store.refuse_removes.store(false, Ordering::SeqCst);
        assert_eq!(futures::executor::block_on(delete_if_refused(&*store, None, &record)), AfterRejection::Delete);
        assert_eq!(store.removes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_ending_not_recorded_yet_keeps_its_session_refused() {
        let refused = session(Some("r1"), "a1");
        let key = SessionKey::of(&refused);
        let reason = "Linear ended the sign-in (invalid_grant)";
        // The cleanup gave up on the lock: the toast was raised, but the
        // record still says signed in with no ending.
        let pending = vec![Unrecorded {
            refused: Refused::of(key.clone()),
            ended: Ended { reason: reason.into(), at: NOW.into(), announced: true, refused: None },
        }];
        let record = SignInRecord::signed_in();
        // Before, reopening New Task found the refused session and said
        // signed in.
        assert_eq!(standing(&record, &Keychain::Present(key.clone()), NOW).0, Standing::SignedIn);
        // Now it stays ended, said once already, and never used.
        let saved = Ok(Some(refused.clone()));
        let merged = with_unrecorded(&record, &pending, &saved);
        assert!(still_refused(&merged, &key));
        let (now, _) = standing(&merged, &Keychain::Present(key.clone()), "later");
        assert!(matches!(now, Standing::Gone { ref ended, toast: false } if ended.reason == reason), "{now:?}");
        assert!(matches!(usable(saved.clone(), &merged), Ok(None)));
        // The cleanup that records it later says it no more.
        let (_, ended, toast) = record_ending(&merged, reason, "later", Some(&key));
        assert!(!toast && ended.is_some_and(|e| e.at == NOW));
        // A refused renewal never saved: the saved session it came from.
        let renewed = Unrecorded {
            refused: Refused { key: SessionKey::of(&session(Some("r2"), "a2")), renewed_from: Some(key.clone()) },
            ..pending[0].clone()
        };
        assert!(still_refused(&with_unrecorded(&record, &[renewed], &saved), &key));
        // Another session, none, or an unreadable entry: as it was.
        assert_eq!(with_unrecorded(&record, &pending, &Ok(Some(session(Some("r9"), "a9")))), record);
        assert_eq!(with_unrecorded(&record, &pending, &Ok(None)), record);
        assert_eq!(with_unrecorded(&record, &pending, &Err("locked".into())), record);
        assert_eq!(with_unrecorded(&record, &[], &saved), record);
    }

    #[test]
    fn an_expired_token_is_not_offered() {
        let s = expired_session("r1", "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let t = tokens(&store, &linear(renewed), s);
        assert_eq!(t.access_token(), None);
        assert_eq!(t.epoch(), 7);
    }

    // ---- Round 5: every request checked where it leaves the app

    /// Linear's MCP endpoint, holding its first answer until `gate` opens,
    /// keeping the bearer each request carried.
    struct BearerLinear {
        bearers: Mutex<Vec<Option<String>>>,
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl HttpClient for BearerLinear {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, req: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            let bearer = req
                .headers()
                .get("Authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::to_string);
            self.bearers.lock().unwrap().push(bearer);
            let gate = self.gate.lock().unwrap().take();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                Ok(Response::builder().status(200).body(AsyncBody::from("{}".to_string()))?)
            }
            .boxed()
        }
    }

    #[test]
    fn a_comment_queued_behind_a_request_is_not_sent_once_signed_out_elsewhere() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let http = Arc::new(BearerLinear { bearers: Mutex::new(Vec::new()), gate: Mutex::new(Some(gate)) });
        let t = tokens(&store, &linear(renewed), s);
        let deliveries = Arc::new(Deliveries::default());
        let watched = Watched::new(http.clone(), t.clone(), deliveries.clone());
        let search = serde_json::json!({"name": "list_issues", "arguments": {"query": "x"}});
        let comment = serde_json::json!({"name": "save_comment", "arguments": {"issueId": "u1", "body": "Run started."}});
        // Both passed the check before the call; the search is out, held,
        // and the comment waits its turn behind it.
        let searching = deliveries.watch(search.clone());
        let mut first = watched.send(tool_call(1, &search, "a1"));
        assert!(first.as_mut().now_or_never().is_none());
        let queued = deliveries.watch(comment.clone());
        // The other instance signs out meanwhile (its local epoch here is
        // unchanged, and the token is still good).
        store.set(Ok(None));
        // The comment's turn: it never leaves the app, and stays unsent.
        assert!(futures::executor::block_on(watched.send(tool_call(2, &comment, "a1"))).is_err());
        assert_eq!(http.bearers.lock().unwrap().len(), 1, "only the search went out");
        assert_eq!(deliveries.finish(queued), Delivery::Unsent);
        open_gate.send(()).unwrap();
        assert!(futures::executor::block_on(first).is_ok());
        deliveries.finish(searching);
        // Another instance's newer sign-in instead: sent with its bearer,
        // never the one the request was built with.
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let http = Arc::new(BearerLinear { bearers: Mutex::new(Vec::new()), gate: Mutex::new(None) });
        let t = tokens(&store, &linear(renewed), s);
        let watched = Watched::new(http.clone(), t, Arc::new(Deliveries::default()));
        store.set(Ok(Some(session(Some("r7"), "a7"))));
        assert!(futures::executor::block_on(watched.send(tool_call(3, &comment, "a1"))).is_ok());
        assert_eq!(*http.bearers.lock().unwrap(), [Some("a7".to_string())]);
    }

    #[test]
    fn a_renewal_sends_no_token_request_once_its_sign_in_ended_during_the_read() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        // Sign out begins while the saved sign-in is being read; the read
        // still returns the old session.
        let ending = live.clone();
        *store.on_read.lock().unwrap() = Some(Box::new(move |_| ending.store(false, Ordering::SeqCst)));
        let http = linear(renewed);
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let alive = live.clone();
        let t = LinearTokens::new(s, http.clone(), store.clone(), 6, never())
            .with_live(Arc::new(move || alive.load(Ordering::SeqCst)))
            .reporting_to(endings);
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(http.requests.load(Ordering::SeqCst), 0, "Linear never got the refresh token");
        assert_eq!(t.last_refresh().1, Some(Refresh::Gone));
        assert_eq!(store.saves.load(Ordering::SeqCst), 0);
        drop(t);
        assert_eq!(next_ending(&mut found), None, "the app ended it: nothing said");
    }

    /// Linear unreachable: every request fails before an answer.
    struct Offline;

    impl HttpClient for Offline {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }
        fn proxy(&self) -> Option<&http_client::Url> {
            None
        }
        fn send(&self, _: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            async { Err(anyhow::anyhow!("offline")) }.boxed()
        }
    }

    #[test]
    fn a_session_with_no_refresh_token_ends_only_when_linear_refuses_its_token() {
        // Within Zed's 30 s margin, and offline: the token is still offered,
        // nothing is said, and the entry stays.
        let mut s = session(None, "a1");
        s.tokens.expires_at = Some(SystemTime::now() + Duration::from_secs(10));
        let store = FakeStore::holding(Some(s.clone()));
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s.clone(), linear(renewed), store.clone(), 5, never()).reporting_to(endings));
        assert_eq!(t.access_token().as_deref(), Some("a1"), "offered until Linear refuses it");
        let offline: Arc<dyn HttpClient> = Arc::new(Offline);
        assert!(futures::executor::block_on(zed_send(&t, &offline)).is_err());
        // Even a renewal asked for anyway (nothing to renew with) says nothing.
        assert!(!futures::executor::block_on(t.try_refresh()).unwrap());
        assert_eq!(t.last_refresh().1, Some(Refresh::NoRefreshToken(SessionKey::of(&s))));
        drop(t);
        assert_eq!(next_ending(&mut found), None);
        // Past its expiry, still offered: only Linear refusing it ends it.
        let mut s = session(None, "a1");
        s.tokens.expires_at = Some(SystemTime::now() - Duration::from_secs(60));
        let store = FakeStore::holding(Some(s.clone()));
        let http = linear_mcp(renewed, |bearer| if bearer == Some("a1") { 401 } else { 200 });
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s.clone(), http.clone(), store, 5, never()).reporting_to(endings));
        let inner = Arc::new(ZedTransport { tokens: t.clone(), http: http.clone(), challenge: Mutex::new(None) });
        let transport = Reporting::new(inner, t, on_a_thread());
        assert!(futures::executor::block_on(transport.send("{}".into())).is_err());
        let ending = next_ending(&mut found).expect("Linear refused the token");
        assert_eq!(ending.reason, "Linear refused the sign-in and it can't be renewed");
        assert_eq!(ending.rejected, Some(Refused::of(SessionKey::of(&s))));
        assert_eq!(http.calls.load(Ordering::SeqCst), 1, "its token went to Linear");
        assert_eq!(http.requests.load(Ordering::SeqCst), 0, "no token request");
        drop(transport);
        assert_eq!(next_ending(&mut found), None, "said once");
    }

    // ---- Round 6: a sign-in found gone as a request leaves is said

    /// [`FakeStore`] for a provider, its first load held until `gate` opens
    /// (the Keychain slow to answer, or the app's thread busy).
    struct GatedStore {
        inner: Arc<FakeStore>,
        gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    }

    impl SessionStore for GatedStore {
        fn renewing(&self) -> BoxFuture<'static, Result<RenewGuard, String>> {
            self.inner.renewing()
        }
        fn load(&self) -> BoxFuture<'static, SavedRead> {
            let gate = self.gate.lock().unwrap().take();
            let inner = self.inner.clone();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                inner.read_now()
            }
            .boxed()
        }
        fn save_if(&self, expected: SessionKey, session: OAuthSession) -> BoxFuture<'static, Saved> {
            self.inner.save_if(expected, session)
        }
    }

    #[test]
    fn a_sign_in_found_gone_as_a_request_leaves_is_said_after_the_call_gave_up() {
        let s = session(Some("r1"), "a1");
        let store = FakeStore::holding(Some(s.clone()));
        let (open_gate, gate) = futures::channel::oneshot::channel();
        let gated = Arc::new(GatedStore { inner: store.clone(), gate: Mutex::new(Some(gate)) });
        let http = linear(renewed);
        let (endings, mut found) = futures::channel::mpsc::unbounded();
        let t = Arc::new(LinearTokens::new(s, http.clone(), gated, 8, never()).reporting_to(endings));
        let inner = Arc::new(ZedTransport { tokens: t.clone(), http: http.clone(), challenge: Mutex::new(None) });
        let transport = Reporting::new(inner, t.clone(), on_a_thread());
        // The request waits for the saved-session check as it leaves.
        let mut sending = transport.send("{}".into());
        assert!(sending.as_mut().now_or_never().is_none());
        // Zed's RPC timer fires first: the call and its connection go.
        drop(sending);
        drop(transport);
        // The entry was removed outside the app meanwhile.
        store.set(Ok(None));
        open_gate.send(()).unwrap();
        let ending = next_ending(&mut found).expect("said with no call waiting");
        assert_eq!(ending, Ending { reason: REMOVED_ELSEWHERE.into(), rejected: None, epoch: 8 });
        assert_eq!(http.calls.load(Ordering::SeqCst), 0, "nothing sent");
        assert_eq!(t.access_token(), None, "retired");
        drop(t);
        assert_eq!(next_ending(&mut found), None, "said once");
    }

    // ---- Round 6: a refusal is kept until it is on disk or its session goes

    #[test]
    #[cfg(unix)]
    fn a_refusal_stays_in_memory_while_neither_its_removal_nor_its_record_is_saved() {
        let refused = session(Some("r1"), "a1");
        let key = SessionKey::of(&refused);
        let reason = "Linear ended the sign-in (invalid_grant)";
        let store = FakeStore::holding(Some(refused.clone()));
        store.refuse_removes.store(true, Ordering::SeqCst);
        // The record says signed in, and can be read but not written (its
        // folder is read-only).
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let stuck = dir.path().join("stuck");
        std::fs::create_dir(&stuck).unwrap();
        let path = record_path(&stuck);
        write_record(&path, &SignInRecord::signed_in()).unwrap();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(write_record(&path, &SignInRecord::signed_in()).is_err());
        // The cleanup: the Keychain keeps the refused entry, and its ending
        // can't be recorded. Said, but kept in memory.
        let then = futures::executor::block_on(delete_if_refused(&*store, Some(&Refused::of(key.clone())), &read_record(&path)));
        let AfterRejection::NotRemoved(_, still) = &then else { panic!("{then:?}") };
        let (ended, toast, recorded) = record_ended(&path, reason, NOW, Some(still));
        assert!(ended.is_some() && toast && !recorded, "said, not on disk");
        assert!(!then.settles(recorded), "kept in memory");
        assert_eq!(read_record(&path), SignInRecord::signed_in());
        // Written: settled.
        let good = record_path(dir.path());
        write_record(&good, &SignInRecord::signed_in()).unwrap();
        let (ended, toast, recorded) = record_ended(&good, reason, NOW, Some(still));
        assert!(ended.is_some() && toast && recorded);
        assert!(then.settles(recorded));
        // Signed out on purpose meanwhile: no ending, nothing keeps it.
        let out = record_path(&dir.path().join("out"));
        std::fs::create_dir(dir.path().join("out")).unwrap();
        write_record(&out, &SignInRecord::signed_out()).unwrap();
        assert_eq!(record_ended(&out, reason, NOW, Some(still)), (None, false, false));
        let pending = vec![Unrecorded {
            refused: Refused::of(key.clone()),
            ended: Ended { reason: reason.into(), at: NOW.into(), announced: true, refused: None },
        }];
        // A standing check: still neither removed nor recorded, so kept.
        let (saved, settled) = futures::executor::block_on(settle_pending(&*store, &path, &pending));
        assert!(!settled, "kept in memory");
        assert_eq!(store.removes.load(Ordering::SeqCst), 0);
        // It shows the ending (said already), and a new connection finds no
        // session to use.
        let record = with_unrecorded(&read_record(&path), &pending, &saved);
        let (now, _) = standing(&record, &Keychain::of(&saved), "later");
        assert!(matches!(now, Standing::Gone { ref ended, toast: false } if ended.reason == reason), "{now:?}");
        assert!(matches!(usable(saved.clone(), &record), Ok(None)));
        // Once the record can be written: on disk, so let go.
        let (_, settled) = futures::executor::block_on(settle_pending(&*store, &good, &pending));
        assert!(settled);
        assert!(still_refused(&read_record(&good), &key));
        // Once the removal works, with the record still failing: let go too.
        store.refuse_removes.store(false, Ordering::SeqCst);
        let (saved, settled) = futures::executor::block_on(settle_pending(&*store, &path, &pending));
        assert!(settled && matches!(saved, Ok(None)));
        // An entry that can't be read settles nothing.
        let unreadable = FakeStore::reading(Err("locked".into()));
        let (_, settled) = futures::executor::block_on(settle_pending(&*unreadable, &good, &pending));
        assert!(!settled);
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}
