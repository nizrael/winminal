//! SSH connection: host key check, authentication, the shell channel and X11.
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse as Kbd, Msg};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{compression, Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use crate::forward::{Incoming, Rule};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub struct Profile {
    pub host: String,
    pub port: u16,
    /// Asked for, together with the password, when empty.
    pub user: String,
    /// Wiped from the memory after the login.
    pub password: Option<Zeroizing<String>>,
    pub key_file: Option<PathBuf>,
    /// OpenSSH certificate for `key_file`; `<key>-cert.pub` is used if present.
    pub cert_file: Option<PathBuf>,
    pub use_agent: bool,
    /// Where windows of the server are shown, when X11 forwarding is on.
    pub x11: Option<Screen>,
    /// Asks the server to compress the traffic.
    pub compress: bool,
    pub forwards: Vec<Rule>,
    pub known_hosts: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Screen {
    /// Started by us when needed.
    BuiltIn,
    /// Display number of an X server that is running on this computer.
    Own(u16),
}

/// Questions for the person. Dropping the sender counts as "no".
pub enum Ask {
    /// `changed` means a different key was saved for this host before.
    HostKey { algorithm: String, fingerprint: String, changed: bool, reply: oneshot::Sender<bool> },
    /// One answer per prompt; the flag tells whether typing may be visible.
    Secret { title: String, prompts: Vec<(String, bool)>, reply: oneshot::Sender<Vec<String>> },
    /// The rights of root are needed for `path`. `prompt` is there only when
    /// something else than the password is asked for; `wrong`: the last one was.
    Sudo { path: String, prompt: Option<String>, wrong: bool, reply: oneshot::Sender<Zeroizing<String>> },
    /// Only tells about a problem.
    Note(String),
}
pub type Asker = Arc<dyn Fn(Ask) + Send + Sync>;

/// Who takes connections to our ports on the server.
type Ports = Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<Incoming>>>>;

pub struct Handler {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    ask: Asker,
    x11: Option<(Screen, [u8; 16])>,
    /// Turns false when windows of the server must close.
    windows: watch::Receiver<bool>,
    incoming: Ports,
}

impl client::Handler for Handler {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(c) => keys::PublicKey::from(c.public_key().clone()),
        };
        let changed = match keys::check_known_hosts_path(&self.host, self.port, &key, &self.known_hosts) {
            Ok(true) => return Ok(true),
            Ok(false) => false,
            Err(keys::Error::KeyChanged { .. }) => true,
            // The file does not exist yet.
            Err(_) if !self.known_hosts.exists() => false,
            Err(e) => return Err(e.into()),
        };
        let (reply, answer) = oneshot::channel();
        (self.ask)(Ask::HostKey {
            algorithm: key.algorithm().to_string(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            changed,
            reply,
        });
        let ok = answer.await.unwrap_or(false);
        // A changed key is accepted for this connection only, never saved silently.
        if ok && !changed {
            keys::known_hosts::learn_known_hosts_path(&self.host, self.port, &key, &self.known_hosts)?;
        }
        Ok(ok)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _address: &str,
        port: u32,
        _from: &str,
        _from_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<()> {
        // Dropping `reply` rejects ports nobody has asked for.
        if let Some(tx) = self.incoming.lock().unwrap().get(&port) {
            let _ = tx.send((channel, reply));
        }
        Ok(())
    }

    async fn server_channel_open_x11(
        &mut self,
        channel: Channel<Msg>,
        _addr: &str,
        _port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<()> {
        // Without forwarding requested, dropping `reply` rejects the channel.
        if let Some((screen, cookie)) = self.x11.filter(|_| *self.windows.borrow()) {
            reply.accept().await;
            let (ask, mut windows) = (self.ask.clone(), self.windows.clone());
            tokio::spawn(async move {
                let (mut from, to) = channel.split();
                let remote = tokio::io::join(from.make_reader(), to.make_writer());
                tokio::select! {
                    _ = relay_x11(remote, screen, cookie, ask) => {}
                    // Also ends when the connection is dropped.
                    _ = windows.wait_for(|open| !open) => {}
                }
                let _ = to.close().await;
            });
        }
        Ok(())
    }
}

/// Checks the one-time cookie we gave the server, puts in the one of the local X
/// server, if any, then relays.
async fn relay_x11(mut remote: impl AsyncRead + AsyncWrite + Unpin, screen: Screen, cookie: [u8; 16], ask: Asker) -> Result<()> {
    let mut head = [0u8; 12];
    remote.read_exact(&mut head).await?;
    let little = match head[0] {
        b'l' => true,
        b'B' => false,
        _ => return Err("bad X11 byte order".into()),
    };
    let len = |a: u8, b: u8| if little { u16::from_le_bytes([a, b]) } else { u16::from_be_bytes([a, b]) } as usize;
    let pad = |n: usize| n.div_ceil(4) * 4;
    let (name_len, data_len) = (len(head[6], head[7]), len(head[8], head[9]));
    let mut auth = vec![0u8; pad(name_len) + pad(data_len)];
    remote.read_exact(&mut auth).await?;
    let data = &auth[pad(name_len)..][..data_len];
    if data != cookie {
        return Err("X11 cookie mismatch".into());
    }
    let lease = match screen {
        Screen::BuiltIn => Some(crate::xserver::lease().await.inspect_err(|e| ask(Ask::Note(format!("Can't show a window of the server: {e}"))))?),
        Screen::Own(_) => None,
    };
    let (display, name, key) = match (&lease, screen) {
        (Some(l), _) => (l.display, &b"MIT-MAGIC-COOKIE-1"[..], &l.key[..]),
        (None, Screen::Own(d)) => (d, &b""[..], &b""[..]),
        (None, Screen::BuiltIn) => unreachable!(),
    };
    let put = |n: usize| if little { (n as u16).to_le_bytes() } else { (n as u16).to_be_bytes() };
    head[6..8].copy_from_slice(&put(name.len()));
    head[8..10].copy_from_slice(&put(key.len()));
    let mut start = head.to_vec();
    for part in [name, key] {
        start.extend(part);
        start.resize(12 + pad(start.len() - 12), 0);
    }
    let mut local = tokio::net::TcpStream::connect(("127.0.0.1", 6000 + display)).await.inspect_err(|_| {
        ask(Ask::Note(format!("The server wants to open a window, but no X server with display number {display} is running on this computer. Start it, or use the built-in one (Settings).")));
    })?;
    local.set_nodelay(true)?;
    local.write_all(&start).await?;
    tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
    Ok(())
}

pub struct Connection {
    pub handle: client::Handle<Handler>,
    x11: Option<[u8; 16]>,
    windows: watch::Sender<bool>,
    pub(crate) incoming: Ports,
}

impl Connection {
    pub async fn open(p: &Profile, ask: Asker) -> Result<Self> {
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        // The server may not support it, so going without stays possible.
        let (none, zlib) = (compression::NONE, compression::ZLIB_LEGACY);
        config.preferred.compression = if p.compress { vec![zlib, compression::ZLIB, none] } else { vec![none, zlib] }.into();
        let x11 = p.x11.map(|d| {
            let mut cookie = [0u8; 16];
            use keys::ssh_key::rand_core::Rng;
            keys::key::safe_rng().fill_bytes(&mut cookie);
            (d, cookie)
        });
        let (windows, windows_rx) = watch::channel(true);
        let incoming = Ports::default();
        let handler = Handler {
            host: p.host.clone(),
            port: p.port,
            known_hosts: p.known_hosts.clone(),
            ask: ask.clone(),
            x11,
            windows: windows_rx,
            incoming: incoming.clone(),
        };
        let tcp = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::net::TcpStream::connect((p.host.as_str(), p.port)),
        )
        .await
        .map_err(|_| "connection timed out")??;
        tcp.set_nodelay(true)?;
        let mut handle = client::connect_stream(Arc::new(config), tcp, handler).await?;
        if !authenticate(&mut handle, p, &ask).await? {
            return Err("access denied: no authentication method was accepted".into());
        }
        Ok(Self { handle, x11: x11.map(|x| x.1), windows, incoming })
    }

    /// Closes windows of the server's programs, which would otherwise keep the
    /// connection open. Copying of files goes on.
    pub fn close_windows(&self) {
        self.windows.send_replace(false);
    }

    pub async fn shell(&self, cols: u32, rows: u32) -> Result<(ChannelReadHalf, ChannelWriteHalf<Msg>)> {
        let ch = self.handle.channel_open_session().await?;
        if let Some(cookie) = self.x11 {
            let hex: String = cookie.iter().map(|b| format!("{b:02x}")).collect();
            ch.request_x11(false, false, "MIT-MAGIC-COOKIE-1", hex, 0).await?;
        }
        ch.request_pty(false, "xterm-256color", cols, rows, 0, 0, &[]).await?;
        ch.request_shell(false).await?;
        Ok(ch.split())
    }

    pub async fn exec(&self, command: &str) -> Result<String> {
        let mut ch = self.handle.channel_open_session().await?;
        ch.exec(true, command).await?;
        let mut out = Vec::new();
        while let Some(msg) = ch.wait().await {
            if let ChannelMsg::Data { data } = msg {
                out.extend_from_slice(&data);
            }
        }
        Ok(String::from_utf8(out)?)
    }

    /// Folder the person is in right now, read from /proc without touching the
    /// shell. None when it can't be known (not Linux, or a root shell in sudo).
    pub async fn current_dir(&self) -> Result<Option<String>> {
        // $PPID is the sshd process of this connection; our shell is its child
        // with a terminal. tpgid is what is in the foreground there.
        const SCRIPT: &str = r#"exec sh -c 'for d in /proc/[0-9]*; do
read -r s 2>/dev/null <$d/stat || continue
set -- ${s##*) }
if [ "$2" = "$PPID" ] && [ "$5" != 0 ]; then readlink /proc/$6/cwd; exit; fi
done' 2>/dev/null"#;
        let out = self.exec(SCRIPT).await?;
        let dir = out.strip_suffix('\n').unwrap_or(&out);
        Ok(dir.starts_with('/').then(|| dir.to_owned()))
    }
}

async fn ask_secret(ask: &Asker, title: String, prompts: Vec<(String, bool)>) -> Option<Vec<Zeroizing<String>>> {
    let (reply, answer) = oneshot::channel();
    ask(Ask::Secret { title, prompts, reply });
    Some(answer.await.ok()?.into_iter().map(Zeroizing::new).collect())
}

async fn authenticate(h: &mut client::Handle<Handler>, p: &Profile, ask: &Asker) -> Result<bool> {
    let ok = |r: AuthResult| matches!(r, AuthResult::Success);
    let mut p = p.clone();
    while p.user.trim().is_empty() {
        let prompts = vec![("User".into(), true), ("Password".into(), false)];
        let a = ask_secret(ask, format!("Log in to {}", p.host), prompts).await.ok_or("cancelled")?;
        let [user, password] = <[Zeroizing<String>; 2]>::try_from(a).map_err(|_| "cancelled")?;
        p.user = user.trim().to_owned();
        // Left empty by those who log in with a key or an agent.
        p.password = Some(password).filter(|s| !s.is_empty()).or(p.password);
    }
    let p = &p;
    if ok(h.authenticate_none(&p.user).await?) {
        return Ok(true);
    }
    if let Some(path) = &p.key_file {
        let mut key = keys::load_secret_key(path, None);
        while matches!(key, Err(keys::Error::KeyIsEncrypted)) {
            let title = format!("Passphrase for {}", path.display());
            let Some(a) = ask_secret(ask, title, vec![("Passphrase".into(), false)]).await else {
                return Err("cancelled".into());
            };
            key = keys::load_secret_key(path, a.first().map(|s| s.as_str()));
            if key.is_err() {
                // Wrong passphrase: ask again until it opens or is cancelled.
                key = Err(keys::Error::KeyIsEncrypted);
            }
        }
        let key = Arc::new(key?);
        let hash = h.best_supported_rsa_hash().await?.flatten();
        let cert = p.cert_file.clone().or_else(|| {
            let mut s = path.clone().into_os_string();
            s.push("-cert.pub");
            Some(PathBuf::from(s)).filter(|c| c.exists())
        });
        if let Some(cert) = cert {
            let cert = keys::load_openssh_certificate(cert)?;
            let key = PrivateKeyWithHashAlg::new(key.clone(), hash);
            if ok(h.authenticate_openssh_cert(&p.user, key, cert).await?) {
                return Ok(true);
            }
        }
        if ok(h.authenticate_publickey(&p.user, PrivateKeyWithHashAlg::new(key, hash)).await?) {
            return Ok(true);
        }
    }
    if p.use_agent && agent_auth(h, &p.user).await.unwrap_or(false) {
        return Ok(true);
    }
    if let Some(pw) = &p.password
        && ok(h.authenticate_password(&p.user, pw.as_str()).await?)
    {
        return Ok(true);
    }
    // Keyboard-interactive covers one-time codes and servers without "password".
    let mut saved = p.password.clone();
    let mut step = h.authenticate_keyboard_interactive_start(&p.user, None).await?;
    loop {
        match step {
            Kbd::Success => return Ok(true),
            Kbd::Failure { .. } => break,
            Kbd::InfoRequest { name, instructions, prompts } => {
                let answers = if prompts.is_empty() {
                    vec![]
                } else if let (1, false, Some(pw)) = (prompts.len(), prompts[0].echo, saved.take()) {
                    vec![pw]
                } else {
                    let title = [name, instructions].join(" ").trim().to_owned();
                    let list = prompts.into_iter().map(|q| (q.prompt, q.echo)).collect();
                    ask_secret(ask, title, list).await.ok_or("cancelled")?
                };
                // From here on they belong to the library.
                step = h.authenticate_keyboard_interactive_respond(answers.iter().map(|a| a.to_string()).collect()).await?;
            }
        }
    }
    for _ in 0..3 {
        let title = format!("{}@{}", p.user, p.host);
        let a = ask_secret(ask, title, vec![("Password".into(), false)]).await.ok_or("cancelled")?;
        if ok(h.authenticate_password(&p.user, a.first().map_or("", |s| s.as_str())).await?) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn agent_auth(h: &mut client::Handle<Handler>, user: &str) -> Result<bool> {
    use keys::agent::client::AgentClient;
    #[cfg(windows)]
    let mut agent = match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        Ok(a) => a.dynamic(),
        Err(_) => AgentClient::connect_pageant().await?.dynamic(),
    };
    #[cfg(unix)]
    let mut agent = AgentClient::connect_env().await?.dynamic();
    let hash = h.best_supported_rsa_hash().await?.flatten();
    for id in agent.request_identities().await? {
        let key = id.public_key().into_owned();
        if let Ok(AuthResult::Success) = h.authenticate_publickey_with(user, key, hash, &mut agent).await {
            return Ok(true);
        }
    }
    Ok(false)
}
