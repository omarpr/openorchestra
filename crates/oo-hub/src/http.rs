//! Blocking localhost HTTP for the hub, modelled on `a2a-broker`'s server:
//! std `TcpListener` on `127.0.0.1`, one thread per connection (capped),
//! every read before the token check bounded.
//!
//! All API endpoints are `POST` with a JSON body and `Authorization: Bearer
//! <token>`: `/v1/agents`, `/v1/tasks`, `/v1/ask`, `/v1/reply`, `/v1/spawn`,
//! `/v1/wait`. `GET /v1/hello?c=<64 hex>` needs no token and returns
//! `{"hash": hex(sha256(nonce || c))}`, where `nonce` is the value in
//! `hub.json`: the CLI checks it reached the hub that wrote that file before
//! it sends a token, and the nonce itself is never sent. Errors are `{"error": <message>,
//! "code": <code>}` with the status of [`ApiError`](crate::ApiError).
//!
//! Requests carrying an `Origin` header, or a `Host` other than
//! `127.0.0.1:<port>` / `localhost:<port>`, are refused (403): browsers
//! always send one of those, so a web page can't drive the hub.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::{ApiError, Hub, SpawnArgs};

/// Longest request or header line accepted, in bytes.
const MAX_LINE: u64 = 8 * 1024;
/// Most header lines accepted on one request.
const MAX_HEADERS: usize = 64;
/// Largest request body accepted.
const MAX_BODY: usize = 256 * 1024;
/// Connections being turned away (503) at once; past it they are dropped.
const MAX_REJECTING: usize = 8;
/// Pause after a failed `accept` (e.g. out of file descriptors).
const ACCEPT_RETRY: Duration = Duration::from_millis(50);
/// How long a finished connection waits for the client to close after the
/// answer was sent, reading (and dropping) what it still sends.
const CLOSE_LINGER: Duration = Duration::from_millis(200);

/// What the accept loop does after `accept` fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptFlow {
    /// Transient (EMFILE, ECONNABORTED…): pause briefly and keep serving.
    RetrySoon,
    /// The hub is stopping.
    Stop,
}

/// An `accept` error never stops the hub unless it is shutting down: one
/// hub serves every task, so it must not die on a transient error.
pub fn on_accept_error(shutting_down: bool) -> AcceptFlow {
    if shutting_down {
        AcceptFlow::Stop
    } else {
        AcceptFlow::RetrySoon
    }
}

/// Gives a connection slot back when dropped, so a panicking handler (a
/// buggy host call) can't leak it.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Active {
    total: usize,
    by_tab: HashMap<String, usize>,
}

struct Authenticated<'a> {
    active: &'a Mutex<Active>,
    tab: String,
}

impl<'a> Authenticated<'a> {
    fn acquire(active: &'a Mutex<Active>, tab: &str, max: usize) -> Option<Self> {
        let mut counts = crate::lock(active);
        if counts.total >= max
            || counts.by_tab.get(tab).copied().unwrap_or(0) >= max.div_ceil(2).min(8)
        {
            return None;
        }
        counts.total += 1;
        *counts.by_tab.entry(tab.to_owned()).or_default() += 1;
        Some(Self {
            active,
            tab: tab.to_owned(),
        })
    }
}

impl Drop for Authenticated<'_> {
    fn drop(&mut self) {
        let mut counts = crate::lock(self.active);
        counts.total -= 1;
        if let Some(n) = counts.by_tab.get_mut(&self.tab) {
            *n -= 1;
            if *n == 0 {
                counts.by_tab.remove(&self.tab);
            }
        }
    }
}

/// Bind `127.0.0.1:0` and serve on a background thread.
pub(crate) fn serve(hub: Arc<Hub>) -> std::io::Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let addr = listener.local_addr()?;
    let join = thread::Builder::new()
        .name("oo-hub".into())
        .spawn(move || {
            let pre_auth = Arc::new(AtomicUsize::new(0));
            let active = Arc::new(Mutex::new(Active::default()));
            let rejecting = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                let stopping = hub.shutting_down.load(Ordering::SeqCst);
                if stopping {
                    break;
                }
                let stream = match stream {
                    Ok(s) => s,
                    Err(e) => match on_accept_error(stopping) {
                        AcceptFlow::Stop => break,
                        AcceptFlow::RetrySoon => {
                            eprintln!("[oo-hub] accept: {e}");
                            thread::sleep(ACCEPT_RETRY);
                            continue;
                        }
                    },
                };
                // First, before anything can spawn a child process that
                // would inherit it (see `no_inherit`).
                no_inherit(&stream);
                if pre_auth.load(Ordering::SeqCst) >= hub.config.max_connections.clamp(1, 8)
                    || crate::lock(&active).total >= hub.config.max_connections
                {
                    reject_busy(stream, &rejecting);
                    continue;
                }
                pre_auth.fetch_add(1, Ordering::SeqCst);
                let slot = Slot(Arc::clone(&pre_auth));
                let active = Arc::clone(&active);
                let hub = Arc::clone(&hub);
                // If the spawn fails the closure (and the slot) is dropped,
                // closing the connection unanswered: answering 503 would take
                // a clone of every stream and a thread we just failed to get.
                let spawned = thread::Builder::new()
                    .name("oo-hub-conn".into())
                    .spawn(move || {
                        if let Err(e) = handle_connection(stream, &hub, slot, &active) {
                            if e.kind() != ErrorKind::TimedOut && e.kind() != ErrorKind::WouldBlock
                            {
                                eprintln!("[oo-hub] conn: {e}");
                            }
                        }
                    });
                if let Err(e) = spawned {
                    eprintln!("[oo-hub] could not start a connection thread: {e}");
                }
            }
        })?;
    Ok((addr, join))
}

/// Answer 503 on a short-lived thread (never blocking the accept loop),
/// draining what the client sent so the close doesn't reset the answer away.
fn reject_busy(stream: TcpStream, rejecting: &Arc<AtomicUsize>) {
    if rejecting.load(Ordering::SeqCst) >= MAX_REJECTING {
        return;
    }
    rejecting.fetch_add(1, Ordering::SeqCst);
    let slot = Slot(Arc::clone(rejecting));
    let _ = thread::Builder::new()
        .name("oo-hub-busy".into())
        .spawn(move || {
            let _slot = slot;
            let mut stream = stream;
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
            let _ = write_error(
                &mut stream,
                &ApiError::new(503, "unavailable", "the hub is busy; try again"),
            );
            close_gracefully(&stream);
        });
}

/// Keep `stream` out of child processes. On Windows an accepted socket is
/// inheritable (std's `accept` doesn't clear the flag) and `Command` lets
/// children inherit handles, so an agent or tmux started while a request is
/// in flight holds a copy of the client's connection; when that child
/// exits, the client sees a reset. A no-op elsewhere (std accepts with
/// close-on-exec). A failure is logged and the connection still served.
#[cfg(windows)]
pub(crate) fn no_inherit(stream: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
    let handle = stream.as_raw_socket() as usize as HANDLE;
    // SAFETY: the socket is open for the duration of the call; this only
    // clears its inherit flag.
    if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
        eprintln!(
            "[oo-hub] could not keep a connection out of child processes: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(not(windows))]
pub(crate) fn no_inherit(_stream: &TcpStream) {}

/// End a connection after its answer was written: say we're done writing,
/// then read and drop what the client still sends until it closes, for at
/// most [`CLOSE_LINGER`] and [`MAX_BODY`] bytes. Closing a socket with
/// unread input makes the OS send a reset, which can destroy the answer
/// before the client reads it.
fn close_gracefully(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let deadline = Instant::now() + CLOSE_LINGER;
    let mut left = MAX_BODY;
    let mut buf = [0u8; 8 * 1024];
    while left > 0 {
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() || stream.set_read_timeout(Some(wait)).is_err() {
            return;
        }
        match (&*stream).read(&mut buf[..left.min(8 * 1024)]) {
            Ok(0) | Err(_) => return,
            Ok(n) => left -= n,
        }
    }
}

/// Reads from the socket, but never past one deadline for the whole
/// request: a client dripping a byte at a time can't hold a slot.
struct DeadlineReader {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(ErrorKind::TimedOut, "request too slow"));
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

fn read_line_capped<R: BufRead>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = reader
        .by_ref()
        .take(MAX_LINE + 1)
        .read_until(b'\n', &mut buf)?;
    if n as u64 > MAX_LINE {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

fn too_slow(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}

/// Serve one request, then close gracefully whatever happened (answers,
/// refusals, long-polls and the 408 alike).
fn handle_connection(
    mut stream: TcpStream,
    hub: &Hub,
    slot: Slot,
    active: &Mutex<Active>,
) -> std::io::Result<()> {
    let mut pre_auth = Some(slot);
    let mut authenticated = None;
    let result = serve_request(&mut stream, hub, &mut pre_auth, active, &mut authenticated);
    close_gracefully(&stream);
    result
}

fn serve_request<'a>(
    stream: &mut TcpStream,
    hub: &Hub,
    slot: &mut Option<Slot>,
    active: &'a Mutex<Active>,
    authenticated: &mut Option<Authenticated<'a>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(DeadlineReader {
        stream: stream.try_clone()?,
        deadline: Instant::now() + hub.config.request_deadline,
    });
    match read_request(&mut reader, stream, hub, slot, active, authenticated) {
        Err(e) if too_slow(&e) => {
            let _ = write_error(
                stream,
                &ApiError::new(408, "bad_request", "request too slow"),
            );
            Err(e)
        }
        other => other,
    }
}

fn read_request<'a>(
    reader: &mut BufReader<DeadlineReader>,
    stream: &mut TcpStream,
    hub: &Hub,
    slot: &mut Option<Slot>,
    active: &'a Mutex<Active>,
    authenticated: &mut Option<Authenticated<'a>>,
) -> std::io::Result<()> {
    let Some(request_line) = read_line_capped(reader)? else {
        return write_error(
            stream,
            &ApiError::new(414, "bad_request", "request line too long"),
        );
    };
    let mut content_length = Some(0usize);
    let mut auth = String::new();
    let mut host = None::<String>;
    let mut has_origin = false;
    let mut headers = 0usize;
    loop {
        let Some(line) = read_line_capped(reader)? else {
            return write_error(
                stream,
                &ApiError::new(431, "bad_request", "header too long"),
            );
        };
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return write_error(
                stream,
                &ApiError::new(431, "bad_request", "too many headers"),
            );
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().ok();
            } else if name.eq_ignore_ascii_case("authorization") {
                auth = value.to_string();
            } else if name.eq_ignore_ascii_case("host") {
                host = Some(value.to_ascii_lowercase());
            } else if name.eq_ignore_ascii_case("origin") {
                has_origin = true;
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return write_error(stream, &ApiError::bad_request("bad request"));
    };

    // Only a local, non-browser client: no Origin, and a Host naming this
    // hub's loopback port.
    let port = stream.local_addr().map(|a| a.port()).unwrap_or(0);
    let host_ok = host
        .as_deref()
        .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"));
    if has_origin || !host_ok {
        return refuse_early(
            reader,
            stream,
            content_length,
            &ApiError::new(403, "refused", "only local clients may use the hub"),
        );
    }
    let Some(content_length) = content_length else {
        return write_error(stream, &ApiError::bad_request("bad Content-Length"));
    };

    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if method == "GET" && path == "/v1/hello" {
        return match hello_challenge(query) {
            Some(c) => write_json(stream, 200, &json!({ "hash": hello_hash(&hub.nonce, c) })),
            None => write_error(
                stream,
                &ApiError::bad_request("send a challenge: /v1/hello?c=<64 hex characters>"),
            ),
        };
    }

    // The token is checked before the body is read or anything is routed.
    let token = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))
        .unwrap_or("")
        .trim();
    let Some(who) = hub.resolve(token) else {
        return refuse_early(
            reader,
            stream,
            Some(content_length),
            &ApiError::new(
                401,
                "unauthorized",
                "no agent identity (unknown or revoked token)",
            ),
        );
    };
    let Some(permit) = Authenticated::acquire(active, &who.tab_id, hub.config.max_connections)
    else {
        return write_error(
            stream,
            &ApiError::new(503, "unavailable", "the hub is busy; try again"),
        );
    };
    *authenticated = Some(permit);
    slot.take();
    if content_length > MAX_BODY {
        return refuse_early(
            reader,
            stream,
            Some(content_length),
            &ApiError::new(413, "bad_request", "body too large"),
        );
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;

    if method != "POST" {
        return write_error(stream, &ApiError::new(405, "bad_request", "use POST"));
    }
    let body: Value = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return write_error(stream, &ApiError::bad_request(format!("bad JSON: {e}"))),
        }
    };

    let probe = stream.try_clone()?;
    let gone = move || client_gone(&probe);
    match route(hub, &who, path, body, &gone) {
        Ok(v) => write_json(stream, 200, &v),
        Err(e) => write_error(stream, &e),
    }
}

/// The `c` query parameter of `/v1/hello`: exactly 64 hex characters (32
/// random bytes, chosen fresh by the client for each check).
fn hello_challenge(query: &str) -> Option<&str> {
    let c = query.split('&').find_map(|kv| kv.strip_prefix("c="))?;
    (c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit())).then_some(c)
}

/// What `/v1/hello?c=<challenge>` answers: lowercase hex of
/// `sha256(nonce || challenge)`, hashing the ASCII nonce string from
/// `hub.json` followed by the ASCII challenge exactly as sent (no hex
/// decoding). Only a process that knows the nonce can produce it, and a
/// fresh challenge means an old answer can't be replayed; the nonce itself
/// never goes over the wire. `oo-cli` computes the same thing.
fn hello_hash(nonce: &str, challenge: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(nonce.as_bytes());
    h.update(challenge.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Answer, then read and drop the unread body (bounded, nothing kept).
/// Closing a socket with unread input makes the OS send a reset, which can
/// destroy the response before the client reads it.
fn refuse_early(
    reader: &mut BufReader<DeadlineReader>,
    stream: &mut TcpStream,
    content_length: Option<usize>,
    e: &ApiError,
) -> std::io::Result<()> {
    write_error(stream, e)?;
    let n = content_length.unwrap_or(0).min(MAX_BODY) as u64;
    std::io::copy(&mut reader.take(n), &mut std::io::sink())?;
    Ok(())
}

/// The client hung up (EOF or error on a non-blocking peek). Cheap enough to
/// call a few times a second while a long-poll waits.
fn client_gone(s: &TcpStream) -> bool {
    if s.set_nonblocking(true).is_err() {
        return false;
    }
    let mut b = [0u8; 1];
    let r = s.peek(&mut b);
    let _ = s.set_nonblocking(false);
    match r {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => e.kind() != ErrorKind::WouldBlock && e.kind() != ErrorKind::Interrupted,
    }
}

#[derive(Deserialize)]
struct AskBody {
    to: String,
    text: String,
    #[serde(default)]
    timeout_min: Option<u64>,
}

#[derive(Deserialize)]
struct ReplyBody {
    id: String,
    text: String,
}

#[derive(Deserialize)]
struct WaitBody {
    id: String,
}

fn parse<T: for<'de> Deserialize<'de>>(body: Value) -> Result<T, ApiError> {
    serde_json::from_value(body).map_err(|e| ApiError::bad_request(format!("bad request: {e}")))
}

fn view(v: crate::RequestView) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::new(500, "error", e.to_string()))
}

fn route(
    hub: &Hub,
    who: &crate::Identity,
    path: &str,
    body: Value,
    gone: &dyn Fn() -> bool,
) -> Result<Value, ApiError> {
    match path {
        "/v1/agents" => hub.op_agents(who),
        "/v1/tasks" => hub.op_tasks(who),
        "/v1/ask" => {
            let b: AskBody = parse(body)?;
            view(hub.op_ask(who, &b.to, &b.text, b.timeout_min, gone)?)
        }
        "/v1/reply" => {
            let b: ReplyBody = parse(body)?;
            view(hub.op_reply(who, &b.id, &b.text)?)
        }
        "/v1/spawn" => {
            let b: SpawnArgs = parse(body)?;
            view(hub.op_spawn(who, &b, gone)?)
        }
        "/v1/wait" => {
            let b: WaitBody = parse(body)?;
            view(hub.op_wait(who, &b.id, gone)?)
        }
        _ => Err(ApiError::not_found(format!("no endpoint {path}"))),
    }
}

fn write_error(stream: &mut TcpStream, e: &ApiError) -> std::io::Result<()> {
    write_json(
        stream,
        e.status,
        &json!({ "error": e.message, "code": e.code }),
    )
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(body).unwrap_or_default();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows only (CI): an accepted connection is not inherited by child
    /// processes once `no_inherit` ran, as the accept loop does.
    #[cfg(windows)]
    #[test]
    fn accepted_connections_are_not_inherited() {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        no_inherit(&s);
        let mut flags = 0u32;
        let handle = s.as_raw_socket() as usize as HANDLE;
        // SAFETY: `s` is open; this only reads its handle flags.
        assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0, "flags {flags:#x}");
    }

    #[test]
    fn deadline_reader_refuses_after_the_deadline() {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let mut r = DeadlineReader {
            stream: s,
            deadline: Instant::now(),
        };
        let e = r.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::TimedOut);
    }
}
