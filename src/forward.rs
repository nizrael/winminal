//! Port forwarding: from this computer to the server's side, the other way
//! round, and a SOCKS proxy. Everything stops together with the session.
use crate::ssh::{Connection, Result};
use russh::{Channel, ChannelOpenFailure, client};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `-L`: listens here, connects from the server.
    Local,
    /// `-R`: listens on the server, connects from here.
    Remote,
    /// `-D`: a SOCKS proxy here, connects from the server.
    Dynamic,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Local, Self::Remote, Self::Dynamic];

    pub fn name(self) -> &'static str {
        match self {
            Self::Local => "This computer to server",
            Self::Remote => "Server to this computer",
            Self::Dynamic => "SOCKS proxy",
        }
    }
}

/// Addresses are kept as they were typed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub kind: Kind,
    /// `port` or `address:port`; without an address only the computer itself can connect.
    pub listen: String,
    /// `host:port`, or only a port of the computer that connects. Not used by a proxy.
    #[serde(default)]
    pub to: String,
}

impl Default for Rule {
    fn default() -> Self {
        Self { kind: Kind::Local, listen: String::new(), to: String::new() }
    }
}

/// Reads `port`, `host:port` and `[v6]:port`.
fn address(s: &str) -> Option<(&str, u16)> {
    let (host, port) = s.trim().rsplit_once(':').unwrap_or(("localhost", s.trim()));
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let host = bare.unwrap_or(host);
    let good = !host.is_empty() && !host.contains(|c: char| c.is_whitespace() || c == '/') && (bare.is_some() || !host.contains(':'));
    let port = port.parse().ok().filter(|p| *p > 0)?;
    good.then_some((host, port))
}

impl Rule {
    pub fn is_empty(&self) -> bool {
        self.listen.trim().is_empty() && (self.kind == Kind::Dynamic || self.to.trim().is_empty())
    }

    /// `8080 to localhost:80`
    pub fn path(&self) -> String {
        let listen = self.listen.trim();
        match self.kind {
            Kind::Dynamic => listen.to_owned(),
            _ => format!("{listen} to {}", address(&self.to).map_or(self.to.clone(), |(h, p)| join(h, p))),
        }
    }
}

fn join(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// What is wrong with the list, for the person who edits it.
pub fn problem(rules: &[Rule]) -> Option<String> {
    let mut used = vec![];
    for r in rules.iter().filter(|r| !r.is_empty()) {
        let Some((_, port)) = address(&r.listen) else {
            return Some(match r.listen.trim() {
                "" => "Type a port, like 8080".into(),
                l => format!("“{l}” isn't a port, like 8080"),
            });
        };
        if r.kind != Kind::Dynamic && address(&r.to).is_none() {
            return Some(format!("Port {port}: “{}” isn't an address with a port, like localhost:80", r.to.trim()));
        }
        let end = (r.kind == Kind::Remote, port);
        if used.contains(&end) {
            return Some(format!("Port {port} is used twice"));
        }
        used.push(end);
    }
    None
}

#[derive(Clone, Default, Debug)]
pub struct State {
    pub ready: bool,
    pub problem: Option<String>,
    /// Connections open right now.
    pub open: usize,
}

/// The state of every rule, for the window.
pub type Board = Arc<Mutex<Vec<(Rule, State)>>>;
/// Shows a problem, or takes it away once it is solved.
pub type Say = Arc<dyn Fn(&str, bool) + Send + Sync>;
/// A connection that the server has accepted for one of our ports there.
pub type Incoming = (Channel<client::Msg>, client::ChannelOpenHandle);

#[derive(Clone)]
struct Status {
    rule: Arc<Rule>,
    board: Board,
    say: Say,
}

impl Status {
    fn change<T>(&self, f: impl FnOnce(&mut State) -> T) -> Option<T> {
        self.board.lock().unwrap().iter_mut().find(|r| r.0 == *self.rule).map(|r| f(&mut r.1))
    }

    fn ready(&self) {
        self.change(|s| s.ready = true);
        self.solved();
    }

    fn solved(&self) {
        if let Some(Some(old)) = self.change(|s| s.problem.take()) {
            (self.say)(&old, false);
        }
    }

    /// The same problem is told only once.
    fn problem(&self, text: String) {
        let old = self.change(|s| s.problem.replace(text.clone())).flatten();
        if old.as_ref() != Some(&text) {
            (self.say)(&text, true);
        }
    }

    fn count(&self) -> Counted {
        self.change(|s| s.open += 1);
        Counted(self.clone())
    }
}

struct Counted(Status);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.change(|s| s.open = s.open.saturating_sub(1));
    }
}

struct Forwards {
    conn: Arc<Connection>,
    running: Vec<(Rule, JoinSet<()>)>,
}

/// Follows the list of rules until dropped.
pub async fn run(conn: Arc<Connection>, mut rules: watch::Receiver<Vec<Rule>>, board: Board, say: Say) {
    let mut all = Forwards { conn: conn.clone(), running: vec![] };
    loop {
        let wanted: Vec<Rule> = rules.borrow_and_update().iter().filter(|r| !r.is_empty()).cloned().collect();
        // Old ones first: a new one may need the same port.
        for (rule, mut tasks) in all.running.extract_if(.., |r| !wanted.contains(&r.0)).collect::<Vec<_>>() {
            tasks.shutdown().await;
            cancel(&conn, &rule).await;
        }
        board.lock().unwrap().retain(|r| wanted.contains(&r.0));
        for rule in wanted {
            if all.running.iter().any(|r| r.0 == rule) {
                continue;
            }
            board.lock().unwrap().push((rule.clone(), State::default()));
            let status = Status { rule: Arc::new(rule.clone()), board: board.clone(), say: say.clone() };
            let mut tasks = JoinSet::new();
            tasks.spawn(keep(conn.clone(), status));
            all.running.push((rule, tasks));
        }
        if rules.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// The connection may outlive the session while files are being copied; its
/// ports on the server must not.
impl Drop for Forwards {
    fn drop(&mut self) {
        for (rule, _) in self.running.drain(..).filter(|r| r.0.kind == Kind::Remote) {
            let conn = self.conn.clone();
            tokio::spawn(async move { cancel(&conn, &rule).await });
        }
    }
}

/// The address to listen on as the server understands it.
fn on_server(host: &str) -> &str {
    if host == "*" { "" } else { host }
}

async fn cancel(conn: &Connection, rule: &Rule) {
    if let (Kind::Remote, Some((host, port))) = (rule.kind, address(&rule.listen)) {
        conn.incoming.lock().unwrap().remove(&port.into());
        let _ = conn.handle.cancel_tcpip_forward(on_server(host), port.into()).await;
    }
}

/// Tries again while the port is taken, for example by the previous
/// connection, which the server may not have noticed to be gone.
async fn keep(conn: Arc<Connection>, status: Status) {
    loop {
        let result = match status.rule.kind {
            Kind::Remote => remote(&conn, &status).await,
            _ => local(&conn, &status).await,
        };
        if let Err(e) = result {
            status.problem(e.to_string());
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn listen(host: &str, port: u16) -> Result<Vec<TcpListener>> {
    // Programs try both kinds of addresses, and Windows is slow to give up on
    // the wrong one. The second kind may be missing on this computer.
    let hosts = match host {
        "localhost" => vec!["127.0.0.1", "::1"],
        "*" => vec!["0.0.0.0", "::"],
        h => vec![h],
    };
    let mut list = vec![];
    for h in hosts {
        match TcpListener::bind((h, port)).await {
            Ok(l) => list.push(l),
            Err(_) if !list.is_empty() => {}
            Err(e) => {
                use std::io::ErrorKind::*;
                return Err(match e.kind() {
                    AddrInUse => format!("Port {port} is already in use on this computer"),
                    PermissionDenied => format!("Port {port} is reserved by the system, choose another one"),
                    AddrNotAvailable => format!("This computer has no address {h}"),
                    _ => format!("Can't listen on {}: {e}", join(h, port)),
                }
                .into());
            }
        }
    }
    Ok(list)
}

async fn local(conn: &Arc<Connection>, status: &Status) -> Result<()> {
    let bad = || format!("“{}” isn't a valid address", status.rule.path());
    let (host, port) = address(&status.rule.listen).ok_or_else(bad)?;
    let to = match status.rule.kind {
        Kind::Dynamic => None,
        _ => Some(address(&status.rule.to).ok_or_else(bad)?),
    };
    let to = to.map(|(h, p)| (h.to_owned(), p));
    let listeners = listen(host, port).await?;
    status.ready();
    let mut open = JoinSet::new();
    loop {
        let next = std::future::poll_fn(|cx| {
            listeners.iter().map(|l| l.poll_accept(cx)).find(|r| r.is_ready()).unwrap_or(std::task::Poll::Pending)
        });
        tokio::select! {
            r = next => match r {
                Ok((tcp, from)) => {
                    let (conn, status, to) = (conn.clone(), status.clone(), to.clone());
                    open.spawn(async move { outgoing(&conn, &status, tcp, from, to).await });
                }
                // A client that is gone already, or too many open ones.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = open.join_next() => {}
        }
    }
}

/// One connection to a port of this computer.
async fn outgoing(conn: &Connection, status: &Status, mut tcp: TcpStream, from: SocketAddr, to: Option<(String, u16)>) {
    let _count = status.count();
    let _ = tcp.set_nodelay(true);
    let (socks, (host, port)) = match to {
        Some(to) => (None, to),
        None => match tokio::time::timeout(Duration::from_secs(30), socks_request(&mut tcp)).await {
            Ok(Ok((v, host, port))) => (Some(v), (host, port)),
            _ => return,
        },
    };
    let r = conn.handle.channel_open_direct_tcpip(host.clone(), port.into(), from.ip().to_string(), from.port().into()).await;
    let reason = match &r {
        Ok(_) => None,
        Err(russh::Error::ChannelOpenFailure(r)) => Some(r.clone()),
        Err(_) => Some(ChannelOpenFailure::ConnectFailed),
    };
    match &reason {
        None => status.solved(),
        Some(ChannelOpenFailure::AdministrativelyProhibited) => status.problem(format!("The server doesn't allow forwarding to {}", join(&host, port))),
        // Sites that don't answer are nothing special for a proxy.
        Some(_) if socks.is_none() => status.problem(format!("The server can't connect to {}", join(&host, port))),
        Some(_) => {}
    }
    if let Some(v) = socks
        && tcp.write_all(&socks_reply(v, reason)).await.is_err()
    {
        return;
    }
    if let Ok(channel) = r {
        let _ = copy_bidirectional(&mut channel.into_stream(), &mut tcp).await;
    }
}

async fn remote(conn: &Arc<Connection>, status: &Status) -> Result<()> {
    let bad = || format!("“{}” isn't a valid address", status.rule.path());
    let (host, port) = address(&status.rule.listen).ok_or_else(bad)?;
    let (to, to_port) = address(&status.rule.to).ok_or_else(bad)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    // Before asking: the first connection may come right after the answer.
    conn.incoming.lock().unwrap().insert(port.into(), tx);
    if let Err(e) = conn.handle.tcpip_forward(on_server(host), port.into()).await {
        return Err(match e {
            russh::Error::RequestDenied => format!("The server refused to open port {port}: it is in use or not allowed there"),
            e => format!("Port {port} on the server: {e}"),
        }
        .into());
    }
    status.ready();
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            next = rx.recv() => {
                let Some((channel, reply)) = next else { return Ok(()) };
                let (status, to) = (status.clone(), to.to_owned());
                open.spawn(async move { back(&status, channel, reply, &to, to_port).await });
            }
            Some(_) = open.join_next() => {}
        }
    }
}

/// One connection to a port of the server.
async fn back(status: &Status, channel: Channel<client::Msg>, reply: client::ChannelOpenHandle, to: &str, port: u16) {
    let _count = status.count();
    match tokio::time::timeout(Duration::from_secs(15), TcpStream::connect((to, port))).await {
        Ok(Ok(mut tcp)) => {
            status.solved();
            let _ = tcp.set_nodelay(true);
            reply.accept().await;
            let _ = copy_bidirectional(&mut channel.into_stream(), &mut tcp).await;
        }
        _ => {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            status.problem(format!("This computer can't connect to {}", join(to, port)));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Socks {
    V4,
    V5,
}

/// SOCKS 5 without a password, 4 and 4a (the one of the Windows proxy settings).
async fn socks_request(s: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<(Socks, String, u16)> {
    match s.read_u8().await? {
        4 => {
            let command = s.read_u8().await?;
            let port = s.read_u16().await?;
            let ip = Ipv4Addr::from(s.read_u32().await?);
            socks_text(s).await?;
            let o = ip.octets();
            let host = if o[..3] == [0; 3] && o[3] != 0 { socks_text(s).await? } else { ip.to_string() };
            if command != 1 {
                s.write_all(&socks_reply(Socks::V4, Some(ChannelOpenFailure::ConnectFailed))).await?;
                return Err("unsupported SOCKS command".into());
            }
            Ok((Socks::V4, host, port))
        }
        5 => {
            let mut methods = vec![0; s.read_u8().await?.into()];
            s.read_exact(&mut methods).await?;
            if !methods.contains(&0) {
                s.write_all(&[5, 0xff]).await?;
                return Err("SOCKS client wants a password".into());
            }
            s.write_all(&[5, 0]).await?;
            let mut head = [0; 4];
            s.read_exact(&mut head).await?;
            let host = match head[3] {
                1 => Ipv4Addr::from(s.read_u32().await?).to_string(),
                3 => {
                    let mut name = vec![0; s.read_u8().await?.into()];
                    s.read_exact(&mut name).await?;
                    String::from_utf8(name)?
                }
                4 => Ipv6Addr::from(s.read_u128().await?).to_string(),
                _ => return Err("bad SOCKS address".into()),
            };
            let port = s.read_u16().await?;
            if head[0] != 5 || head[1] != 1 {
                s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                return Err("unsupported SOCKS command".into());
            }
            Ok((Socks::V5, host, port))
        }
        _ => Err("not a SOCKS client".into()),
    }
}

/// Text up to a zero byte.
async fn socks_text(s: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    let mut text = vec![];
    loop {
        match s.read_u8().await? {
            0 => return Ok(String::from_utf8(text)?),
            _ if text.len() > 255 => return Err("SOCKS text is too long".into()),
            b => text.push(b),
        }
    }
}

fn socks_reply(v: Socks, failure: Option<ChannelOpenFailure>) -> Vec<u8> {
    match v {
        Socks::V4 => vec![0, if failure.is_none() { 90 } else { 91 }, 0, 0, 0, 0, 0, 0],
        Socks::V5 => {
            let code = match failure {
                None => 0,
                Some(ChannelOpenFailure::AdministrativelyProhibited) => 2,
                Some(_) => 5,
            };
            vec![5, code, 0, 1, 0, 0, 0, 0, 0, 0]
        }
    }
}

/// Reads the list of PuTTY: `L8080=host:80,R*:90=localhost:90,D1080=`.
pub fn from_putty(s: &str) -> Vec<Rule> {
    let rules = s.split(',').filter_map(|part| {
        let part = part.trim().trim_start_matches(['4', '6']);
        let kind = match part.chars().next()? {
            'L' => Kind::Local,
            'R' => Kind::Remote,
            'D' => Kind::Dynamic,
            _ => return None,
        };
        let (listen, to) = part[1..].split_once('=').unwrap_or((&part[1..], ""));
        Some(Rule { kind, listen: listen.into(), to: if kind == Kind::Dynamic { String::new() } else { to.into() } })
    });
    let mut list = vec![];
    for r in rules {
        list.push(r);
        // What we couldn't do must not spoil the rest.
        if problem(&list).is_some() || list.last().is_some_and(Rule::is_empty) {
            list.pop();
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        assert_eq!(address(" 8080 "), Some(("localhost", 8080)));
        assert_eq!(address("db.local:5432"), Some(("db.local", 5432)));
        assert_eq!(address("*:80"), Some(("*", 80)));
        assert_eq!(address("[::1]:80"), Some(("::1", 80)));
        for bad in ["", "0", "x", "70000", ":80", "::1:80", "http://a:80", "a b:1", "host:"] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn finds_mistakes_in_rules() {
        let r = |kind, listen: &str, to: &str| Rule { kind, listen: listen.into(), to: to.into() };
        let good = [r(Kind::Local, "80", "80"), r(Kind::Remote, "80", "a:1"), r(Kind::Dynamic, "1080", "ignored"), Rule::default()];
        assert_eq!(problem(&good), None);
        assert!(problem(&[good[0].clone(), r(Kind::Dynamic, "*:80", "")]).unwrap().contains("twice"));
        assert!(problem(&[r(Kind::Local, "80", "")]).is_some());
        assert!(problem(&[r(Kind::Local, "", "a:80")]).is_some());
        assert_eq!(good[0].path(), "80 to localhost:80");
    }

    #[test]
    fn reads_putty_rules() {
        let list = from_putty("L8080=db:80,4R*:90=localhost:90,D1080=,L8080=twice:1,X1=2,D1081");
        let short: Vec<_> = list.iter().map(|r| (r.kind, r.listen.as_str(), r.to.as_str())).collect();
        assert_eq!(short, [(Kind::Local, "8080", "db:80"), (Kind::Remote, "*:90", "localhost:90"), (Kind::Dynamic, "1080", ""), (Kind::Dynamic, "1081", "")]);
        assert!(from_putty("").is_empty());
    }

    #[tokio::test]
    async fn understands_socks() {
        let cases: [(&[u8], _); 4] = [
            (b"\x05\x02\x02\x00\x05\x01\x00\x03\x07example\x01\xbb", Some((Socks::V5, "example", 443))),
            (b"\x04\x01\x00\x50\x0a\x00\x00\x01me\0", Some((Socks::V4, "10.0.0.1", 80))),
            (b"\x04\x01\x00\x50\x00\x00\x00\x01\0site\0", Some((Socks::V4, "site", 80))),
            (b"GET / HTTP/1.1\r\n\r\n", None),
        ];
        for (bytes, expected) in cases {
            let (mut a, mut b) = tokio::io::duplex(256);
            a.write_all(bytes).await.unwrap();
            let got = socks_request(&mut b).await.ok();
            assert_eq!(got.as_ref().map(|g| (g.0, g.1.as_str(), g.2)), expected);
        }
    }
}
