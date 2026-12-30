//! File access on the server of a session: as the person who is logged in,
//! and with the rights of root (through `sudo`) where those are not enough.
use crate::files::Meta;
use crate::ssh::{Ask, Asker, Connection, Result};
use futures_util::StreamExt;
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::File;
use russh_sftp::client::{SftpSession, fs::Metadata};
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

type Sftp<T> = std::result::Result<T, SftpError>;

/// The rights of root are given up after this time without use.
const ROOT_TIME: Duration = Duration::from_secs(15 * 60);

pub struct Server {
    conn: OnceLock<Weak<Connection>>,
    plain: tokio::sync::Mutex<Option<Arc<SftpSession>>>,
    root: tokio::sync::Mutex<Option<Root>>,
    /// The person has said no to the last question about `sudo`.
    declined: Mutex<Option<Instant>>,
    has_root: AtomicBool,
    ask: Asker,
}

struct Root {
    sftp: Arc<SftpSession>,
    shell: Channel<Msg>,
    used: Instant,
}

/// A file being written. The old one stays until `finish`, where possible.
pub struct Writer {
    pub file: File,
    sftp: Arc<SftpSession>,
    to: String,
    /// The name until it is complete; None when written in place.
    part: Option<String>,
    old: Option<Metadata>,
}

pub fn denied(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::PermissionDenied)
}

pub fn missing(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::NoSuchFile)
}

/// An error in words, with the path it is about.
pub fn explain(path: &str, e: SftpError) -> crate::ssh::Error {
    let why = match &e {
        SftpError::Status(s) => match s.status_code {
            StatusCode::PermissionDenied => "permission denied".into(),
            StatusCode::NoSuchFile => "no such file or folder".into(),
            StatusCode::Failure if s.error_message.eq_ignore_ascii_case("failure") => "the server reports a failure".into(),
            _ => s.error_message.clone(),
        },
        e => e.to_string(),
    };
    format!("{path}: {why}").into()
}

/// For the shell of the server; nothing inside has a meaning there.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

impl Server {
    pub fn new(ask: Asker) -> Arc<Self> {
        Arc::new(Self { conn: OnceLock::new(), plain: Default::default(), root: Default::default(), declined: Default::default(), has_root: AtomicBool::new(false), ask })
    }

    /// Weak, so that files never keep a closed session connected.
    pub fn connect(&self, c: &Arc<Connection>) {
        let _ = self.conn.set(Arc::downgrade(c));
    }

    pub fn connection(&self) -> Result<Arc<Connection>> {
        Ok(self.conn.get().and_then(Weak::upgrade).ok_or("not connected")?)
    }

    /// Whether the rights of root are there right now.
    pub fn has_root(&self) -> bool {
        self.has_root.load(Relaxed)
    }

    /// Lets go of the connection. Copies that are under way are finished.
    pub async fn disconnect(&self) {
        self.plain.lock().await.take();
        self.give_up_root().await;
    }

    pub async fn give_up_root(&self) {
        if let Some(r) = self.root.lock().await.take() {
            self.end(r).await;
        }
    }

    async fn end(&self, r: Root) {
        self.has_root.store(false, Relaxed);
        let _ = r.sftp.close().await;
        let _ = r.shell.eof().await;
        let _ = r.shell.close().await;
    }

    pub async fn plain(&self) -> Result<Arc<SftpSession>> {
        let mut plain = self.plain.lock().await;
        if let Some(s) = &*plain {
            return Ok(s.clone());
        }
        let conn = self.connection()?;
        let ch = conn.handle.channel_open_session().await?;
        ch.request_subsystem(true, "sftp").await?;
        let s = SftpSession::new(ch.into_stream()).await.map_err(|e| format!("the server doesn't offer files over SFTP: {e}"))?;
        Ok(plain.insert(Arc::new(s)).clone())
    }

    /// Runs `f`, and once more as root if the rights aren't enough.
    pub async fn run<T, R: Future<Output = Sftp<T>>>(self: &Arc<Self>, path: &str, f: impl Fn(Arc<SftpSession>) -> R) -> Result<T> {
        let first = self.plain().await?;
        match f(first.clone()).await {
            Err(e) if denied(&e) => {
                let root = self.root(path).await?;
                f(root).await.map_err(|e| explain(path, e))
            }
            Err(e) => {
                if !matches!(e, SftpError::Status(_)) {
                    // Broken: the next one starts anew.
                    self.plain.lock().await.take_if(|s| Arc::ptr_eq(s, &first));
                }
                Err(explain(path, e))
            }
            ok => ok.map_err(|e| explain(path, e)),
        }
    }

    async fn root(self: &Arc<Self>, path: &str) -> Result<Arc<SftpSession>> {
        let since = Instant::now();
        let mut root = self.root.lock().await;
        if self.declined.lock().unwrap().is_some_and(|t| t > since) {
            // Meanwhile another file of the same job has been refused.
            return Err("cancelled".into());
        }
        if let Some(r) = &mut *root {
            r.used = Instant::now();
            return Ok(r.sftp.clone());
        }
        let conn = self.connection()?;
        let mut password = None;
        const SFTP: &str = "for p in /usr/lib/openssh /usr/libexec/openssh /usr/lib/ssh /usr/libexec/ssh /usr/libexec /usr/lib; do \
            if [ -x $p/sftp-server ]; then echo winminal-ready; exec $p/sftp-server; fi; done; echo no program sftp-server found >&2; exit 1";
        let result = async {
            let ch = self.sudo(&conn, SFTP, path, &mut password).await?;
            let sftp = Arc::new(SftpSession::new(ch.into_stream()).await?);
            let shell = self.sudo(&conn, "echo winminal-ready; exec sh", path, &mut password).await?;
            Ok::<_, crate::ssh::Error>(Root { sftp, shell, used: Instant::now() })
        };
        let r = match result.await {
            Ok(r) => root.insert(r),
            Err(e) if e.to_string() == "cancelled" => {
                *self.declined.lock().unwrap() = Some(Instant::now());
                return Err(e);
            }
            Err(e) => return Err(format!("{path}: permission denied, and sudo doesn't work: {e}").into()),
        };
        self.has_root.store(true, Relaxed);
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(20)).await;
                let Some(me) = me.upgrade() else { return };
                let mut root = me.root.lock().await;
                let Some(r) = &*root else { return };
                // Someone else holding it is still using it.
                if r.used.elapsed() > ROOT_TIME && Arc::strong_count(&r.sftp) == 1 || me.connection().is_err() {
                    let r = root.take().unwrap();
                    return me.end(r).await;
                }
            }
        });
        Ok(r.sftp.clone())
    }

    /// Starts `script` as root; it has to begin with a line `winminal-ready`.
    /// The password is sent only when `sudo` asks for it, so it never ends up
    /// as input of the script.
    async fn sudo(&self, conn: &Connection, script: &str, path: &str, password: &mut Option<Zeroizing<String>>) -> Result<Channel<Msg>> {
        const PROMPT: &str = "winminal password:";
        let mut ch = conn.handle.channel_open_session().await?;
        ch.exec(true, format!("exec env LC_ALL=C SUDO_PROMPT='{PROMPT}' sudo -S sh -c {}", quote(script))).await?;
        let (mut out, mut err) = (vec![], vec![]);
        let mut known = password.clone();
        let mut wrong = false;
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(40), ch.wait()).await.map_err(|_| "no answer")?;
            match msg {
                Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
                Some(ChannelMsg::ExtendedData { data, .. }) => err.extend_from_slice(&data),
                Some(ChannelMsg::Close) | None => {
                    let text = String::from_utf8_lossy(&err).replace(PROMPT, "");
                    let why = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it ended without a reason");
                    return Err(why.into());
                }
                _ => continue,
            }
            if out.windows(15).any(|w| w == b"winminal-ready\n") {
                return Ok(ch);
            }
            let text = String::from_utf8_lossy(&err).into_owned();
            // A question ends without a new line. Older `sudo-rs` has its own words.
            let tail = text.rsplit('\n').next().unwrap_or("").trim();
            if !tail.ends_with(':') {
                continue;
            }
            err.clear();
            let is_password = tail.to_lowercase().contains("password");
            let answer = match known.take().filter(|_| is_password) {
                Some(p) => p,
                None => {
                    let (reply, answer) = oneshot::channel();
                    (self.ask)(Ask::Sudo { path: path.to_owned(), prompt: (!is_password).then(|| tail.to_owned()), wrong, reply });
                    answer.await.map_err(|_| "cancelled")?
                }
            };
            let line = Zeroizing::new(format!("{}\n", answer.as_str()));
            ch.data_bytes(line.as_bytes().to_vec()).await?;
            if is_password {
                wrong = true;
                *password = Some(answer);
            }
        }
    }

    /// Runs a command of the server, and as root if the rights aren't enough.
    /// Returns what it has written.
    pub async fn command(self: &Arc<Self>, path: &str, command: &str) -> Result<String> {
        let conn = self.connection()?;
        let mut ch = conn.handle.channel_open_session().await?;
        ch.exec(true, format!("exec env LC_ALL=C sh -c {}", quote(&format!("{{ {command}; }} 2>&1")))).await?;
        let (mut out, mut code) = (vec![], None);
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                _ => {}
            }
        }
        let mut text = String::from_utf8_lossy(&out).into_owned();
        if code == Some(0) {
            return Ok(text);
        }
        if ["Permission denied", "Operation not permitted", "must be superuser"].iter().any(|w| text.contains(w)) {
            self.root(path).await?;
            let mut root = self.root.lock().await;
            let r = root.as_mut().ok_or("not connected")?;
            r.shell.data_bytes(format!("export LC_ALL=C; {{ {command}; }} </dev/null 2>&1; r=$?; echo; echo winminal-end $r\n").into_bytes()).await?;
            let mut out = vec![];
            let code = loop {
                match r.shell.wait().await {
                    Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
                    Some(ChannelMsg::Close) | None => {
                        root.take();
                        self.has_root.store(false, Relaxed);
                        return Err("the connection as root has ended".into());
                    }
                    _ => {}
                }
                text = String::from_utf8_lossy(&out).into_owned();
                if let Some((before, code)) = text.rsplit_once("\nwinminal-end ")
                    && let Some(code) = code.strip_suffix('\n')
                {
                    let code = code.to_owned();
                    text.truncate(before.len());
                    break code;
                }
            };
            r.used = Instant::now();
            if code == "0" {
                return Ok(text);
            }
        }
        let why = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("the command has failed");
        Err(why.into())
    }

    pub async fn open(self: &Arc<Self>, path: &str) -> Result<File> {
        self.run(path, |s| async move { s.open(path).await }).await
    }

    pub async fn meta(self: &Arc<Self>, path: &str) -> Result<Option<Meta>> {
        self.run(path, |s| async move {
            match s.metadata(path).await {
                Ok(m) => Ok(Some(meta(&m))),
                Err(e) if missing(&e) => Ok(None),
                Err(e) => Err(e),
            }
        }).await
    }

    /// Whether the name is taken, also by a broken link.
    pub async fn exists(self: &Arc<Self>, path: &str) -> Result<bool> {
        self.run(path, |s| async move {
            match s.symlink_metadata(path).await {
                Ok(_) => Ok(true),
                Err(e) if missing(&e) => Ok(false),
                Err(e) => Err(e),
            }
        }).await
    }

    /// Everything in a folder: names, what they are, and where links lead to.
    pub async fn list(self: &Arc<Self>, dir: &str) -> Result<Vec<(String, Meta, Option<String>)>> {
        let rows = self.run(dir, |s| async move { Ok(s.read_dir(dir).await?.map(|e| (e.file_name(), e.metadata())).collect::<Vec<_>>()) }).await?;
        // Links are looked up as the person only: this is no reason to ask for more rights.
        let s = self.plain().await?;
        let look = |(name, m): (String, Metadata)| {
            let s = s.clone();
            async move {
                if !m.file_type().is_symlink() {
                    return (name, meta(&m), None);
                }
                let path = crate::files::join(dir, &name);
                let (to, behind) = tokio::join!(s.read_link(path.as_str()), s.metadata(path.as_str()));
                (name, meta(&behind.unwrap_or(m)), Some(to.unwrap_or_default()))
            }
        };
        Ok(futures_util::stream::iter(rows.into_iter().map(look)).buffered(16).collect().await)
    }

    /// Opens a file for writing. `fresh` tells that nothing is there yet.
    pub async fn writer(self: &Arc<Self>, to: &str, fresh: bool) -> Result<Writer> {
        self.run(to, |s| writer(s, to.to_owned(), fresh)).await
    }
}

async fn writer(sftp: Arc<SftpSession>, mut to: String, fresh: bool) -> Sftp<Writer> {
    let mut old = None;
    if !fresh {
        // What a link leads to is changed, not the link.
        if sftp.symlink_metadata(to.as_str()).await.is_ok_and(|m| m.file_type().is_symlink()) {
            to = sftp.canonicalize(to.as_str()).await?;
        }
        old = match sftp.metadata(to.as_str()).await {
            Ok(m) => Some(m),
            Err(e) if missing(&e) => None,
            Err(e) => return Err(e),
        };
        if old.as_ref().is_some_and(|m| m.file_type().is_dir()) {
            return Err(SftpError::UnexpectedBehavior("there is a folder with this name".into()));
        }
    }
    let part = format!("{to}.winminal-part");
    match sftp.create(part.as_str()).await {
        Ok(file) => {
            // A new file belongs to whoever makes it, but the old owner has to stay.
            let mut foreign = false;
            if let Some(o) = &old {
                let new = file.metadata().await?;
                if (o.uid, o.gid) != (new.uid, new.gid) {
                    let mut a = FileAttributes::empty();
                    (a.uid, a.gid) = (o.uid, o.gid);
                    foreign = sftp.set_metadata(part.as_str(), a).await.is_err();
                }
            }
            if !foreign {
                return Ok(Writer { file, sftp, to, part: Some(part), old });
            }
            let _ = file.close().await;
            let _ = sftp.remove_file(part.as_str()).await;
        }
        // The file may be writable even if its folder isn't.
        Err(e) if denied(&e) && old.is_some() => {}
        Err(e) => return Err(e),
    }
    let file = sftp.open_with_flags(to.as_str(), OpenFlags::WRITE | OpenFlags::TRUNCATE).await?;
    Ok(Writer { file, sftp, to, part: None, old })
}

impl Writer {
    /// Puts the file in its place; `mode` is for one that wasn't there before.
    pub async fn finish(mut self, mode: Option<u32>, mtime: Option<u32>) -> Result<()> {
        let result = async {
            self.file.flush().await?;
            self.file.close().await?;
            let at = self.part.as_deref().unwrap_or(&self.to);
            let mut a = FileAttributes::empty();
            // Replacing a script must not lose its executable bit.
            a.permissions = self.old.as_ref().and_then(|m| m.permissions).or(mode).map(|m| m & 0o7777).filter(|_| self.part.is_some());
            (a.atime, a.mtime) = (mtime, mtime);
            if a.permissions.is_some() || a.mtime.is_some() {
                let set = self.sftp.set_metadata(at, a).await;
                // Only the time is lost when it isn't our file.
                if self.part.is_some() {
                    set?;
                }
            }
            if let Some(part) = &self.part
                && !self.sftp.posix_rename(part.as_str(), self.to.as_str()).await?
            {
                if self.old.is_some() {
                    self.sftp.remove_file(self.to.as_str()).await?;
                }
                self.sftp.rename(part.as_str(), self.to.as_str()).await?;
            }
            Ok::<_, SftpError>(())
        }
        .await;
        if result.is_err() && let Some(p) = &self.part {
            let _ = self.sftp.remove_file(p.as_str()).await;
        }
        result.map_err(|e| explain(&self.to, e))
    }

    /// Leaves everything as it was.
    pub async fn abort(self) {
        let _ = self.file.close().await;
        if let Some(p) = &self.part {
            let _ = self.sftp.remove_file(p.as_str()).await;
        }
    }
}

fn meta(m: &Metadata) -> Meta {
    let t = m.file_type();
    Meta { dir: t.is_dir(), file: t.is_file(), size: if t.is_dir() { 0 } else { m.len() }, time: m.mtime.map(i64::from), mode: m.permissions.map(|p| p & 0o7777) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_for_the_shell() {
        assert_eq!(super::quote("a b"), "'a b'");
        assert_eq!(super::quote("it's; $(x)"), r"'it'\''s; $(x)'");
    }
}
