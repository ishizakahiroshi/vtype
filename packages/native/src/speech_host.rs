//! The daemon's own speech page server (standalone plan C3): a small HTTP and WebSocket server on
//! 127.0.0.1 that serves the speech page compiled in by build.rs (speech_assets.rs) to the Chrome
//! the daemon starts, and relays the page's WebSocket to `Core`: `HostHello`, then
//! `FromExtension` for every message, and `Reply::ToExtension` back.
//!
//! Safety (parent plan S6):
//! - it listens on 127.0.0.1 only, never on every interface;
//! - Chrome is launched at a single-use, short-lived `/b/<nonce>/…` address. The page is served
//!   there once, with a fresh in-memory session key embedded in the HTML; WebSocket and settings API
//!   requests must show that key. The key never goes into the URL, so browser history/session files
//!   only keep a nonce that has already been spent;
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
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use serde_json::Value;
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::{CloseFrame, Role};
use tungstenite::{Message, WebSocket};

use crate::about::AboutLink;
use crate::daemon::{Event, NEXT_CONN};
use crate::i18n::t;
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
/// The largest settings body accepted. The settings page always sends all of the settings, so
/// this has to hold every template there can be (`config::MAX_TEMPLATES` of
/// `config::MAX_TEMPLATE_CHARS`, 3.2 MB at four bytes a character) and the replacement table.
/// Only a page that showed its session key gets as far as sending a body.
const CONFIG_LIMIT: usize = 8 * 1024 * 1024;
/// How long a settings request waits for the daemon.
const CONFIG_WAIT: Duration = Duration::from_secs(2);

pub struct SpeechHost {
    port: u16,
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

    /// The speech page's logical address. `launch_url` turns it into the one-use address Chrome opens.
    pub fn page_url(&self) -> String {
        format!("{}/speech", self.origin())
    }
}

/// Listens on the first free port of `SPEECH_PORTS` and serves in the background.
pub fn start(tx: Sender<Event>) -> Result<SpeechHost> {
    start_on(&SPEECH_PORTS, tx)
}

fn start_on(ports: &[u16], tx: Sender<Event>) -> Result<SpeechHost> {
    let (listener, port) = bind(ports)?;
    let host = SpeechHost { port };
    let channel_key = new_token()?;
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
                    let (tx, origin, channel_key) = (tx.clone(), origin.clone(), channel_key.clone());
                    let active = active_conns.clone();
                    thread::spawn(move || {
                        #[cfg(test)]
                        if let Some(hold) = hold {
                            let _ = hold.recv();
                        }
                        if let Err(e) = serve(stream, entry, &active, port, &origin, &channel_key, tx) {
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
    respond_with_revision(stream, status, content_type, body, None)
}

fn respond_with_revision(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    revision: Option<u64>,
) -> io::Result<()> {
    let etag = revision.map(|n| format!("ETag: \"{n}\"\r\n")).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{etag}Cache-Control: no-store\r\n\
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
    let mut left = 2 * CONFIG_LIMIT;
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

struct LaunchNonce {
    name: String,
    origin: String,
    launch_id: u64,
    consented: bool,
    until: Instant,
}

/// Launch addresses handed out and not yet used. Each is bound to the page it was made for.
static LAUNCH_NONCES: Mutex<Vec<(String, LaunchNonce)>> = Mutex::new(Vec::new());

#[derive(Clone)]
struct PageSession {
    key: String,
    name: String,
    origin: String,
    launch_id: u64,
}

/// Pages served from a spent launch nonce. The key is embedded in the HTML response, not the URL.
static PAGE_SESSIONS: LazyLock<Mutex<HashMap<String, PageSession>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn query_has(query: Option<&str>, wanted: &str) -> bool {
    query.unwrap_or_default().split('&').any(|part| part == wanted)
}

/// The logical page (`speech` or `settings`) in an internal URL, and its query.
fn logical_page(url: &str) -> Option<(&'static str, Option<&str>, &str)> {
    for name in ["speech", "settings"] {
        let marker = format!("/{name}");
        if let Some(i) = url.find(&marker) {
            let rest = &url[i + marker.len()..];
            if rest.is_empty() {
                return Some((name, None, ""));
            }
            if let Some(hash) = rest.strip_prefix('#') {
                return Some((name, None, if hash.is_empty() { "" } else { rest }));
            }
            if let Some(query_hash) = rest.strip_prefix('?') {
                let (query, hash) = match query_hash.split_once('#') {
                    Some((q, _)) => (q, &rest[1 + q.len()..]),
                    None => (query_hash, ""),
                };
                return Some((name, Some(query), hash));
            }
        }
    }
    None
}

/// The address to give the browser's command line for a logical page URL: a single-use,
/// short-lived `/b/<nonce>/<page>` address. Anything else is returned unchanged.
pub fn launch_url(url: &str) -> String {
    launch_url_for(url, 0)
}

pub fn launch_url_for(url: &str, launch_id: u64) -> String {
    let Some((name, query, hash)) = logical_page(url) else { return url.to_string() };
    let Some((origin, _)) = url.split_once(&format!("/{name}")) else { return url.to_string() };
    let Ok(nonce) = new_token() else { return url.to_string() };
    let now = Instant::now();
    let consented = query.is_some_and(|q| q.split('&').any(|part| part == "consent=1"));
    let mut live = LAUNCH_NONCES.lock().unwrap_or_else(|e| e.into_inner());
    // Remember recently expired addresses just long enough to close a late app window.
    // They cannot be exchanged for a page session after the original deadline.
    live.retain(|(_, launch)| launch.until + LAUNCH_TTL > now);
    live.push((
        nonce.clone(),
        LaunchNonce { name: name.into(), origin: origin.into(), launch_id, consented, until: now + LAUNCH_TTL },
    ));
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    format!("{origin}/b/{nonce}/{name}{query}{hash}")
}

/// Take the address once. The caller checks the expiry before issuing a session.
fn take_launch_nonce(nonce: &str, name: &str, origin: &str) -> Option<LaunchNonce> {
    let mut live = LAUNCH_NONCES.lock().unwrap_or_else(|e| e.into_inner());
    let i = live.iter().position(|(n, launch)| n == nonce && launch.name == name && launch.origin == origin)?;
    let (_, launch) = live.swap_remove(i);
    Some(launch)
}

fn session(nonce: &str, origin: &str) -> Option<PageSession> {
    let sessions = PAGE_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    sessions.get(nonce).filter(|s| s.origin == origin).cloned()
}

fn bootstrap_html(name: &str, session_key: &str, channel_key: &str, consented: bool) -> Option<Vec<u8>> {
    let file = if name == "speech" { "speech.html" } else { "settings.html" };
    let (_, body) = asset(file)?;
    let html = String::from_utf8_lossy(body);
    #[cfg(target_os = "linux")]
    let is_wayland = crate::linux_setup::current_session() == crate::linux_setup::Session::Wayland;
    #[cfg(not(target_os = "linux"))]
    let is_wayland = false;
    let boot = serde_json::json!({
        "sessionKey": session_key,
        "settingsChannel": channel_key,
        "consented": consented,
        "isWayland": is_wayland,
    });
    let inject = format!("<script>window.__VTYPE_BOOTSTRAP__={boot};</script>");
    let html = match html.find("<script src=") {
        Some(i) => format!("{}{inject}{}", &html[..i], &html[i..]),
        None => html.replace("</body>", &format!("{inject}</body>")),
    };
    Some(html.into_bytes())
}

/// The owner uid of the socket at `local` that is connected to `remote`, in the text of
/// `/proc/net/tcp`.
#[cfg(any(target_os = "linux", test))]
fn tcp_owner_uid(table: &str, local: std::net::SocketAddr, remote: std::net::SocketAddr) -> Option<u32> {
    /// `0100007F:B86D`: the address as the kernel keeps it in memory (network byte order), and
    /// the port as a number.
    fn address(field: &str) -> Option<std::net::SocketAddr> {
        let (ip, port) = field.split_once(':')?;
        let ip = u32::from_str_radix(ip, 16).ok()?.to_ne_bytes();
        Some((Ipv4Addr::from(ip), u16::from_str_radix(port, 16).ok()?).into())
    }
    table.lines().skip(1).find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() > 7 && address(cols[1]) == Some(local) && address(cols[2]) == Some(remote) {
            cols[7].parse::<u32>().ok()
        } else {
            None
        }
    })
}

/// Linux exposes the owner uid of a TCP socket in `/proc/net/tcp`. That is not a general peer
/// credential mechanism, but it is enough to keep another Unix user from spending a launch nonce
/// they read from Chrome's command line. On other desktops this check is not available; the
/// single-use nonce and in-memory session key still apply there.
#[cfg(target_os = "linux")]
fn same_user_connection(stream: &TcpStream) -> bool {
    fn own_uid() -> Option<u32> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status.lines().find(|line| line.starts_with("Uid:"))?.split_whitespace().nth(1)?.parse().ok()
    }
    let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else { return false };
    let Ok(table) = std::fs::read_to_string("/proc/net/tcp") else { return false };
    // The client's end: a connection over loopback is listed twice, and the row that starts with
    // this server's address is the server's own socket, which always belongs to this user.
    match (tcp_owner_uid(&table, peer, local), own_uid()) {
        (Some(peer), Some(own)) => peer == own,
        // Fail closed for the sensitive loopback server when Linux cannot say who connected.
        _ => false,
    }
}

#[cfg(not(target_os = "linux"))]
fn same_user_connection(_stream: &TcpStream) -> bool {
    true
}

fn serve(
    mut stream: TcpStream,
    unchecked: UncheckedEntry,
    active: &Arc<AtomicUsize>,
    port: u16,
    origin: &str,
    channel_key: &str,
    tx: Sender<Event>,
) -> io::Result<()> {
    if !same_user_connection(&stream) {
        return refuse(&mut stream, "403 Forbidden", b"forbidden");
    }
    unchecked.waiting();
    let Some(head) = read_head(&mut stream, Instant::now() + HEAD_TIMEOUT)? else { return Ok(()) };
    let host_hdr = head.headers.get("host").map(String::as_str);
    if !valid_host(host_hdr, port) {
        return refuse(&mut stream, "403 Forbidden", b"forbidden");
    }
    let Some(rest) = head.path.strip_prefix("/b/") else { return not_found(&mut stream) };
    let Some((nonce, name)) = rest.split_once('/') else { return not_found(&mut stream) };
    if name.contains("..") {
        return not_found(&mut stream);
    }

    // The launch nonce is spent only by the page it was made for. The answer is the page itself,
    // served at the launch address rather than a redirect: browser history then contains only a
    // nonce that cannot be used again, while the session key stays in the page's memory.
    if (name == "speech" || name == "settings") && head.method == "GET" {
        let Some(launch) = take_launch_nonce(nonce, name, origin) else {
            // Usually the window reloaded by its user: the settings, or the first-run window.
            let text = if name == "settings" { t("native_pageOpensOnce") } else { t("native_speechPageOpensOnce") };
            return respond(&mut stream, "404 Not Found", "text/plain; charset=utf-8", text.as_bytes());
        };
        if launch.until <= Instant::now() {
            if name == "speech" {
                return respond(
                    &mut stream,
                    "410 Gone",
                    "text/html; charset=utf-8",
                    b"<!doctype html><script>window.close()</script>",
                );
            }
            return not_found(&mut stream);
        }
        let Ok(key) = new_token() else { return unavailable(&mut stream) };
        let Some(body) = bootstrap_html(name, &key, channel_key, launch.consented) else {
            return not_found(&mut stream);
        };
        drop(unchecked);
        let Some(_place) = take_place(active) else { return unavailable(&mut stream) };
        PAGE_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(
            nonce.to_string(),
            PageSession { key, name: name.into(), origin: origin.into(), launch_id: launch.launch_id },
        );
        let result = respond(&mut stream, "200 OK", "text/html; charset=utf-8", &body);
        if result.is_err() {
            PAGE_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(nonce);
        }
        return result;
    }

    // Everything below belongs to a page already served at this nonce. The nonce in the URL is not
    // a credential after the first GET: sensitive endpoints need the session key embedded in that
    // page; static assets are public but are not served without a live page session.
    let Some(page) = session(nonce, origin) else { return not_found(&mut stream) };
    drop(unchecked);
    let Some(_place) = take_place(active) else {
        tracing::warn!("speech page connection refused: max connections reached");
        return unavailable(&mut stream);
    };
    if name == "ws" {
        if page.name != "speech" || !query_has(head.query.as_deref(), &format!("session={}", page.key)) {
            return respond(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"forbidden");
        }
        let nonce = nonce.to_owned();
        return serve_socket(stream, head, origin, tx, page.launch_id, &nonce);
    }
    if name.starts_with("api/") {
        if page.name != "settings" || head.headers.get("x-vtype-session") != Some(&page.key) {
            return respond(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"forbidden");
        }
        if name == "api/config" {
            return serve_config(stream, head, origin, tx);
        }
        if name == "api/open" {
            return serve_open(stream, head, origin, tx);
        }
        if name == "api/autostart" {
            return serve_autostart(stream, head, origin, tx);
        }
        if name == "api/about" && head.method == "GET" {
            let body = serde_json::to_vec(&serde_json::json!({ "version": env!("CARGO_PKG_VERSION") }))
                .map_err(io::Error::other)?;
            return respond(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        return not_found(&mut stream);
    }
    if head.method != "GET" || name == "speech" || name == "settings" {
        return not_found(&mut stream);
    }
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

/// The settings page replaces the whole configuration, conditional on the revision it read.
/// Only the daemon can compare that revision and apply the change in a single operation.
fn serve_config(mut stream: TcpStream, head: Head, origin: &str, tx: Sender<Event>) -> io::Result<()> {
    let req = match head.method.as_str() {
        "GET" => Request::GetConfig,
        "POST" => {
            let Some(body) = page_post_body(&mut stream, &head, origin)? else { return Ok(()) };
            let Some(tag) = head.headers.get("if-match") else {
                return respond(
                    &mut stream,
                    "428 Precondition Required",
                    "text/plain; charset=utf-8",
                    b"read settings first",
                );
            };
            let Some(revision) =
                tag.strip_prefix('"').and_then(|s| s.strip_suffix('"')).and_then(|n| n.parse::<u64>().ok())
            else {
                return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad revision");
            };
            match crate::config::settings_update(&body) {
                Some(config) => Request::SetConfig { config, if_match: Some(revision) },
                None => return respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad config"),
            }
        }
        _ => return not_found(&mut stream),
    };
    match ask(&tx, req) {
        Some(Reply::Config { config, revision }) => {
            let body = serde_json::to_vec(&config).map_err(io::Error::other)?;
            respond_with_revision(&mut stream, "200 OK", "application/json; charset=utf-8", &body, Some(revision))
        }
        Some(Reply::Error { code, .. }) if code == "config_changed" => {
            respond(&mut stream, "412 Precondition Failed", "text/plain; charset=utf-8", b"settings changed")
        }
        Some(Reply::Error { code, .. }) if code == "config_save_failed" => {
            respond(&mut stream, "500 Internal Server Error", "text/plain; charset=utf-8", b"could not save settings")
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

fn serve_socket(
    mut stream: TcpStream,
    head: Head,
    origin: &str,
    tx: Sender<Event>,
    launch_id: u64,
    nonce: &str,
) -> io::Result<()> {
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
    relay(&mut ws, origin, tx, launch_id, nonce);
    Ok(())
}

/// One page connection: `HostHello` first,
/// then the page's messages in and `ToExtension` replies out, until either side goes away.
fn relay(ws: &mut WebSocket<TcpStream>, origin: &str, tx: Sender<Event>, launch_id: u64, nonce: &str) {
    let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let (out_tx, out_rx) = mpsc::channel::<Reply>();
    let hello = Request::HostHello { origin: origin.to_string(), launch_id };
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
                    Ok(Reply::Error { code, .. }) if code == "page_superseded" => {
                        // Private close code shared with speech.ts: the window must not reconnect.
                        PAGE_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(nonce);
                        let _ = ws.close(Some(CloseFrame { code: 4001.into(), reason: "superseded".into() }));
                        break 'relay;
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

    /// Serves a page through the launch flow as Chrome uses it. Returns (nonce, session key, HTML).
    fn bootstrapped(h: &SpeechHost, page: &str) -> (String, String, String) {
        bootstrapped_for(h, page, 0)
    }

    fn bootstrapped_for(h: &SpeechHost, page: &str, launch_id: u64) -> (String, String, String) {
        let logical = if page == "speech" { h.page_url() } else { format!("{}/{page}", h.origin()) };
        let launch = launch_url_for(&logical, launch_id);
        let path = launch.strip_prefix(&h.origin()).unwrap().to_string();
        let nonce = path.strip_prefix("/b/").and_then(|r| r.split('/').next()).unwrap().to_string();
        let (head, body) = get(h, &path);
        assert!(head.starts_with("HTTP/1.1 200"), "{page}: {head}");
        let html = String::from_utf8(body).unwrap();
        let start = html.find("window.__VTYPE_BOOTSTRAP__=").expect("bootstrap") + "window.__VTYPE_BOOTSTRAP__=".len();
        let end = html[start..].find(";</script>").map(|i| start + i).unwrap();
        let boot: Value = serde_json::from_str(&html[start..end]).unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(boot["isWayland"], crate::linux_setup::current_session() == crate::linux_setup::Session::Wayland);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(boot["isWayland"], false);
        (nonce, boot["sessionKey"].as_str().unwrap().to_string(), html)
    }

    fn ws_path(nonce: &str, key: &str) -> String {
        format!("/b/{nonce}/ws?session={key}")
    }

    fn api_path(nonce: &str, name: &str) -> String {
        format!("/b/{nonce}/api/{name}")
    }

    fn get_auth(h: &SpeechHost, path: &str, key: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(addr(h)).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Vtype-Session: {key}\r\n\r\n").unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&all[..end]).into_owned(), all[end + 4..].to_vec())
    }

    #[test]
    fn the_owner_of_a_connection_is_the_one_at_the_clients_end() {
        // A daemon of uid 1000 on 127.0.0.1:47213 and a client of uid 1001 on port 54321. Both
        // ends of a loopback connection are in the table; the listening socket is as well.
        let table = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:B86D 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 101 1 0 100 0 0 10 0
   1: 0100007F:B86D 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 102 1 0 20 4 30 10 -1
   2: 0200007F:D431 0100007F:B86D 01 00000000:00000000 00:00000000 00000000  1000        0 104 1 0 20 4 30 10 -1
   3: 0100007F:D431 0100007F:B86D 01 00000000:00000000 00:00000000 00000000  1001        0 103 1 0 20 4 30 10 -1
";
        let server = SocketAddr::from((Ipv4Addr::LOCALHOST, 47213));
        let client = SocketAddr::from((Ipv4Addr::LOCALHOST, 54321));
        assert_eq!(tcp_owner_uid(table, client, server), Some(1001));
        assert_eq!(tcp_owner_uid(table, server, client), Some(1000));
        assert_eq!(tcp_owner_uid(table, SocketAddr::from((Ipv4Addr::LOCALHOST, 54322)), server), None);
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
    fn serves_the_page_once_at_a_launch_address_with_an_in_memory_session_key() {
        let (h, _rx) = host();
        let (nonce, key, html) = bootstrapped(&h, "speech");
        assert_eq!(key.len(), 32);
        assert!(html.contains("speech.js"));
        assert!(html.contains("__VTYPE_BOOTSTRAP__"));
        assert!(!html.contains(&nonce), "the page does not depend on the spent nonce");
        let (head, body) = get(&h, &format!("/b/{nonce}/dict/base.dat.gz?x=1"));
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
            format!("/b/{wrong}/../x"),
            format!("/b/{wrong}/nothing.js"),
        ] {
            let (head, body) = get(&h, &path);
            assert!(head.starts_with("HTTP/1.1 404"), "{path}: {head}");
            assert_eq!(body, b"not found", "{path}");
        }
    }

    #[test]
    fn a_reloaded_settings_page_says_how_to_open_the_settings_again() {
        let (h, _rx) = host();
        let (nonce, _key, _) = bootstrapped(&h, "settings");
        let (head, spent) = get(&h, &format!("/b/{nonce}/settings"));
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        assert_eq!(String::from_utf8(spent.clone()).unwrap(), t("native_pageOpensOnce"));
        assert_ne!(t("native_pageOpensOnce"), "native_pageOpensOnce");
        // An address that never was one gets the same answer: it does not tell the two apart.
        let (head, never) = get(&h, &format!("/b/{}/settings", "0".repeat(32)));
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        assert_eq!(never, spent);
    }

    #[test]
    fn a_reloaded_first_run_page_says_how_to_get_it_again() {
        let (h, _rx) = host();
        let (nonce, _key, _) = bootstrapped(&h, "speech");
        let (head, spent) = get(&h, &format!("/b/{nonce}/speech"));
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        // The settings have no consent button, so their way back would lead nowhere.
        assert_ne!(String::from_utf8(spent.clone()).unwrap(), t("native_pageOpensOnce"));
        assert_eq!(String::from_utf8(spent.clone()).unwrap(), t("native_speechPageOpensOnce"));
        assert_ne!(t("native_speechPageOpensOnce"), "native_speechPageOpensOnce");
        let (head, never) = get(&h, &format!("/b/{}/speech", "0".repeat(32)));
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        assert_eq!(never, spent);
    }

    #[test]
    fn a_launch_address_works_once_and_does_not_redirect_to_a_live_token() {
        let (h, _rx) = host();
        let page = format!("{}?consent=1", h.page_url());
        let launch = launch_url(&page);
        assert!(launch.contains("/b/"), "{launch}");
        let path = launch.strip_prefix(&h.origin()).unwrap();
        let (head, body) = get(&h, path);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("\"consented\":true"), "{html}");
        let key_start = html.find("\"sessionKey\":\"").map(|i| i + 15).unwrap();
        let key = &html[key_start..key_start + 32];
        assert!(!launch.contains(key), "the session key is not in the URL");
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
    fn an_expired_speech_window_closes_without_a_new_session() {
        let (h, _) = host();
        let address = launch_url_for(&h.page_url(), 1);
        let path = address.strip_prefix(&h.origin()).unwrap();
        let nonce = path.strip_prefix("/b/").unwrap().split('/').next().unwrap();
        {
            let mut live = LAUNCH_NONCES.lock().unwrap();
            live.iter_mut().find(|(n, _)| n == nonce).unwrap().1.until = Instant::now();
        }
        let (head, body) = get(&h, path);
        assert!(head.starts_with("HTTP/1.1 410"));
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains("window.close()") && !html.contains("sessionKey"));
        assert!(session(nonce, &h.origin()).is_none());
    }

    #[test]
    fn a_superseded_speech_socket_is_closed_without_retry() {
        let (h, rx) = host();
        let (nonce, key, _) = bootstrapped_for(&h, "speech", 7);
        let mut ws = socket(&h, &ws_path(&nonce, &key), &h.origin()).unwrap();
        let Event::Request { req: Request::HostHello { launch_id: 7, .. }, out, .. } = next(&rx) else {
            panic!("expected the native launch id");
        };
        out.send(Reply::error("page_superseded", "superseded")).unwrap();
        let Message::Close(Some(frame)) = ws.read().unwrap() else { panic!("expected close frame") };
        assert_eq!(u16::from(frame.code), 4001);
        assert!(session(&nonce, &h.origin()).is_none());
    }

    #[test]
    fn the_page_socket_relays_both_ways() {
        let (h, rx) = host();
        let (nonce, key, _) = bootstrapped(&h, "speech");
        let mut ws = socket(&h, &ws_path(&nonce, &key), &h.origin()).unwrap();
        let (conn, out) = match next(&rx) {
            Event::Request { conn, req: Request::HostHello { origin, .. }, out } => {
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
                    // A normal disconnect keeps the current page's reconnect path.
                    assert!(session(&nonce, &h.origin()).is_some());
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
                        Request::SetConfig { config, if_match } => {
                            if if_match != Some(set.len() as u64) {
                                let _ = out.send(Reply::error("config_changed", "settings changed"));
                                continue;
                            }
                            set.push(config.clone());
                            current = config;
                        }
                        _ => continue,
                    }
                    let _ = out.send(Reply::Config { config: current.clone(), revision: set.len() as u64 });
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

    fn post_to(h: &SpeechHost, path: &str, origin: &str, content_type: &str, body: &str) -> (String, Vec<u8>) {
        post_key(h, path, origin, content_type, body, None)
    }

    fn post_key(
        h: &SpeechHost,
        path: &str,
        origin: &str,
        content_type: &str,
        body: &str,
        key: Option<&str>,
    ) -> (String, Vec<u8>) {
        let auth = key.map(|k| format!("X-Vtype-Session: {k}\r\n")).unwrap_or_default();
        raw(
            h,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\n{auth}\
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
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let path = api_path(&nonce, "config");
        let (head, body) = get_auth(&h, &path, &key);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("application/json"));
        let revision = head.lines().find_map(|line| line.strip_prefix("ETag: ")).unwrap();
        assert_eq!(revision, "\"0\"");
        let got: crate::config::NativeConfig = serde_json::from_slice(&body).unwrap();
        assert_eq!(got, crate::config::NativeConfig::default());

        let change = crate::config::NativeConfig { hotkey: Some("Ctrl+Alt+V".into()), ..Default::default() };
        let data = serde_json::to_string(&change).unwrap();
        let (missing, _) = post_key(&h, &path, &h.origin(), "application/json", &data, Some(&key));
        assert!(missing.starts_with("HTTP/1.1 428"));
        let (head, body) = post_config(&h, &path, &key, revision, &data);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("ETag: \"1\""));
        let (stale, _) = post_config(&h, &path, &key, revision, &data);
        assert!(stale.starts_with("HTTP/1.1 412"));
        let applied: crate::config::NativeConfig = serde_json::from_slice(&body).unwrap();
        assert_eq!(applied.hotkey.as_deref(), Some("Ctrl+Alt+V"));
        assert_eq!(core.join().unwrap(), vec![change]);
    }

    fn post_config(h: &SpeechHost, path: &str, key: &str, revision: &str, body: &str) -> (String, Vec<u8>) {
        raw(
            h,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {}\r\nX-Vtype-Session: {key}\r\n\
             If-Match: {revision}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                h.origin(),
                body.len()
            ),
        )
    }

    #[test]
    fn a_failed_settings_write_is_not_reported_as_saved() {
        let (h, rx) = host();
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let answer = thread::spawn(move || {
            let Event::Request { req: Request::SetConfig { if_match: Some(2), .. }, out, .. } = next(&rx) else {
                panic!("expected a conditional save");
            };
            out.send(Reply::error("config_save_failed", "internal file error")).unwrap();
        });
        let json = serde_json::to_string(&crate::config::NativeConfig::default()).unwrap();
        let (head, body) = post_config(&h, &api_path(&nonce, "config"), &key, "\"2\"", &json);
        answer.join().unwrap();
        assert!(head.starts_with("HTTP/1.1 500"));
        assert!(!String::from_utf8_lossy(&body).contains("internal file error"));
    }

    #[test]
    fn settings_reject_lossy_edits_before_they_reach_the_daemon() {
        use crate::config::{MAX_REPLACEMENT_RULES, MAX_TEMPLATES, MAX_TEMPLATE_CHARS};
        let (h, rx) = host();
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let path = api_path(&nonce, "config");
        let templates: Vec<_> = (0..=MAX_TEMPLATES).map(|i| i.to_string()).collect();
        let rules: Vec<_> = (0..=MAX_REPLACEMENT_RULES).map(|i| json!({"from":i.to_string(),"to":""})).collect();
        for change in [
            json!({"templates":["one", "one"]}),
            json!({"templates":["🎤".repeat(MAX_TEMPLATE_CHARS + 1)]}),
            json!({"templates":templates}),
            json!({"replacements":[{"from":"A","to":"one"},{"from":"a","to":"two"}]}),
            json!({"replacements":[{"from":"A"}]}),
            json!({"replacements":rules}),
        ] {
            let (head, _) = post_config(&h, &path, &key, "\"0\"", &change.to_string());
            assert!(head.starts_with("HTTP/1.1 400"), "{head}");
        }
        assert!(rx.try_iter().next().is_none());
    }

    #[test]
    fn settings_with_as_many_and_as_long_templates_as_allowed_are_saved() {
        use crate::config::{NativeConfig, MAX_TEMPLATES, MAX_TEMPLATE_CHARS};
        let (tx, rx) = mpsc::channel();
        let h = start_on(&[0], tx).unwrap();
        let core = settings_core(rx);
        let (nonce, key, _) = bootstrapped(&h, "settings");
        // Four bytes a character in UTF-8, the most there is; each template is a different one.
        let templates: Vec<String> =
            (0..MAX_TEMPLATES).map(|i| format!("{i:03}{}", "🎤".repeat(MAX_TEMPLATE_CHARS - 3))).collect();
        let full = NativeConfig { templates, ..Default::default() };
        let body = serde_json::to_string(&full).unwrap();
        let path = api_path(&nonce, "config");
        let (head, _) = post_config(&h, &path, &key, "\"0\"", &body);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(core.join().unwrap(), vec![full]);
    }

    #[test]
    fn a_change_from_elsewhere_or_not_json_or_too_big_is_refused() {
        let (h, rx) = host();
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let path = api_path(&nonce, "config");
        let json = serde_json::to_string(&crate::config::NativeConfig::default()).unwrap();
        let (head, _) = post_key(&h, &path, "https://example.com", "application/json", &json, Some(&key));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, _) = post_key(&h, &path, &h.origin(), "text/plain", &json, Some(&key));
        assert!(head.starts_with("HTTP/1.1 415"), "{head}");
        let big = format!("{{\"hotkey\":\"{}\"}}", "x".repeat(CONFIG_LIMIT));
        let (head, _) = post_key(&h, &path, &h.origin(), "application/json", &big, Some(&key));
        assert!(head.starts_with("HTTP/1.1 413"), "{head}");
        let wrong = "0".repeat(32);
        let (head, _) = post_key(&h, &path, &h.origin(), "application/json", &json, Some(&wrong));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, _) = post_to(&h, &api_path(&wrong, "config"), &h.origin(), "application/json", &json);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        // None of them reached the daemon.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn the_settings_page_reads_the_version() {
        let (h, _rx) = host();
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let (head, body) = get_auth(&h, &api_path(&nonce, "about"), &key);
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
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let path = api_path(&nonce, "open");
        let (head, _) = post_key(&h, &path, &h.origin(), "application/json", r#"{"link":"source"}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 204"), "{head}");
        // A URL is not a link name; a foreign page may not ask.
        let (head, _) =
            post_key(&h, &path, &h.origin(), "application/json", r#"{"link":"https://example.com"}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 400"), "{head}");
        let (head, _) =
            post_key(&h, &path, "https://example.com", "application/json", r#"{"link":"source"}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, _) = get_auth(&h, &path, &key);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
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
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let path = api_path(&nonce, "autostart");
        let (head, body) = get_auth(&h, &path, &key);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled": false, "canChange": true}));
        let (head, body) = post_key(&h, &path, &h.origin(), "application/json", r#"{"enabled":true}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled": true, "canChange": true}));
        let (head, _) = post_key(&h, &path, &h.origin(), "application/json", r#"{"enabled":false}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 503"), "{head}");
        // Not a switch, or not from the settings page: the daemon is not asked.
        let (head, _) = post_key(&h, &path, &h.origin(), "application/json", r#"{"enabled":"yes"}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 400"), "{head}");
        let (head, _) =
            post_key(&h, &path, "https://example.com", "application/json", r#"{"enabled":true}"#, Some(&key));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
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
        let (nonce, key, _) = bootstrapped(&h, "speech");
        let err = socket(&h, &ws_path(&nonce, &key), "https://example.com").unwrap_err();
        assert!(matches!(err, tungstenite::Error::Http(ref r) if r.status() == 403), "{err:?}");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn a_wrong_session_socket_is_refused() {
        let (h, rx) = host();
        let (nonce, _key, _) = bootstrapped(&h, "speech");
        let err = socket(&h, &ws_path(&nonce, "0".repeat(32).as_str()), &h.origin()).unwrap_err();
        assert!(matches!(err, tungstenite::Error::Http(ref r) if r.status() == 403), "{err:?}");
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
        let (nonce, key, _) = bootstrapped(&h, "settings");
        let mut s = TcpStream::connect(addr(&h)).unwrap();
        write!(
            s,
            "POST /b/{}/api/config HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {}\r\nX-Vtype-Session: {}\r\n\
             Content-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{",
            nonce,
            h.origin(),
            key
        )
        .unwrap();
        let held = trickle_until_dropped(s, Duration::from_secs(1), HEAD_TIMEOUT + Duration::from_secs(4));
        assert!(held.is_some_and(|d| d < HEAD_TIMEOUT + Duration::from_secs(3)), "{held:?}");
    }

    #[test]
    fn the_rest_of_a_refused_request_is_not_waited_for_byte_by_byte() {
        let (h, _rx) = host();
        let mut s = TcpStream::connect(addr(&h)).unwrap();
        write!(
            s,
            "POST /b/{}/api/config HTTP/1.1\r\nHost: example.com\r\nContent-Length: 100000\r\n\r\n",
            "0".repeat(32)
        )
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
        let (nonce, key, _) = bootstrapped(&h, "speech");
        let idle_too = silent_connections(&h, MAX_UNCHECKED_CONNECTIONS);
        let ws = socket(&h, &ws_path(&nonce, &key), &h.origin());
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
        let launch = launch_url(&h.page_url());
        let page_path = launch.strip_prefix(&h.origin()).unwrap().to_string();
        let mut page = TcpStream::connect(addr(&h)).unwrap();
        write!(page, "GET {page_path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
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
        let (nonce, key, _) = bootstrapped(&h, "speech");
        let mut ws = socket(&h, &ws_path(&nonce, &key), &h.origin()).unwrap();
        assert!(matches!(next(&rx), Event::Request { req: Request::HostHello { .. }, .. }));
        let idle = silent_connections(&h, 2 * MAX_UNCHECKED_CONNECTIONS);
        ws.send(Message::text(json!({"type":"hello"}).to_string())).unwrap();
        assert!(matches!(next(&rx), Event::Request { req: Request::FromExtension { .. }, .. }));
        drop(idle);
    }

    #[test]
    fn a_dns_rebinding_host_header_is_refused() {
        let (h, rx) = host();
        let launch = launch_url(&h.page_url());
        let path = launch.strip_prefix(&h.origin()).unwrap();
        let (head, _) = raw(&h, &format!("GET {path} HTTP/1.1\r\nHost: evil.attacker.com\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }
}
