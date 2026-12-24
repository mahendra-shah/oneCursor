//! Another computer's screen through its browser: this PC serves a small page over the
//! local network, the page captures the screen (after its user agrees) and sends it back.
//! Nothing is installed there and nothing goes to the internet.
//!
//! Browsers allow screen capture only on `https` pages. The certificate is made on this
//! PC, so the browser warns once; the address carries a secret only the user sees.

use super::{Feed, State, video};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PAGE: &str = include_str!("page.html");
const PORTS: std::ops::Range<u16> = 47110..47120;
/// The largest piece accepted: a full picture in JPEG is far below it.
const MAX: usize = 24 << 20;
/// Connections served at once (a browser opens a handful).
const MAX_CONNECTIONS: u32 = 32;

// What a piece from the page is.
// 0: a sign of life, nothing more.
const KEY: u8 = 1;
const DELTA: u8 = 2;
const JPEG: u8 = 3;
const BYE: u8 = 10;

struct Piece {
    kind: u8,
    data: Vec<u8>,
}

/// One device's place on the server: its address and what arrives there.
pub struct Session {
    feed: Arc<Feed>,
    /// Whose screen it is, for the page.
    name: String,
    /// Counts the shares started; pieces of an earlier one are refused.
    epoch: AtomicU64,
    tx: Mutex<Option<SyncSender<Piece>>>,
    want_key: Arc<AtomicBool>,
    want_jpeg: Arc<AtomicBool>,
}

impl Session {
    fn start(self: &Arc<Self>) -> u64 {
        let n = self.epoch.fetch_add(1, SeqCst) + 1;
        let (tx, rx) = sync_channel(0);
        if let Ok(mut t) = self.tx.lock() {
            *t = Some(tx);
        }
        self.want_key.store(false, SeqCst);
        self.feed.state(State::Connecting);
        let me = self.clone();
        let _ = std::thread::Builder::new().name("oneCursor screen decoder".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
            }
            me.decode(&rx);
            if me.epoch.load(SeqCst) == n {
                me.feed.state(State::Ended);
            }
        });
        n
    }

    /// Hand a piece to the decoder, waiting until it has done the one before: the answer
    /// tells the page that it may send more, so pictures never pile up on the way. What the page should know
    /// comes back; `None`: this share is over.
    fn put(&self, epoch: u64, kind: u8, data: Vec<u8>) -> Option<String> {
        if self.epoch.load(SeqCst) != epoch || self.feed.closed() {
            return None;
        }
        let tx = self.tx.lock().ok()?.clone()?;
        tx.send(Piece { kind, data }).ok()?;
        Some(self.wishes())
    }

    fn wishes(&self) -> String {
        format!("{{\"key\":{},\"jpeg\":{}}}", self.want_key.swap(false, SeqCst), self.want_jpeg.load(SeqCst))
    }

    fn end(&self, epoch: u64) {
        if self.epoch.load(SeqCst) == epoch
            && let Ok(mut t) = self.tx.lock()
        {
            t.take();
        }
    }

    fn decode(&self, rx: &Receiver<Piece>) {
        let mut h264: Option<video::H264> = None;
        let mut fails = 0;
        loop {
            // The page sends a sign of life every two seconds, whatever its screen does.
            let p = match rx.recv_timeout(Duration::from_secs(12)) {
                Ok(p) => p,
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
            };
            if self.feed.closed() {
                return;
            }
            let mut spare = self.feed.spare();
            let got = match p.kind {
                BYE => return,
                JPEG => video::jpeg(&p.data, &mut spare).map(Some),
                KEY | DELTA => {
                    if p.kind == KEY && h264.is_none() {
                        match video::H264::new() {
                            Ok(d) => h264 = Some(d),
                            Err(e) => {
                                // Windows without its video decoder: pictures instead.
                                self.feed.log(format!("no H.264 decoder on this PC ({e}): asking for JPEG pictures"));
                                self.want_jpeg.store(true, SeqCst);
                            }
                        }
                    }
                    match &mut h264 {
                        Some(d) => d.decode(&p.data, &mut spare),
                        None => {
                            self.want_key.store(true, SeqCst);
                            Ok(None)
                        }
                    }
                }
                _ => Ok(None),
            };
            match got {
                Ok(Some(f)) => {
                    fails = 0;
                    self.feed.frame(f);
                }
                Ok(None) => self.feed.give_back(spare),
                Err(e) => {
                    // A broken piece: start over from a whole picture.
                    fails += 1;
                    if fails == 1 || fails == 20 {
                        self.feed.log(format!("a piece of video could not be decoded: {e}"));
                    }
                    if fails >= 20 {
                        self.want_jpeg.store(true, SeqCst);
                    }
                    h264 = None;
                    self.want_key.store(true, SeqCst);
                }
            }
        }
    }
}

type Sessions = Arc<Mutex<HashMap<String, Arc<Session>>>>;

/// The page's server. Runs only while a viewer window waits for or shows a browser.
pub struct Server {
    sessions: Sessions,
    stop: Arc<AtomicBool>,
    port: u16,
    secret: [u8; 32],
}

impl Server {
    /// `dir`: where this PC's certificate and secret are kept.
    pub fn start(dir: &Path) -> Result<Server, String> {
        let id = Identity::load(dir)?;
        let tls = Arc::new(id.config()?);
        let host = if crate::system::dry() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let (l, port) = PORTS.chain([0]).find_map(|p| TcpListener::bind((host, p)).ok()).and_then(|l| l.local_addr().ok().map(|a| (l, a.port()))).ok_or("no free network port")?;
        let (sessions, stop): (Sessions, _) = (Default::default(), Arc::new(AtomicBool::new(false)));
        let (s, halt) = (sessions.clone(), stop.clone());
        std::thread::Builder::new()
            .name("oneCursor screen page".into())
            .spawn(move || {
                let live = Arc::new(AtomicU32::new(0));
                for c in l.incoming() {
                    if halt.load(SeqCst) {
                        break;
                    }
                    let Ok(c) = c else {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    if live.fetch_add(1, SeqCst) >= MAX_CONNECTIONS {
                        live.fetch_sub(1, SeqCst);
                        continue;
                    }
                    let (tls, s, n) = (tls.clone(), s.clone(), live.clone());
                    let ok = std::thread::Builder::new().name("oneCursor screen link".into()).spawn(move || {
                        let _ = serve(c, tls, &s);
                        n.fetch_sub(1, SeqCst);
                    });
                    if ok.is_err() {
                        live.fetch_sub(1, SeqCst);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Server { sessions, stop, port, secret: id.secret })
    }

    /// Wait for `peer`'s screen; the addresses that lead to it, best first.
    pub fn expect(&self, peer: &str, name: &str, feed: Arc<Feed>) -> Vec<String> {
        let code = code(&self.secret, peer);
        let s = Session { feed, name: name.into(), epoch: AtomicU64::new(0), tx: Mutex::new(None), want_key: Default::default(), want_jpeg: Default::default() };
        if let Ok(mut m) = self.sessions.lock() {
            m.insert(code, Arc::new(s));
        }
        self.urls(peer)
    }

    /// The addresses that lead to `peer`'s page now, best first.
    pub fn urls(&self, peer: &str) -> Vec<String> {
        let code = code(&self.secret, peer);
        addresses().into_iter().map(|ip| format!("https://{ip}:{}/{code}", self.port)).collect()
    }

    pub fn forget(&self, peer: &str) {
        let s = self.sessions.lock().ok().and_then(|mut m| m.remove(&code(&self.secret, peer)));
        if let Some(s) = s {
            s.epoch.fetch_add(1, SeqCst);
            if let Ok(mut t) = s.tx.lock() {
                t.take();
            }
        }
    }

    pub fn idle(&self) -> bool {
        self.sessions.lock().map_or(true, |m| m.is_empty())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        // Wake the listener, so that it sees it.
        let _ = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, self.port).into(), Duration::from_millis(300));
    }
}

/// This PC's addresses on the local network: the one used to reach others first.
fn addresses() -> Vec<Ipv4Addr> {
    if crate::system::dry() {
        return vec![Ipv4Addr::LOCALHOST];
    }
    // Asks Windows for the way there; nothing is sent.
    let route = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr())).ok();
    let mut v: Vec<Ipv4Addr> = route.into_iter().map(|a| a.ip()).chain((std::env::var("COMPUTERNAME").unwrap_or_default().as_str(), 0).to_socket_addrs().into_iter().flatten().map(|a| a.ip()))
        .filter_map(|a| if let IpAddr::V4(a) = a { Some(a) } else { None })
        .filter(|a| !a.is_loopback() && !a.is_unspecified() && !a.is_link_local())
        .collect();
    let mut seen = Vec::new();
    v.retain(|a| !seen.contains(a) && { seen.push(*a); true });
    // Home and office networks before anything else (a VPN may own the way out).
    v.sort_by_key(|a| !a.is_private());
    v
}

/// The secret part of a device's address: eight letters and digits that are hard to
/// mistake for one another, always the same for one device on one PC.
fn code(secret: &[u8; 32], peer: &str) -> String {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    ring::hmac::sign(&k, peer.as_bytes()).as_ref()[..8].iter().map(|b| LETTERS[(*b & 31) as usize] as char).collect()
}

// ------------------------------------------------------------ this PC's certificate

struct Identity {
    secret: [u8; 32],
    cert: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    fn load(dir: &Path) -> Result<Identity, String> {
        let file = dir.join("screen.key");
        if let Some(i) = std::fs::read(&file).ok().and_then(|b| seal(&b, false)).and_then(|b| Identity::unpack(&b)) {
            return Ok(i);
        }
        let err = |e: rcgen::Error| e.to_string();
        let key = rcgen::KeyPair::generate().map_err(err)?;
        let mut p = rcgen::CertificateParams::new(vec!["onecursor.local".to_string()]).map_err(err)?;
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name.push(rcgen::DnType::CommonName, format!("{} (made on this PC)", crate::gfx::APP_NAME));
        p.not_before = rcgen::date_time_ymd(2025, 1, 1);
        p.not_after = rcgen::date_time_ymd(2045, 1, 1);
        let cert = p.self_signed(&key).map_err(err)?;
        let mut secret = [0; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut secret).map_err(|_| "no random numbers")?;
        let i = Identity { secret, cert: cert.der().to_vec(), key: key.serialize_der() };
        // Only this Windows user can read it back. If it can't be kept, the address is
        // simply another one next time.
        if let Some(b) = seal(&i.pack(), true) {
            let _ = std::fs::write(&file, b);
        }
        Ok(i)
    }

    fn pack(&self) -> Vec<u8> {
        let mut v = self.secret.to_vec();
        v.extend((self.cert.len() as u32).to_le_bytes());
        v.extend(&self.cert);
        v.extend(&self.key);
        v
    }

    fn unpack(b: &[u8]) -> Option<Identity> {
        let (secret, rest) = b.split_first_chunk::<32>()?;
        let (n, rest) = rest.split_first_chunk::<4>()?;
        let (cert, key) = rest.split_at_checked(u32::from_le_bytes(*n) as usize)?;
        (!cert.is_empty() && !key.is_empty()).then(|| Identity { secret: *secret, cert: cert.into(), key: key.into() })
    }

    // Fine without post-quantum key exchange: the picture is worth nothing in twenty years.
    #[allow(deprecated)]
    fn config(&self) -> Result<rustls::ServerConfig, String> {
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(self.key.clone().into());
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![self.cert.clone().into()], key)
            .map_err(|e| e.to_string())
    }
}

/// Encrypt (or decrypt) for this Windows user.
fn seal(data: &[u8], on: bool) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if on {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

// ------------------------------------------------------------ one connection

type Tls = rustls::StreamOwned<rustls::ServerConnection, TcpStream>;

struct Request {
    post: bool,
    path: String,
    query: String,
    length: usize,
    ws_key: Option<String>,
}

fn bad(what: &str) -> std::io::Error {
    std::io::Error::new(ErrorKind::InvalidData, what)
}

fn read_request(s: &mut impl Read) -> std::io::Result<Request> {
    let mut head = Vec::with_capacity(1024);
    let mut b = [0];
    // The TLS layer has the bytes already: one at a time costs little, and nothing of
    // the body is taken by accident.
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b)? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        head.push(b[0]);
        if head.len() > 16_384 {
            return Err(bad("head too long"));
        }
    }
    parse_request(&String::from_utf8_lossy(&head)).ok_or_else(|| bad("not a request"))
}

fn parse_request(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let post = match first.next()? {
        "GET" => false,
        "POST" => true,
        _ => return None,
    };
    let url = first.next()?;
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut r = Request { post, path: path.into(), query: query.into(), length: 0, ws_key: None };
    for (k, v) in lines.filter_map(|l| l.split_once(':')) {
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => r.length = v.trim().parse().ok().filter(|n| *n <= MAX)?,
            "sec-websocket-key" => r.ws_key = Some(v.trim().into()),
            "transfer-encoding" => return None,
            _ => {}
        }
    }
    Some(r)
}

fn answer(s: &mut impl Write, status: &str, kind: &str, body: &str) -> std::io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline' blob:; worker-src blob:; style-src 'unsafe-inline'; img-src data:; media-src blob: mediastream:; connect-src 'self' wss:\r\n\r\n{body}",
        body.len()
    )?;
    s.flush()
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;").replace('\\', "&#92;")
}

fn serve(c: TcpStream, tls: Arc<rustls::ServerConfig>, sessions: &Sessions) -> std::io::Result<()> {
    c.set_nodelay(true)?;
    c.set_read_timeout(Some(Duration::from_secs(15)))?;
    c.set_write_timeout(Some(Duration::from_secs(10)))?;
    let conn = rustls::ServerConnection::new(tls).map_err(|e| bad(&e.to_string()))?;
    let mut s: Tls = rustls::StreamOwned::new(conn, c);
    loop {
        let r = read_request(&mut s)?;
        let mut parts = r.path.trim_matches('/').splitn(2, '/');
        let (code, what) = (parts.next().unwrap_or("").to_ascii_lowercase(), parts.next().unwrap_or(""));
        let session = sessions.lock().ok().and_then(|m| m.get(&code).cloned());
        let Some(session) = session else {
            // Guessing addresses is slow work.
            std::thread::sleep(Duration::from_millis(400));
            answer(&mut s, "404 Not Found", "text/html", &crate::gfx::brand("<!doctype html><meta name=viewport content='width=device-width'><title>oneCursor</title><body style='font:18px system-ui;margin:3em;max-width:32em'><h1>Not this address</h1><p>Check the letters after the last slash. The window that shows this address on the other PC must be open."))?;
            return Ok(());
        };
        match (r.post, what) {
            (false, "") => {
                let page = crate::gfx::brand(PAGE).replace("{{NAME}}", &html(&session.name)).replace("{{PC}}", &html(&std::env::var("COMPUTERNAME").unwrap_or_else(|_| "the other PC".into())));
                answer(&mut s, "200 OK", "text/html", &page)?;
            }
            (false, "ws") => {
                let Some(k) = r.ws_key else { return answer(&mut s, "400 Bad Request", "text/plain", "") };
                write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&k))?;
                s.flush()?;
                let n = session.start();
                let r = socket(&mut s, &session, n);
                session.end(n);
                return r;
            }
            (true, "start") => {
                skip(&mut s, r.length)?;
                let n = session.start();
                answer(&mut s, "200 OK", "application/json", &format!("{{\"n\":{n}}}"))?;
            }
            (true, "up") => {
                let mut body = vec![0; r.length];
                s.read_exact(&mut body)?;
                let n = r.query.strip_prefix("n=").and_then(|n| n.parse().ok()).unwrap_or(0);
                let mut reply = Some(String::from("{}"));
                for (kind, data) in pieces(&body) {
                    reply = session.put(n, kind, data.to_vec());
                }
                match reply {
                    Some(j) => answer(&mut s, "200 OK", "application/json", &j)?,
                    None => answer(&mut s, "410 Gone", "application/json", "{\"over\":true}")?,
                }
            }
            _ => {
                skip(&mut s, r.length)?;
                answer(&mut s, "404 Not Found", "text/plain", "")?;
            }
        }
    }
}

fn skip(s: &mut impl Read, n: usize) -> std::io::Result<()> {
    std::io::copy(&mut s.take(n as u64), &mut std::io::sink()).map(|_| ())
}

/// `[length, 4 bytes][kind][data]…`, as posted.
fn pieces(mut b: &[u8]) -> Vec<(u8, &[u8])> {
    let mut v = Vec::new();
    while let Some((n, rest)) = b.split_first_chunk::<4>() {
        let n = u32::from_be_bytes(*n) as usize;
        let (Some((kind, rest)), true) = (rest.split_first(), rest.len() > n) else { break };
        v.push((*kind, &rest[..n]));
        b = &rest[n..];
    }
    v
}

fn accept_key(k: &str) -> String {
    let d = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, format!("{k}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.as_ref().chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// One WebSocket message (its parts joined, answers to pings given): `None` at the end.
fn message(s: &mut (impl Read + Write)) -> std::io::Result<Option<Vec<u8>>> {
    let mut whole = Vec::new();
    loop {
        let mut h = [0; 2];
        s.read_exact(&mut h)?;
        let (fin, op) = (h[0] & 0x80 != 0, h[0] & 15);
        if h[1] & 0x80 == 0 {
            return Err(bad("not masked"));
        }
        let n = match h[1] & 127 {
            126 => {
                let mut b = [0; 2];
                s.read_exact(&mut b)?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0; 8];
                s.read_exact(&mut b)?;
                usize::try_from(u64::from_be_bytes(b)).unwrap_or(usize::MAX)
            }
            n => n as usize,
        };
        if n > MAX || whole.len() + n > MAX {
            return Err(bad("too long"));
        }
        let mut mask = [0; 4];
        s.read_exact(&mut mask)?;
        let at = whole.len();
        let mut ctl = Vec::new();
        let part = if op >= 8 {
            ctl.resize(n, 0);
            &mut ctl[..]
        } else {
            whole.resize(at + n, 0);
            &mut whole[at..]
        };
        s.read_exact(part)?;
        for (i, b) in part.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        match op {
            8 => return Ok(None),
            9 => say(s, 10, &ctl)?,
            10 => {}
            _ if fin => return Ok(Some(whole)),
            _ => {}
        }
    }
}

fn say(s: &mut impl Write, op: u8, data: &[u8]) -> std::io::Result<()> {
    let mut b = vec![0x80 | op, data.len().min(125) as u8];
    b.extend(&data[..data.len().min(125)]);
    s.write_all(&b)?;
    s.flush()
}

fn socket(s: &mut (impl Read + Write), session: &Session, n: u64) -> std::io::Result<()> {
    while let Some(m) = message(s)? {
        let Some((kind, data)) = m.split_first() else { continue };
        match session.put(n, *kind, data.to_vec()) {
            Some(j) => say(s, 1, j.as_bytes())?,
            None => {
                say(s, 1, b"{\"over\":true}")?;
                return say(s, 8, &1000u16.to_be_bytes());
            }
        }
        if *kind == BYE {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pipe(std::io::Cursor<Vec<u8>>, Vec<u8>);
    impl Read for Pipe {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Write for Pipe {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn masked(first: u8, data: &[u8]) -> Vec<u8> {
        let mut v = vec![first, 0x80 | 126];
        v.extend((data.len() as u16).to_be_bytes());
        v.extend([1, 2, 3, 4]);
        v.extend(data.iter().enumerate().map(|(i, b)| b ^ [1, 2, 3, 4][i & 3]));
        v
    }

    #[test]
    fn websocket_answers_as_the_standard_says() {
        // The example in RFC 6455.
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn a_message_in_parts_with_a_ping_between_is_one() {
        let mut wire = masked(2, b"abc");
        wire.extend(masked(0x89, b"hi"));
        wire.extend(masked(0x80, b"defg"));
        wire.extend(masked(0x88, b""));
        let mut p = Pipe(std::io::Cursor::new(wire), Vec::new());
        assert_eq!(message(&mut p).unwrap().unwrap(), b"abcdefg");
        assert_eq!(p.1, [0x8a, 2, b'h', b'i']);
        assert!(message(&mut p).unwrap().is_none());
    }

    #[test]
    fn oversized_and_unmasked_messages_are_refused() {
        let mut huge = vec![0x82, 0xff];
        huge.extend(u64::MAX.to_be_bytes());
        for wire in [huge, vec![0x82, 1, 0]] {
            assert!(message(&mut Pipe(std::io::Cursor::new(wire), Vec::new())).is_err());
        }
    }

    #[test]
    fn requests_are_read_and_odd_ones_refused() {
        let r = parse_request("POST /abc/up?n=3 HTTP/1.1\r\nHost: x\r\nContent-Length: 12\r\n\r\n").unwrap();
        assert!(r.post && r.path == "/abc/up" && r.query == "n=3" && r.length == 12);
        assert!(parse_request("POST / HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n").is_none());
        assert!(parse_request("DELETE / HTTP/1.1\r\n\r\n").is_none());
        assert!(parse_request("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").is_none());
    }

    #[test]
    fn posted_pieces_are_told_apart_and_cut_ones_dropped() {
        let b = [&[0, 0, 0, 2, 1, 7, 8][..], &[0, 0, 0, 0, 0], &[0, 0, 0, 9, 2, 1]].concat();
        assert_eq!(pieces(&b), vec![(1, &[7u8, 8][..]), (0, &[][..])]);
        assert!(pieces(&[0, 0, 0, 0]).is_empty());
    }

    #[test]
    fn addresses_are_ones_another_device_can_reach() {
        // None at all on a PC without a network.
        for a in addresses() {
            assert!(crate::system::dry() || !a.is_loopback() && !a.is_link_local() && !a.is_unspecified(), "{a}");
        }
        println!("dry: {}, addresses: {:?}", crate::system::dry(), addresses());
    }

    #[test]
    fn each_device_keeps_its_own_address() {
        let s = [7; 32];
        assert_eq!(code(&s, "a"), code(&s, "a"));
        assert_ne!(code(&s, "a"), code(&s, "b"));
        assert_ne!(code(&s, "a"), code(&[8; 32], "a"));
        assert!(code(&s, "a").len() == 8 && code(&s, "a").chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn the_certificate_is_kept_for_this_user_only() {
        let dir = std::env::temp_dir().join(format!("oc-screen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Identity::load(&dir).unwrap();
        a.config().unwrap();
        let on_disk = std::fs::read(dir.join("screen.key")).unwrap();
        assert!(!on_disk.windows(32).any(|w| w == a.secret));
        let b = Identity::load(&dir).unwrap();
        assert!(a.secret == b.secret && a.cert == b.cert);
        std::fs::write(dir.join("screen.key"), b"damaged").unwrap();
        assert_ne!(Identity::load(&dir).unwrap().secret, a.secret);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
