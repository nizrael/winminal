//! One tab: the terminal state and the background task that feeds it, from a
//! server or from a shell of this computer.
use crate::files::{self, Disk, Progress};
use crate::forward::{self, Board, Rule};
use crate::local::{Console, Shell};
use crate::server::Server;
use crate::ssh::{Ask, Connection, Profile, Result};
use crate::stats::{self, Stats};
use crate::{clip, view};
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term, test::TermSize};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use russh::ChannelMsg;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

pub enum Cmd {
    Input(Vec<u8>),
    Resize(u16, u16),
    /// Text selected in the terminal that names a remote file or folder.
    CopyRemote(String),
    Upload(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Listed from the last time, never started.
    Idle,
    Connecting,
    Open,
    Closed(String),
}

pub struct Replace {
    pub names: Vec<String>,
    pub dir: String,
    pub reply: oneshot::Sender<Taken>,
}

/// What to do with names that are taken; dropping the reply cancels.
#[derive(Clone, Copy, PartialEq)]
pub enum Taken {
    Replace,
    Skip,
}

pub enum Load {
    Waiting,
    Known(Box<Stats>),
    /// The server can't tell.
    Unknown,
}

pub struct Shared {
    pub status: Status,
    pub title: String,
    pub asks: VecDeque<Ask>,
    pub replace: VecDeque<Replace>,
    pub transfers: Vec<(String, Arc<Progress>)>,
    /// Last message and whether it is an error.
    pub notice: Option<(String, bool)>,
    pub load: Load,
}

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Proxy {
    /// Weak: the terminal lives in the task, which ends when `Session` drops its sender.
    tx: mpsc::WeakUnboundedSender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    size: Arc<Mutex<WindowSize>>,
    theme: usize,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        let answer = match event {
            Event::PtyWrite(s) => s,
            Event::Title(t) => return self.shared.lock().unwrap().title = t,
            Event::ResetTitle => return self.shared.lock().unwrap().title.clear(),
            Event::ColorRequest(i, f) => f(view::palette_rgb(self.theme, i)),
            Event::TextAreaSizeRequest(f) => f(*self.size.lock().unwrap()),
            _ => return,
        };
        if let Some(tx) = self.tx.upgrade() {
            let _ = tx.send(Cmd::Input(answer.into_bytes()));
        }
    }
}

pub enum Target {
    Server(Profile),
    Local(Shell),
}

impl From<Profile> for Target {
    fn from(p: Profile) -> Self {
        Self::Server(p)
    }
}

impl From<Shell> for Target {
    fn from(s: Shell) -> Self {
        Self::Local(s)
    }
}

pub struct Session {
    /// A shell of this computer.
    pub local: bool,
    pub term: Arc<FairMutex<Term<Proxy>>>,
    pub shared: Arc<Mutex<Shared>>,
    pub size: Arc<Mutex<WindowSize>>,
    tx: mpsc::UnboundedSender<Cmd>,
    watched: watch::Sender<bool>,
    /// What the forwarded ports are doing.
    pub ports: Board,
    rules: watch::Sender<Vec<Rule>>,
    pub server: Arc<Server>,
    pub wake: Wake,
}

impl Session {
    /// A session of the last time, not connected.
    pub fn idle(local: bool, scrollback: usize, theme: usize) -> Self {
        Self::new(local, Status::Idle, scrollback, theme, Arc::new(|| {})).0
    }

    pub fn start(rt: &tokio::runtime::Handle, target: impl Into<Target>, scrollback: usize, theme: usize, wake: Wake) -> Self {
        let target = target.into();
        let local = matches!(target, Target::Local(_));
        let (me, task, rx) = Self::new(local, Status::Connecting, scrollback, theme, wake.clone());
        if let Target::Server(p) = &target {
            me.forward(&p.forwards);
        }
        rt.spawn(async move {
            let (shared, server) = (task.shared.clone(), task.server.clone());
            let (result, end) = match target {
                Target::Server(p) => (task.run(p, rx).await, "Connection closed"),
                Target::Local(s) => (task.run_local(&s, rx).await, "The shell has ended"),
            };
            let why = match result {
                Ok(()) => end.to_owned(),
                Err(e) => e.to_string(),
            };
            shared.lock().unwrap().status = Status::Closed(why);
            wake();
            server.disconnect().await;
        });
        me
    }

    fn new(local: bool, status: Status, scrollback: usize, theme: usize, wake: Wake) -> (Self, Task, mpsc::UnboundedReceiver<Cmd>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(Shared {
            status,
            title: String::new(),
            asks: VecDeque::new(),
            replace: VecDeque::new(),
            transfers: vec![],
            notice: None,
            load: if local { Load::Unknown } else { Load::Waiting },
        }));
        let size = Arc::new(Mutex::new(WindowSize { num_lines: 24, num_cols: 80, cell_width: 8, cell_height: 16 }));
        let proxy = Proxy { tx: tx.downgrade(), shared: shared.clone(), size: size.clone(), theme };
        // A server must not be able to change the clipboard on its own.
        let config = Config { scrolling_history: scrollback, osc52: Osc52::Disabled, ..Default::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &TermSize::new(80, 24), proxy)));
        let (watched, watch_rx) = watch::channel(false);
        let (rules, rules_rx) = watch::channel(vec![]);
        let ports = Board::default();
        let server = Server::new(asker(shared.clone(), wake.clone()));
        let task = Task { server: server.clone(), rules: rules_rx, ports: ports.clone(), watched: watch_rx, term: term.clone(), shared: shared.clone(), size: size.clone(), wake: wake.clone() };
        (Self { local, term, shared, size, tx, watched, ports, rules, server, wake }, task, rx)
    }

    /// Whether anyone is looking at the load of the server.
    pub fn watch(&self, on: bool) {
        self.watched.send_if_modified(|w| std::mem::replace(w, on) != on);
    }

    /// Changes the forwarded ports, also of an open session.
    pub fn forward(&self, rules: &[Rule]) {
        self.rules.send_replace(rules.to_vec());
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
}

/// Windows of the server go away with the session, however it ends.
struct Windows(Arc<Connection>);

impl Drop for Windows {
    fn drop(&mut self) {
        self.0.close_windows();
    }
}

/// Queues questions for the window.
fn asker(shared: Arc<Mutex<Shared>>, wake: Wake) -> crate::ssh::Asker {
    Arc::new(move |a| {
        let mut s = shared.lock().unwrap();
        match a {
            Ask::Note(text) => s.notice = Some((text, true)),
            a => s.asks.push_back(a),
        }
        drop(s);
        wake();
    })
}

struct Task {
    server: Arc<Server>,
    rules: watch::Receiver<Vec<Rule>>,
    ports: Board,
    watched: watch::Receiver<bool>,
    term: Arc<FairMutex<Term<Proxy>>>,
    shared: Arc<Mutex<Shared>>,
    size: Arc<Mutex<WindowSize>>,
    wake: Wake,
}

impl Task {
    async fn run_local(&self, shell: &Shell, mut rx: mpsc::UnboundedReceiver<Cmd>) -> Result<()> {
        // The window tells the real size at once; starting with it saves the
        // shell from drawing everything twice.
        let mut early = vec![];
        while let Ok(Some(cmd)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            let sized = matches!(cmd, Cmd::Resize(..));
            early.push(cmd);
            if sized {
                break;
            }
        }
        let WindowSize { num_cols, num_lines, .. } = *self.size.lock().unwrap();
        let mut console = Console::open(shell, num_cols, num_lines)?;
        self.shared.lock().unwrap().status = Status::Open;
        (self.wake)();
        let run = |console: &Console, cmd| match cmd {
            Cmd::Input(b) => console.write(b),
            Cmd::Resize(c, r) => console.resize(c, r),
            Cmd::Upload(files) => console.write(shell.quote(&files).into_bytes()),
            Cmd::CopyRemote(_) => {}
        };
        early.into_iter().for_each(|c| run(&console, c));
        let mut parser = Processor::<StdSyncHandler>::new();
        loop {
            tokio::select! {
                out = console.output.recv() => match out {
                    Some(b) => {
                        parser.advance(&mut *self.term.lock(), &b);
                        (self.wake)();
                    }
                    None => return Ok(()),
                },
                _ = tokio::time::sleep(Duration::from_millis(150)), if parser.sync_bytes_count() > 0 => {
                    parser.stop_sync(&mut *self.term.lock());
                    (self.wake)();
                }
                cmd = rx.recv() => match cmd {
                    None => return Ok(()),
                    Some(c) => run(&console, c),
                },
            }
        }
    }

    async fn run(&self, profile: Profile, mut rx: mpsc::UnboundedReceiver<Cmd>) -> Result<()> {
        let ask = asker(self.shared.clone(), self.wake.clone());
        let conn = tokio::select! {
            c = Connection::open(&profile, ask) => Arc::new(c?),
            // The tab was closed while connecting.
            _ = async { while !rx.is_closed() || !rx.is_empty() { tokio::time::sleep(Duration::from_millis(200)).await } } => return Ok(()),
        };
        // With it the password, which isn't needed any more.
        drop(profile);
        self.server.connect(&conn);
        let _windows = Windows(conn.clone());
        let WindowSize { num_cols, num_lines, .. } = *self.size.lock().unwrap();
        let (mut out, input) = conn.shell(num_cols.into(), num_lines.into()).await?;
        self.shared.lock().unwrap().status = Status::Open;
        (self.wake)();
        // Dropped, and so stopped, together with this function.
        let mut helpers = tokio::task::JoinSet::new();
        let (shared, wake) = (self.shared.clone(), self.wake.clone());
        let say = Arc::new(move |text: &str, on| {
            let notice = &mut shared.lock().unwrap().notice;
            if on {
                *notice = Some((text.to_owned(), true));
            } else if notice.as_ref().is_some_and(|n| n.0 == text) {
                *notice = None;
            }
            wake();
        });
        helpers.spawn(forward::run(conn.clone(), self.rules.clone(), self.ports.clone(), say));
        helpers.spawn({
            let (conn, watched, shared, wake) = (conn.clone(), self.watched.clone(), self.shared.clone(), self.wake.clone());
            async move {
                let set = |load| {
                    shared.lock().unwrap().load = load;
                    wake();
                };
                let _ = stats::monitor(&conn, watched, |s| set(Load::Known(Box::new(s)))).await;
                set(Load::Unknown);
            }
        });
        let mut parser = Processor::<StdSyncHandler>::new();
        loop {
            tokio::select! {
                msg = out.wait() => match msg {
                    Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                        parser.advance(&mut *self.term.lock(), &data);
                        (self.wake)();
                    }
                    Some(ChannelMsg::Close) | None => return Ok(()),
                    _ => {}
                },
                // A program that began a synchronized update and never ended it.
                _ = tokio::time::sleep(Duration::from_millis(150)), if parser.sync_bytes_count() > 0 => {
                    parser.stop_sync(&mut *self.term.lock());
                    (self.wake)();
                }
                cmd = rx.recv() => match cmd {
                    None => return Ok(()),
                    Some(Cmd::Input(b)) => input.data_bytes(b).await?,
                    Some(Cmd::Resize(c, r)) => input.window_change(c.into(), r.into(), 0, 0).await?,
                    Some(Cmd::CopyRemote(s)) => self.background(copy_remote(conn.clone(), self.server.clone(), s, self.shared.clone(), self.wake.clone())),
                    Some(Cmd::Upload(f)) => self.background(upload(conn.clone(), self.server.clone(), f, self.shared.clone(), self.wake.clone())),
                },
            }
        }
    }

    fn background(&self, job: impl Future<Output = Result<String>> + Send + 'static) {
        tokio::spawn(report(job, self.shared.clone(), self.wake.clone()));
    }
}

/// Runs a job and tells how it ended.
pub async fn report(job: impl Future<Output = Result<String>>, shared: Arc<Mutex<Shared>>, wake: Wake) {
    let notice = match job.await {
        Ok(s) => (s, false),
        Err(e) if e.to_string() == "cancelled" => ("Cancelled".into(), false),
        Err(e) => (e.to_string(), true),
    };
    shared.lock().unwrap().notice = Some(notice).filter(|n| !n.0.is_empty());
    wake();
}

const NO_DIR: &str = "Can't tell the current folder on the server (this happens inside sudo, for example)";

async fn copy_remote(c: Arc<Connection>, server: Arc<Server>, selected: String, shared: Arc<Mutex<Shared>>, wake: Wake) -> Result<String> {
    let home = server.plain().await?.canonicalize(".").await?;
    let cwd = c.current_dir().await.unwrap_or(None);
    let path = files::resolve(cwd.as_deref(), &home, &selected)
        .ok_or_else(|| if cwd.is_none() { format!("{NO_DIR}. Select a full path instead.") } else { "Select a single file name or path".into() })?;
    offer(server, vec![path], shared, wake).await
}

/// Puts files and folders of the server on the clipboard.
pub async fn offer(server: Arc<Server>, paths: Vec<String>, shared: Arc<Mutex<Shared>>, wake: Wake) -> Result<String> {
    let list: Vec<_> = paths.iter().map(|p| (p.clone(), files::safe_name(Some(files::split(p).1).filter(|n| !n.is_empty()).as_deref().unwrap_or("root")))).collect();
    let (entries, _) = files::walk(&Disk::Server(server.clone()), &list, true).await?;
    let count = entries.iter().filter(|e| !e.meta.dir).count();
    if count == 0 {
        return Err(if paths.len() == 1 { format!("{}: this folder has no files", paths[0]) } else { "These folders have no files".into() }.into());
    }
    let progress = Arc::new(Progress::default());
    progress.total.store(entries.iter().map(|e| e.meta.size).sum(), Relaxed);
    {
        let mut s = shared.lock().unwrap();
        // Offers nobody is downloading are replaced by the new one.
        s.transfers.retain(|t| t.1.active());
        s.transfers.push((if list.len() == 1 { format!("Downloading {}", list[0].1) } else { format!("Downloading {} items", list.len()) }, progress.clone()));
    }
    clip::offer(clip::Offer { entries, server, progress, wake }).await?;
    Ok(match paths.as_slice() {
        [path] if count == 1 => format!("Copied {path}"),
        [path] => format!("Copied {path} ({count} files)"),
        _ => format!("Copied {} items ({count} files)", paths.len()),
    })
}

async fn upload(c: Arc<Connection>, server: Arc<Server>, list: Vec<PathBuf>, shared: Arc<Mutex<Shared>>, wake: Wake) -> Result<String> {
    let dir = c.current_dir().await?.ok_or(NO_DIR)?;
    let list = list.iter().map(|p| Ok((p.to_str().ok_or("a file name is not valid text")?.to_owned(), files::join(&dir, p.file_name().and_then(|n| n.to_str()).ok_or("this item has no name")?)))).collect::<Result<Vec<_>>>()?;
    transfer(Disk::Here, list, Disk::Server(server), dir, false, shared, wake).await
}

/// Copies or moves into the folder `dir`, asks about names that are taken,
/// and shows the progress.
pub async fn transfer(from: Disk, mut list: Vec<(String, String)>, to: Disk, dir: String, cut: bool, shared: Arc<Mutex<Shared>>, wake: Wake) -> Result<String> {
    // Goes on even if the session is closed meanwhile.
    let _connected = [&from, &to].map(|d| match d {
        Disk::Server(s) => s.connection().ok(),
        Disk::Here => None,
    });
    let names = files::taken(&to, &list).await?;
    if !names.is_empty() {
        let (reply, answer) = oneshot::channel();
        shared.lock().unwrap().replace.push_back(Replace { names: names.clone(), dir: dir.clone(), reply });
        wake();
        if answer.await.map_err(|_| "cancelled")? == Taken::Skip {
            list.retain(|(_, to)| !names.contains(&files::split(to).1));
            if list.is_empty() {
                return Err("cancelled".into());
            }
        }
    }
    let progress = Arc::new(Progress::default());
    let verb = match (cut, from.is_here(), to.is_here()) {
        (true, ..) => "Moving",
        (_, true, false) => "Uploading",
        (_, false, true) => "Downloading",
        _ => "Copying",
    };
    shared.lock().unwrap().transfers.push((format!("{verb} to {dir}"), progress.clone()));
    let busy = progress.begin(&dir);
    wake();
    let result = match &from {
        _ if cut => files::shift(&from, &list, &to, &progress).await,
        Disk::Server(s) if from.same(&to) => files::copy_there(s, &list, &progress).await.map(|()| 0),
        _ => files::copy(&from, &list, &to, &progress).await,
    };
    drop(busy);
    shared.lock().unwrap().transfers.retain(|t| !Arc::ptr_eq(&t.1, &progress));
    let skipped = result?;
    let done = match verb { "Moving" => "Moved", "Uploading" => "Uploaded", "Downloading" => "Downloaded", _ => "Copied" };
    let mut text = if list.len() == 1 { format!("{done} 1 item to {dir}") } else { format!("{done} {} items to {dir}", list.len()) };
    if skipped > 0 {
        text += &format!(", without {skipped} links to folders or special files");
    }
    Ok(text)
}
