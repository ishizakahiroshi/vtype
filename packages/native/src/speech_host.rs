//! The daemon's own speech page server (standalone plan C3): a small HTTP and WebSocket server on
//! 127.0.0.1 that serves the speech page compiled in by build.rs (speech_assets.rs) to the Chrome
//! the daemon starts, and relays the page's WebSocket to `Core`: `HostHello`, then
//! `FromExtension` for every message, and `Reply::ToExtension` back.
//!
//! Safety (parent plan S6):
//! - it listens on 127.0.0.1 only, never on every interface;
//! - every path carries a token made fresh at each start (`/t/<token>/…`). A wrong token, a missing
//!   one and a missing file all get the same 404, so the token cannot be guessed piece by piece;
//! - the WebSocket is accepted only from the page itself: `Origin` must be exactly
//!   `http://127.0.0.1:<port>`, so a web site open in some browser cannot connect.
//!
//! The port is one of a fixed few, not a random one: Chrome remembers the microphone grant per
//! origin, and the origin includes the port.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use serde_json::Value;
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

use crate::about::AboutLink;
use crate::daemon::{Event, NEXT_CONN};
use crate::protocol::{Reply, Request};
use crate::speech_assets::asset;

/// Tried in order; the first free one is used.
pub const SPEECH_PORTS: [u16; 3] = [47213, 47214, 47215];

/// Most connections at once that have shown this start's token (the pages, their sockets and the
/// settings page's requests), to prevent thread exhaustion.
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
/// Most connections at once whose request has not shown the token yet. They are counted apart from
/// the pages' own, and when one more comes one of them is let go (see `add_unchecked`): the pages
/// send their request as soon as they connect, so connections that send none, or that keep
/// connecting, cannot keep them out. Each of them ends at `HEAD_TIMEOUT` anyway.
const MAX_UNCHECKED_CONNECTIONS: usize = 64;

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One of the `MAX_CONCURRENT_CONNECTIONS` places, or `None` when all are taken.
fn take_place(active: &Arc<AtomicUsize>) -> Option<ConnGuard> {
    if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONCURRENT_CONNECTIONS {
        active.fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    Some(ConnGuard(active.clone()))
}

/// Connections whose request has not shown the token yet, oldest first.
#[derive(Default)]
struct Unchecked {
    next: u64,
    conns: VecDeque<UncheckedConn>,
}

struct UncheckedConn {
    id: u64,
    stream: TcpStream,
    /// Set once its thread has started to wait for the request.
    waiting: Arc<AtomicBool>,
}

/// A connection's entry among the unchecked ones; dropping it takes the entry out.
struct UncheckedEntry {
    list: Arc<Mutex<Unchecked>>,
    id: u64,
    waiting: Arc<AtomicBool>,
}

impl UncheckedEntry {
    /// Its thread is about to read the request. A page's request is already there by then, so the
    /// page leaves the list at once; a connection that sends nothing stays here, waiting.
    fn waiting(&self) {
        self.waiting.store(true, Ordering::SeqCst);
    }
}

impl Drop for UncheckedEntry {
    fn drop(&mut self) {
        let mut list = self.list.lock().unwrap_or_else(|e| e.into_inner());
        list.conns.retain(|c| c.id != self.id);
    }
}

/// Counts a new connection among the unchecked ones. When there are too many, the oldest of those
/// already waiting for their request is let go. A new connection whose thread has not read yet
/// (a page's, a moment after it connected) is not chosen while there are any: otherwise a program
/// that keeps connecting could push the page out before its request is read. Only when none is
/// waiting yet is one chosen at random.
fn add_unchecked(list: &Arc<Mutex<Unchecked>>, stream: &TcpStream) -> Option<UncheckedEntry> {
    let handle = stream.try_clone().ok()?;
    let mut unchecked = list.lock().unwrap_or_else(|e| e.into_inner());
    while unchecked.conns.len() >= MAX_UNCHECKED_CONNECTIONS {
        let len = unchecked.conns.len();
        let i = unchecked.conns.iter().position(|c| c.waiting.load(Ordering::SeqCst)).unwrap_or_else(|| {
            let mut bytes = [0u8; 8];
            let _ = getrandom::fill(&mut bytes);
            (u64::from_le_bytes(bytes) % len as u64) as usize
        });
        let Some(gone) = unchecked.conns.remove(i) else { break };
        tracing::debug!("speech page connection let go: too many without a request");
        let _ = gone.stream.shutdown(Shutdown::Both);
    }
    let id = unchecked.next;
    unchecked.next += 1;
    let waiting = Arc::new(AtomicBool::new(false));
    unchecked.conns.push_back(UncheckedConn { id, stream: handle, waiting: waiting.clone() });
    Some(UncheckedEntry { list: list.clone(), id, waiting })
}

fn valid_host(host_header: Option<&str>, port: u16) -> bool {
    let Some(host) = host_header else { return false };
    let host = host.trim().to_ascii_lowercase();
    host == "127.0.0.1"
        || host == "localhost"
        || host == format!("127.0.0.1:{port}")
        || host == format!("localhost:{port}")
}

/// A request's line and headers may not be longer than this.
const HEAD_LIMIT: usize = 8 * 1024;
/// How long a client has to send its request (head and body together, however slowly the bytes
/// come: it is one deadline, not a fresh timeout for every read).
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the rest of a refused request is read and thrown away, all of it together.
const REFUSE_DRAIN: Duration = Duration::from_millis(500);
/// How often the WebSocket loop looks for replies while it waits for the page.
const POLL: Duration = Duration::from_millis(100);
/// The largest settings body accepted (the replacement table is at most 200 short entries).
const CONFIG_LIMIT: usize = 64 * 1024;
/// How long a settings request waits for the daemon.
const CONFIG_WAIT: Duration = Duration::from_secs(2);

pub struct SpeechHost {
    port: u16,
    token: String,
}

impl SpeechHost {
    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The only origin the WebSocket accepts.
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// What Chrome opens.
    pub fn page_url(&self) -> String {
        format!("{}/t/{}/speech", self.origin(), self.token)
    }
}

/// Listens on the first free port of `SPEECH_PORTS` and serves in the background.
pub fn start(tx: Sender<Event>) -> Result<SpeechHost> {
    start_on(&SPEECH_PORTS, tx)
}

fn start_on(ports: &[u16], tx: Sender<Event>) -> Result<SpeechHost> {
    let (listener, port) = bind(ports)?;
    let host = SpeechHost { port, token: new_token()? };
    let token = host.token.clone();
    let origin = host.origin();
    let active_conns = Arc::new(AtomicUsize::new(0));
    let unchecked = Arc::new(Mutex::new(Unchecked::default()));
    tracing::info!(port, "speech page server listening");
    thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let Some(entry) = add_unchecked(&unchecked, &stream) else { continue };
                    #[cfg(test)]
                    let hold = tests::take_hold(port);
                    let (tx, token, origin) = (tx.clone(), token.clone(), origin.clone());
                    let active = active_conns.clone();
                    thread::spawn(move || {
                        #[cfg(test)]
                        if let Some(hold) = hold {
                            let _ = hold.recv();
                        }
                        if let Err(e) = serve(stream, entry, &active, port, &token, &origin, tx) {
                            tracing::debug!(error = %e, "speech page connection ended");
                        }
                    });
                }
                Err(e) => tracing::warn!(error = %e, "speech page connection failed"),
            }
        }
    });
    Ok(host)
}

fn bind(ports: &[u16]) -> Result<(TcpListener, u16)> {
    let mut last = None;
    for &port in ports {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => {
                let port = listener.local_addr()?.port();
                return Ok((listener, port));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(anyhow!("no free port for the speech page among {ports:?}: {last:?}"))
}

/// 32 hex digits: 128 bits from the OS's secure random source. The token is what keeps other
/// local programs and web pages away from the page, so it must not be guessable.
fn new_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no secure random source for the speech page token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

struct Head {
    method: String,
    path: String,
    query: Option<String>,
    headers: HashMap<String, String>,
    /// Bytes read past the end of the head.
    rest: Vec<u8>,
    /// When the whole request (a body too) has to be in.
    deadline: Instant,
}

/// One read that waits only for what is left until `deadline`; `TimedOut` once it has passed.
fn read_by(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> io::Result<usize> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    stream.set_read_timeout(Some(left))?;
    stream.read(buf)
}

fn read_head(stream: &mut TcpStream, deadline: Instant) -> io::Result<Option<Head>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > HEAD_LIMIT {
            return Ok(None);
        }
        let n = read_by(stream, &mut chunk, deadline)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let Ok(text) = std::str::from_utf8(&buf[..end]) else { return Ok(None) };
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target)) = (first.next(), first.next()) else { return Ok(None) };
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    Ok(Some(Head {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or_default().to_string(),
        query: target.split_once('?').map(|(_, q)| q.to_string()),
        headers,
        rest: buf[end + 4..].to_vec(),
        deadline,
    }))
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Answers a refused `POST` and reads what is left of its body (up to a bound): closing a socket
/// with unread data makes Windows reset the connection, and the client never sees the answer.
fn refuse(stream: &mut TcpStream, status: &str, text: &[u8]) -> io::Result<()> {
    respond(stream, status, "text/plain; charset=utf-8", text)?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let until = Instant::now() + REFUSE_DRAIN;
    let mut buf = [0u8; 8192];
    let mut left = 4 * CONFIG_LIMIT;
    while left > 0 {
        match read_by(stream, &mut buf, until) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
    Ok(())
}

fn not_found(stream: &mut TcpStream) -> io::Result<()> {
    respond(stream, "404 Not Found", "text/plain; charset=utf-8", b"not found")
}

/// How long a launch address stays valid.
const LAUNCH_TTL: Duration = Duration::from_secs(30);
/// Launch addresses handed out and not yet used (with when they expire).
static LAUNCH_NONCES: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

/// The address to give the browser's command line for `url` (`.../t/<token>/<rest>`): a
/// single-use, short-lived address (`/b/<nonce>/<rest>`) that redirects to `url`.
/// Anything else is returned unchanged.
pub fn launch_url(url: &str) -> String {
    let Some((origin, rest)) = url.split_once("/t/") else { return url.to_string() };
    let Some((_, tail)) = rest.split_once('/') else { return url.to_string() };
    let Ok(nonce) = new_token() else { return url.to_string() };
    let now = Instant::now();
    let mut live = LAUNCH_NONCES.lock().unwrap_or_else(|e| e.into_inner());
    live.retain(|(_, until)| *until > now);
    live.push((nonce.clone(), now + LAUNCH_TTL));
    format!("{origin}/b/{nonce}/{tail}")
}

/// Uses up a launch address. True once, and only before it expires.
fn take_launch_nonce(nonce: &str) -> bool {
    let now = Instant::now();
    let mut live = LAUNCH_NONCES.lock().unwrap_or_else(|e| e.into_inner());
    live.retain(|(_, until)| *until > now);
    match live.iter().position(|(n, _)| n == nonce) {
        Some(i) => {
            live.swap_remove(i);
            true
        }
        None => false,
    }
}

fn serve(
    mut stream: TcpStream,
    unchecked: UncheckedEntry,
    active: &Arc<AtomicUsize>,
    port: u16,
    token: &str,
    origin: &str,
    tx: Sender<Event>,
) -> io::Result<()> {
    unchecked.waiting();
    let Some(head) = read_head(&mut stream, Instant::now() + HEAD_TIMEOUT)? else { return Ok(()) };
    let host_hdr = head.headers.get("host").map(String::as_str);
    if !valid_host(host_hdr, port) {
        return refuse(&mut stream, "403 Forbidden", b"forbidden");
    }
    if let Some(rest) = head.path.strip_prefix("/b/") {
        let Some((nonce, name)) = rest.split_once('/') else { return not_found(&mut stream) };
        if head.method != "GET" || name.contains("..") || !take_launch_nonce(nonce) {
            return not_found(&mut stream);
        }
        let query = head.query.as_deref().map(|q| format!("?{q}")).unwrap_or_default();
        let reply = format!(
            "HTTP/1.1 302 Found\r\nLocation: /t/{token}/{name}{query}\r\nContent-Length: 0\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(reply.as_bytes())?;
        return stream.flush();
    }
    // Everything that is not this start's token gets the same answer.
    let Some(name) =
        head.path.strip_prefix("/t/").and_then(|p| p.strip_prefix(token)).and_then(|p| p.strip_prefix('/'))
    else {
        return not_found(&mut stream);
    };
    // It showed the token: from here it counts among the pages' own connections.
    drop(unchecked);
    let Some(_place) = take_place(active) else {
        tracing::warn!("speech page connection refused: max connections reached");
        return unavailable(&mut stream);
    };
    if name == "api/config" {
        return serve_config(stream, head, origin, tx);
    }
    if name == "api/open" {
        return serve_open(stream, head, origin, tx);
    }
    if name == "api/autostart" {
        return serve_autostart(stream, head, origin, tx);
    }
    if head.method != "GET" || name.contains("..") {
        return not_found(&mut stream);
    }
    if name == "ws" {
        return serve_socket(stream, head, origin, tx);
    }
    if name == "api/about" {
        let body = serde_json::to_vec(&serde_json::json!({ "version": env!("CARGO_PKG_VERSION") }))
            .map_err(io::Error::other)?;
        return respond(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
    }
    let name = match name {
        "speech" => "speech.html",
        "settings" => "settings.html",
        other => other,
    };
    match asset(name) {
        Some((content_type, body)) => respond(&mut stream, "200 OK", content_type, body),
        None => not_found(&mut stream),
    }
}

/// The body of a `POST` the settings page sent: accepted only from the page itself (`Origin`), as
/// JSON, up to `CONFIG_LIMIT` bytes. `None` when it was refused (the refusal is answered).
fn page_post_body(stream: &mut TcpStream, head: &Head, origin: &str) -> io::Result<Option<Vec<u8>>> {
    let header = |name: &str| head.headers.get(name).map(String::as_str).unwrap_or_default();
    if header("origin") != origin {
        refuse(stream, "403 Forbidden", b"forbidden")?;
        return Ok(None);
    }
    if !header("content-type").to_ascii_lowercase().starts_with("application/json") {
        refuse(stream, "415 Unsupported Media Type", b"json only")?;
        return Ok(None);
    }
    let Ok(len) = header("content-length").parse::<usize>() else {
        refuse(stream, "411 Length Required", b"length required")?;
        return Ok(None);
    };
    if len > CONFIG_LIMIT {
        refuse(stream, "413 Payload Too Large", b"too large")?;
        return Ok(None);
    }
    let mut body = head.rest.clone();
    body.truncate(len);
    let mut filled = body.len();
    body.resize(len, 0);
    while filled < len {
        match read_by(stream, &mut body[filled..], head.deadline)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => filled += n,
        }
    }
    Ok(Some(body))
}

/// `req` to the daemon, and its reply; `None` when it is gone or does not answer in time.
fn ask(tx: &Sender<Event>, req: Request) -> Option<Reply> {
    let (out, answer) = mpsc::channel::<Reply>();
    let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    tx.send(Event::Request { conn, req, out }).ok()?;
    answer.recv_timeout(CONFIG_WAIT).ok()
}

fn unavailable(stream: &mut TcpStream) -> io::Result<()> {
    respond(stream, "503 Service Unavailable", "text/plain; charset=utf-8", b"unavailable")
}

/// `GET` / `POST /t/<token>/api/config`: the settings page reads and changes the desktop app's
/// settings.
fn serve_config(mut stream: TcpStream, head: Head, origin: &str, tx: Sender<Event>) -> io::Result<()> {
    let req = match head.method.as_str() {
        "GET" => Request::GetConfig,
        "POST" => {
            let Some(body) = page_post_body(&mut stream, &head, origin)? else { return Ok(()) };
            match serde_json::from_slice(&body) {
                Ok(config) => Request::SetConfig { config },
                Err(_) => return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad config"),
            }
        }
        _ => return not_found(&mut stream),
    };
    match ask(&tx, req) {
        Some(Reply::Config { config }) => {
            let body = serde_json::to_vec(&config).map_err(io::Error::other)?;
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", &body)
        }
        _ => unavailable(&mut stream),
    }
}

/// `POST /t/<token>/api/open` with `{"link": "<name>"}`: a link of the settings page's "About
/// vtype", which the daemon opens in the usual browser. Only the names of `AboutLink` exist.
fn serve_open(mut stream: TcpStream, head: Head, origin: &str, tx: Sender<Event>) -> io::Result<()> {
    #[derive(serde::Deserialize)]
    struct Open {
        link: AboutLink,
    }
    if head.method != "POST" {
        return not_found(&mut stream);
    }
    let Some(body) = page_post_body(&mut stream, &head, origin)? else { return Ok(()) };
    let Ok(Open { link }) = serde_json::from_slice(&body) else {
        return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad link");
    };
    match ask(&tx, Request::OpenLink { link }) {
        Some(Reply::Ok) => respond(&mut stream, "204 No Content", "text/plain; charset=utf-8", b""),
        _ => unavailable(&mut stream),
    }
}

/// `GET` / `POST /t/<token>/api/autostart` (`{"enabled": bool}`): whether vtype starts at sign-in
/// (plan C12). Both answer `{"enabled", "canChange"}`, after switching for `POST`.
fn serve_autostart(mut stream: TcpStream, head: Head, origin: &str, tx: Sender<Event>) -> io::Result<()> {
    #[derive(serde::Deserialize)]
    struct Switch {
        enabled: bool,
    }
    let req = match head.method.as_str() {
        "GET" => Request::GetAutostart,
        "POST" => {
            let Some(body) = page_post_body(&mut stream, &head, origin)? else { return Ok(()) };
            match serde_json::from_slice(&body) {
                Ok(Switch { enabled }) => Request::SetAutostart { enabled },
                Err(_) => return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad switch"),
            }
        }
        _ => return not_found(&mut stream),
    };
    match ask(&tx, req) {
        Some(Reply::Autostart { autostart }) => {
            let body = serde_json::to_vec(&autostart).map_err(io::Error::other)?;
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", &body)
        }
        _ => unavailable(&mut stream),
    }
}

fn serve_socket(mut stream: TcpStream, head: Head, origin: &str, tx: Sender<Event>) -> io::Result<()> {
    let header = |name: &str| head.headers.get(name).map(String::as_str).unwrap_or_default();
    if header("origin") != origin {
        tracing::warn!(origin = header("origin"), "speech page socket refused: foreign origin");
        return respond(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"forbidden");
    }
    let key = header("sec-websocket-key");
    if !header("upgrade").eq_ignore_ascii_case("websocket") || key.is_empty() || header("sec-websocket-version") != "13"
    {
        return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad request");
    }
    let accept = derive_accept_key(key.as_bytes());
    stream.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .as_bytes(),
    )?;
    stream.set_read_timeout(Some(POLL))?;
    let mut ws = WebSocket::from_partially_read(stream, head.rest, Role::Server, None);
    relay(&mut ws, origin, tx);
    Ok(())
}

/// One page connection: `HostHello` first,
/// then the page's messages in and `ToExtension` replies out, until either side goes away.
fn relay(ws: &mut WebSocket<TcpStream>, origin: &str, tx: Sender<Event>) {
    let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let (out_tx, out_rx) = mpsc::channel::<Reply>();
    let hello = Request::HostHello { origin: origin.to_string() };
    if tx.send(Event::Request { conn, req: hello, out: out_tx.clone() }).is_ok() {
        tracing::info!(conn, "speech page connected");
        'relay: loop {
            match ws.read() {
                Ok(Message::Text(text)) => match serde_json::from_str::<Value>(text.as_str()) {
                    Ok(message) => {
                        let req = Request::FromExtension { message };
                        if tx.send(Event::Request { conn, req, out: out_tx.clone() }).is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "unreadable message from the speech page"),
                },
                Ok(_) => {} // pings are answered by tungstenite; a close is answered on the next write
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
            loop {
                match out_rx.try_recv() {
                    Ok(Reply::ToExtension { message }) => {
                        if ws.send(Message::text(message.to_string())).is_err() {
                            break 'relay;
                        }
                    }
                    Ok(_) => {} // replies meant for the command line
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
            match ws.flush() {
                Ok(()) => {}
                Err(tungstenite::Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }
    }
    tracing::info!(conn, "speech page disconnected");
    let _ = tx.send(Event::Closed { conn });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::SocketAddr;
    use std::sync::mpsc::Receiver;
    use tungstenite::client::IntoClientRequest;

    fn host() -> (SpeechHost, Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        (start_on(&[0], tx).unwrap(), rx)
    }

    fn addr(h: &SpeechHost) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, h.port()))
    }

    fn get(h: &SpeechHost, path: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(addr(h)).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&all[..end]).into_owned(), all[end + 4..].to_vec())
    }

    fn socket(h: &SpeechHost, path: &str, origin: &str) -> tungstenite::Result<WebSocket<TcpStream>> {
        let mut req = format!("ws://127.0.0.1:{}{path}", h.port()).into_client_request().unwrap();
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        let stream = TcpStream::connect(addr(h)).unwrap();
        tungstenite::client(req, stream).map(|(ws, _)| ws).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(e) => e,
            tungstenite::HandshakeError::Interrupted(_) => unreachable!(),
        })
    }

    fn next(rx: &Receiver<Event>) -> Event {
        rx.recv_timeout(Duration::from_secs(5)).expect("an event")
    }

    #[test]
    fn listens_on_loopback_only() {
        let (h, _rx) = host();
        assert!(h.page_url().starts_with("http://127.0.0.1:"));
        let (listener, _) = bind(&[0]).unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());
    }

    #[test]
    fn the_token_is_128_bits_of_hex_and_new_each_start() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn serves_the_page_with_the_right_token() {
        let (h, _rx) = host();
        let (head, body) = get(&h, &format!("/t/{}/speech", h.token));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("text/html; charset=utf-8"));
        assert!(head.contains("Cache-Control: no-store"));
        assert!(head.contains("X-Content-Type-Options: nosniff"));
        assert!(String::from_utf8_lossy(&body).contains("speech.js"));
        let (head, body) = get(&h, &format!("/t/{}/dict/base.dat.gz?x=1", h.token));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(!body.is_empty());
    }

    #[test]
    fn everything_else_is_the_same_404() {
        let (h, _rx) = host();
        let wrong = "0".repeat(32);
        for path in [
            format!("/t/{wrong}/speech"),
            "/speech".to_string(),
            "/".to_string(),
            format!("/t/{}", h.token),
            format!("/t/{}/../x", h.token),
            format!("/t/{}/nothing.js", h.token),
            format!("/t/{}x/speech", h.token),
        ] {
            let (head, body) = get(&h, &path);
            assert!(head.starts_with("HTTP/1.1 404"), "{path}: {head}");
            assert_eq!(body, b"not found", "{path}");
        }
    }

    #[test]
    fn a_launch_address_works_once() {
        let (h, _rx) = host();
        let page = format!("{}?consent=1", h.page_url());
        let launch = launch_url(&page);
        assert!(!launch.contains(&h.token), "{launch}");
        let path = launch.strip_prefix(&h.origin()).unwrap();
        let (head, _) = get(&h, path);
        assert!(head.starts_with("HTTP/1.1 302"), "{head}");
        assert!(head.contains(&format!("Location: /t/{}/speech?consent=1", h.token)), "{head}");
        let (head, _) = get(&h, path);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        let (head, _) = get(&h, "/b/not-issued/speech");
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    }

    #[test]
    fn a_taken_port_moves_to_the_next() {
        let (busy, taken) = bind(&[0]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let h = start_on(&[taken, 0], tx).unwrap();
        assert_ne!(h.port(), taken);
        drop(busy);
    }

    #[test]
    fn the_page_socket_relays_both_ways() {
        let (h, rx) = host();
        let mut ws = socket(&h, &format!("/t/{}/ws", h.token), &h.origin()).unwrap();
        let (conn, out) = match next(&rx) {
            Event::Request { conn, req: Request::HostHello { origin }, out } => {
                assert_eq!(origin, h.origin());
                (conn, out)
            }
            _ => panic!("expected host-hello"),
        };
        ws.send(Message::text(json!({"type":"hello","extensionVersion":"desktop-page"}).to_string())).unwrap();
        match next(&rx) {
            Event::Request { conn: c, req: Request::FromExtension { message }, .. } => {
                assert_eq!(c, conn);
                assert_eq!(message["type"], "hello");
            }
            _ => panic!("expected from-extension"),
        }
        out.send(Reply::Ok).unwrap(); // not for the page: dropped
        out.send(Reply::ToExtension { message: json!({"type":"start"}) }).unwrap();
        let got = loop {
            match ws.read().unwrap() {
                Message::Text(t) => break t,
                _ => continue,
            }
        };
        assert_eq!(serde_json::from_str::<Value>(got.as_str()).unwrap(), json!({"type":"start"}));
        ws.close(None).unwrap();
        loop {
            match next(&rx) {
                Event::Closed { conn: c } => {
                    assert_eq!(c, conn);
                    break;
                }
                _ => continue,
            }
        }
    }

    /// Answers settings requests like Core: GetConfig with `current`, SetConfig by taking it.
    fn settings_core(rx: Receiver<Event>) -> std::thread::JoinHandle<Vec<crate::config::NativeConfig>> {
        thread::spawn(move || {
            let mut current = crate::config::NativeConfig::default();
            let mut set = Vec::new();
            while let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
                if let Event::Request { req, out, .. } = ev {
                    match req {
                        Request::GetConfig => {}
                        Request::SetConfig { config } => {
                            set.push(config.clone());
                            current = config;
                        }
                        _ => continue,
                    }
                    let _ = out.send(Reply::Config { config: current.clone() });
                }
            }
            set
        })
    }

    fn raw(h: &SpeechHost, request: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(addr(h)).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&all[..end]).into_owned(), all[end + 4..].to_vec())
    }

    fn post(h: &SpeechHost, token: &str, origin: &str, content_type: &str, body: &str) -> (String, Vec<u8>) {
        post_to(h, &format!("/t/{token}/api/config"), origin, content_type, body)
    }

    fn post_to(h: &SpeechHost, path: &str, origin: &str, content_type: &str, body: &str) -> (String, Vec<u8>) {
        raw(
            h,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\n\
                 Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    #[test]
    fn the_settings_page_reads_and_changes_the_config() {
        let (tx, rx) = mpsc::channel();
        let h = start_on(&[0], tx).unwrap();
        let core = settings_core(rx);
        let (head, body) = get(&h, &format!("/t/{}/api/config", h.token));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("application/json"));
        let got: crate::config::NativeConfig = serde_json::from_slice(&body).unwrap();
        assert_eq!(got, crate::config::NativeConfig::default());

        let change = crate::config::NativeConfig { hotkey: Some("Ctrl+Alt+V".into()), ..Default::default() };
        let (head, body) =
            post(&h, &h.token, &h.origin(), "application/json", &serde_json::to_string(&change).unwrap());
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let applied: crate::config::NativeConfig = serde_json::from_slice(&body).unwrap();
        assert_eq!(applied.hotkey.as_deref(), Some("Ctrl+Alt+V"));
        drop(h);
        assert_eq!(core.join().unwrap(), vec![change]);
    }

    #[test]
    fn a_change_from_elsewhere_or_not_json_or_too_big_is_refused() {
        let (h, rx) = host();
        let json = serde_json::to_string(&crate::config::NativeConfig::default()).unwrap();
        let (head, _) = post(&h, &h.token, "https://example.com", "application/json", &json);
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, _) = post(&h, &h.token, &h.origin(), "text/plain", &json);
        assert!(head.starts_with("HTTP/1.1 415"), "{head}");
        let big = format!("{{\"hotkey\":\"{}\"}}", "x".repeat(CONFIG_LIMIT));
        let (head, _) = post(&h, &h.token, &h.origin(), "application/json", &big);
        assert!(head.starts_with("HTTP/1.1 413"), "{head}");
        let (head, _) = post(&h, &"0".repeat(32), &h.origin(), "application/json", &json);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        // None of them reached the daemon.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn the_settings_page_reads_the_version() {
        let (h, _rx) = host();
        let (head, body) = get(&h, &format!("/t/{}/api/about", h.token));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let about: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(about["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_settings_page_has_a_link_opened_by_its_name_only() {
        let (tx, rx) = mpsc::channel();
        let h = start_on(&[0], tx).unwrap();
        let core = thread::spawn(move || {
            let mut asked = Vec::new();
            while let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
                if let Event::Request { req, out, .. } = ev {
                    asked.push(req);
                    let _ = out.send(Reply::Ok);
                }
            }
            asked
        });
        let path = format!("/t/{}/api/open", h.token);
        let (head, _) = post_to(&h, &path, &h.origin(), "application/json", r#"{"link":"source"}"#);
        assert!(head.starts_with("HTTP/1.1 204"), "{head}");
        // A URL is not a link name; a foreign page may not ask.
        let (head, _) = post_to(&h, &path, &h.origin(), "application/json", r#"{"link":"https://example.com"}"#);
        assert!(head.starts_with("HTTP/1.1 400"), "{head}");
        let (head, _) = post_to(&h, &path, "https://example.com", "application/json", r#"{"link":"source"}"#);
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, _) = get(&h, &path);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        drop(h);
        assert_eq!(core.join().unwrap(), vec![Request::OpenLink { link: AboutLink::Source }]);
    }

    #[test]
    fn the_settings_page_reads_and_switches_starting_at_sign_in() {
        use crate::platform::Autostart;
        let (tx, rx) = mpsc::channel();
        let h = start_on(&[0], tx).unwrap();
        // Like Core: off until switched; a switch to off fails.
        let core = thread::spawn(move || {
            let mut asked = Vec::new();
            let mut state = Autostart { enabled: false, can_change: true };
            while let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
                if let Event::Request { req, out, .. } = ev {
                    let reply = match req {
                        Request::SetAutostart { enabled: false } => Reply::error("autostart_failed", "no"),
                        Request::SetAutostart { enabled } => {
                            state.enabled = enabled;
                            Reply::Autostart { autostart: state }
                        }
                        _ => Reply::Autostart { autostart: state },
                    };
                    asked.push(req);
                    let _ = out.send(reply);
                }
            }
            asked
        });
        let path = format!("/t/{}/api/autostart", h.token);
        let (head, body) = get(&h, &path);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled": false, "canChange": true}));
        let (head, body) = post_to(&h, &path, &h.origin(), "application/json", r#"{"enabled":true}"#);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled": true, "canChange": true}));
        let (head, _) = post_to(&h, &path, &h.origin(), "application/json", r#"{"enabled":false}"#);
        assert!(head.starts_with("HTTP/1.1 503"), "{head}");
        // Not a switch, or not from the settings page: the daemon is not asked.
        let (head, _) = post_to(&h, &path, &h.origin(), "application/json", r#"{"enabled":"yes"}"#);
        assert!(head.starts_with("HTTP/1.1 400"), "{head}");
        let (head, _) = post_to(&h, &path, "https://example.com", "application/json", r#"{"enabled":true}"#);
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        drop(h);
        let asked = core.join().unwrap();
        assert_eq!(
            asked,
            vec![
                Request::GetAutostart,
                Request::SetAutostart { enabled: true },
                Request::SetAutostart { enabled: false }
            ]
        );
    }

    #[test]
    fn a_foreign_origin_is_refused() {
        let (h, rx) = host();
        let err = socket(&h, &format!("/t/{}/ws", h.token), "https://example.com").unwrap_err();
        assert!(matches!(err, tungstenite::Error::Http(ref r) if r.status() == 403), "{err:?}");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn a_wrong_token_socket_is_refused() {
        let (h, rx) = host();
        let err = socket(&h, &format!("/t/{}/ws", "0".repeat(32)), &h.origin()).unwrap_err();
        assert!(matches!(err, tungstenite::Error::Http(ref r) if r.status() == 404), "{err:?}");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    /// Sends one byte every `gap` until the server lets go of the connection (a write fails); how
    /// long that took, or `None` when it still held on after `limit`.
    fn trickle_until_dropped(mut s: TcpStream, gap: Duration, limit: Duration) -> Option<Duration> {
        let started = Instant::now();
        while started.elapsed() < limit {
            if s.write_all(b"a").and_then(|()| s.flush()).is_err() {
                return Some(started.elapsed());
            }
            thread::sleep(gap);
        }
        None
    }

    #[test]
    fn a_request_head_sent_a_byte_at_a_time_is_cut_off_at_the_deadline() {
        let (h, _rx) = host();
        let mut s = TcpStream::connect(addr(&h)).unwrap();
        s.write_all(b"G").unwrap();
        // Each byte comes well inside the time one read may wait; the request as a whole does not.
        let held = trickle_until_dropped(s, Duration::from_secs(1), HEAD_TIMEOUT + Duration::from_secs(4));
        assert!(held.is_some_and(|d| d < HEAD_TIMEOUT + Duration::from_secs(3)), "{held:?}");
    }

    #[test]
    fn a_settings_body_sent_a_byte_at_a_time_is_cut_off_at_the_deadline() {
        let (h, _rx) = host();
        let mut s = TcpStream::connect(addr(&h)).unwrap();
        write!(
            s,
            "POST /t/{}/api/config HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {}\r\n\
             Content-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{",
            h.token,
            h.origin()
        )
        .unwrap();
        let held = trickle_until_dropped(s, Duration::from_secs(1), HEAD_TIMEOUT + Duration::from_secs(4));
        assert!(held.is_some_and(|d| d < HEAD_TIMEOUT + Duration::from_secs(3)), "{held:?}");
    }

    #[test]
    fn the_rest_of_a_refused_request_is_not_waited_for_byte_by_byte() {
        let (h, _rx) = host();
        let mut s = TcpStream::connect(addr(&h)).unwrap();
        write!(s, "POST /t/{}/api/config HTTP/1.1\r\nHost: example.com\r\nContent-Length: 100000\r\n\r\n", h.token)
            .unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).unwrap();
        assert!(answer.starts_with(b"HTTP/1.1 403"), "{}", String::from_utf8_lossy(&answer));
        let held = trickle_until_dropped(s, Duration::from_millis(200), Duration::from_secs(4));
        assert!(held.is_some_and(|d| d < Duration::from_secs(3)), "{held:?}");
    }

    /// Opens `n` connections that never send anything, and waits until the server has them all.
    fn silent_connections(h: &SpeechHost, n: usize) -> Vec<TcpStream> {
        let idle = (0..n).map(|_| TcpStream::connect(addr(h)).unwrap()).collect();
        thread::sleep(Duration::from_millis(300));
        idle
    }

    #[test]
    fn connections_that_never_send_a_request_do_not_lock_the_pages_out() {
        let (h, rx) = host();
        let idle = silent_connections(&h, MAX_UNCHECKED_CONNECTIONS);
        let (head, _) = get(&h, &format!("/t/{}/speech", h.token));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let idle_too = silent_connections(&h, MAX_UNCHECKED_CONNECTIONS);
        let ws = socket(&h, &format!("/t/{}/ws", h.token), &h.origin());
        assert!(ws.is_ok(), "{:?}", ws.err());
        assert!(matches!(next(&rx), Event::Request { req: Request::HostHello { .. }, .. }));
        drop((idle, idle_too));
    }

    /// A connected pair: the server's end and the client's.
    fn pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (listener.accept().unwrap().0, client)
    }

    #[test]
    fn a_new_connection_not_read_yet_is_let_go_after_those_waiting() {
        let (listener, _) = bind(&[0]).unwrap();
        let list = Arc::new(Mutex::new(Unchecked::default()));
        let mut kept = Vec::new();
        let (page, _page_client) = pair(&listener);
        let page = add_unchecked(&list, &page).unwrap();
        // Far more connections than the limit come after it, each waiting before the page's
        // thread has read anything.
        for _ in 0..3 * MAX_UNCHECKED_CONNECTIONS {
            let (server, client) = pair(&listener);
            let entry = add_unchecked(&list, &server).unwrap();
            entry.waiting();
            kept.push((entry, client));
        }
        let ids: Vec<u64> = list.lock().unwrap().conns.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), MAX_UNCHECKED_CONNECTIONS);
        assert!(ids.contains(&page.id), "the page's connection was let go");
    }

    /// `get` that reports a failure instead of panicking.
    fn try_get(h: &SpeechHost, path: &str) -> io::Result<String> {
        let mut s = TcpStream::connect(addr(h))?;
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")?;
        let mut all = Vec::new();
        s.read_to_end(&mut all)?;
        Ok(String::from_utf8_lossy(&all).into_owned())
    }

    /// Threads to hold back, by the port of their host: the next connection a host accepts does
    /// not start to serve until the test sends on (or drops) the other end.
    static HOLDS: Mutex<Vec<(u16, Receiver<()>)>> = Mutex::new(Vec::new());

    pub(super) fn take_hold(port: u16) -> Option<Receiver<()>> {
        let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        let i = holds.iter().position(|(p, _)| *p == port)?;
        Some(holds.remove(i).1)
    }

    fn hold_next(h: &SpeechHost) -> Sender<()> {
        let (release, hold) = mpsc::channel();
        HOLDS.lock().unwrap().push((h.port(), hold));
        release
    }

    #[test]
    fn a_program_that_keeps_connecting_does_not_push_the_pages_out() {
        let (h, _rx) = host();
        // The page connects and sends its request, but its thread has not started to read it yet
        // (it is held back here, the way a busy machine may hold it).
        let release = hold_next(&h);
        let mut page = TcpStream::connect(addr(&h)).unwrap();
        write!(page, "GET /t/{}/speech HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", h.token).unwrap();
        // Meanwhile a program connects again and again and sends nothing: far more connections
        // than the limit, in bursts, each burst's threads already waiting for a request.
        let mut flood = Vec::new();
        for _ in 0..6 {
            for _ in 0..MAX_UNCHECKED_CONNECTIONS / 2 {
                flood.push(TcpStream::connect(addr(&h)).unwrap());
            }
            thread::sleep(Duration::from_millis(100));
        }
        // The server accepts in order: once this one is answered, it has taken in all the others.
        let probe = try_get(&h, "/").unwrap();
        assert!(probe.starts_with("HTTP/1.1 404"), "{probe}");
        release.send(()).unwrap();
        page.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut answer = Vec::new();
        let read = page.read_to_end(&mut answer);
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.starts_with("HTTP/1.1 200"), "the page's connection was let go: {read:?} {answer:?}");
        drop(flood);
    }

    #[test]
    fn an_open_page_socket_is_not_pushed_out_by_new_connections() {
        let (h, rx) = host();
        let mut ws = socket(&h, &format!("/t/{}/ws", h.token), &h.origin()).unwrap();
        assert!(matches!(next(&rx), Event::Request { req: Request::HostHello { .. }, .. }));
        let idle = silent_connections(&h, 2 * MAX_UNCHECKED_CONNECTIONS);
        ws.send(Message::text(json!({"type":"hello"}).to_string())).unwrap();
        assert!(matches!(next(&rx), Event::Request { req: Request::FromExtension { .. }, .. }));
        drop(idle);
    }

    #[test]
    fn a_dns_rebinding_host_header_is_refused() {
        let (h, rx) = host();
        let (head, _) = raw(&h, &format!("GET /t/{}/speech HTTP/1.1\r\nHost: evil.attacker.com\r\n\r\n", h.token));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }
}
