//! Needs the server from tests/server on 127.0.0.1:2222.
use russh::ChannelMsg;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering::Relaxed}};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use winminal::files::*;
use winminal::forward::{Board, Kind, Rule, State};
use winminal::server::Server;
use winminal::ssh::*;

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("winminal-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn profile(name: &str) -> Profile {
    Profile {
        host: "127.0.0.1".into(),
        port: 2222,
        user: "test".into(),
        password: Some("test".to_string().into()),
        key_file: None,
        cert_file: None,
        use_agent: false,
        x11: None,
        compress: false,
        forwards: vec![],
        known_hosts: temp(name).join("known_hosts"),
    }
}

fn accept() -> Asker {
    Arc::new(|a| match a {
        Ask::HostKey { reply, changed, .. } => drop(reply.send(!changed)),
        Ask::Secret { .. } | Ask::Sudo { .. } | Ask::Note(_) => {}
    })
}

#[tokio::test]
async fn host_key_is_asked_once_and_refusal_stops() {
    let p = profile("hostkey");
    assert!(Connection::open(&p, Arc::new(drop)).await.is_err());
    Connection::open(&p, accept()).await.unwrap();
    // Saved now, so nobody is asked (a dropped question would refuse).
    Connection::open(&p, Arc::new(drop)).await.unwrap();
}

#[tokio::test]
async fn wrong_password_is_refused() {
    let p = Profile { password: Some("no".to_string().into()), ..profile("badpw") };
    assert!(Connection::open(&p, accept()).await.is_err());
}

#[tokio::test]
async fn finds_current_dir_of_nested_shell() {
    let c = Connection::open(&profile("cwd"), accept()).await.unwrap();
    let (mut rx, tx) = c.shell(80, 24).await.unwrap();
    tokio::spawn(async move { while rx.wait().await.is_some() {} });
    tx.data_bytes(&b"mkdir -p '/tmp/a b' && cd '/tmp/a b' && bash\n"[..]).await.unwrap();
    for _ in 0..50 {
        if c.current_dir().await.unwrap().as_deref() == Some("/tmp/a b") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("got {:?}", c.current_dir().await);
}

type Files = (Arc<Connection>, Arc<Server>, Disk);

async fn files(name: &str, user: &str, ask: Asker) -> Files {
    let c = Arc::new(Connection::open(&Profile { user: user.into(), ..profile(name) }, accept()).await.unwrap());
    let s = Server::new(ask);
    s.connect(&c);
    (c, s.clone(), Disk::Server(s))
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// Answers questions about `sudo` with these, one after the other, and counts them.
fn sudo(answers: &'static [&'static str]) -> (Asker, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    (Arc::new(move |a| if let Ask::Sudo { reply, wrong, .. } = a {
        let i = count.fetch_add(1, Relaxed);
        assert_eq!(wrong, i > 0);
        if let Some(p) = answers.get(i) {
            let _ = reply.send(p.to_string().into());
        }
    }), n)
}

#[tokio::test]
async fn folder_round_trip() {
    let (c, _, server) = files("files", "test", Arc::new(drop)).await;
    let remote = format!("/tmp/rt-{}", std::process::id());
    server.make_dir(&remote).await.unwrap();
    assert!(server.make_dir(&remote).await.is_err());
    let local = temp("tree").join("папка");
    std::fs::create_dir_all(local.join("sub/empty")).unwrap();
    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    std::fs::write(local.join("sub/big.bin"), &big).unwrap();
    std::fs::write(local.join("zero"), b"").unwrap();
    std::fs::File::options().write(true).open(local.join("zero")).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
    for i in 0..300 {
        std::fs::write(local.join(format!("small{i}")), format!("{i}")).unwrap();
    }
    let size = 20_000_000 + (0..300).map(|i| i.to_string().len() as u64).sum::<u64>();

    let p = Arc::new(Progress::default());
    let up = pairs(&[(local.to_str().unwrap(), &format!("{remote}/папка"))]);
    assert!(taken(&server, &up).await.unwrap().is_empty());
    let t = std::time::Instant::now();
    assert_eq!(copy(&Disk::Here, &up, &server, &p).await.unwrap(), 0);
    println!("upload {:.0} MB/s", 20.0 / t.elapsed().as_secs_f64());
    assert_eq!((p.done.load(Relaxed), p.total.load(Relaxed)), (size, size));
    assert_eq!(taken(&server, &up).await.unwrap(), ["папка"]);
    assert_eq!(c.exec(&format!("stat -c %Y {remote}/папка/zero; ls -R {remote} | grep -c part")).await.unwrap(), "1000000000\n0\n");

    // And back, with a link to a folder that is left out and one to a file.
    c.exec(&format!("cd {remote}/папка && ln -s sub dirlink && ln -s zero filelink && ln -s nowhere broken && mkfifo pipe && echo x > 'a:b'")).await.unwrap();
    let (_, list) = server.list(&format!("{remote}/папка")).await.unwrap();
    let find = |n: &str| list.iter().find(|e| e.name == n).unwrap();
    assert!(find("dirlink").meta.dir && find("dirlink").link.as_deref() == Some("sub"));
    assert!(find("filelink").meta.file && !find("broken").meta.file);
    let back = temp("back").join("folder");
    let t = std::time::Instant::now();
    let down = pairs(&[(&format!("{remote}/папка"), back.to_str().unwrap())]);
    assert_eq!(copy(&server, &down, &Disk::Here, &Arc::default()).await.unwrap(), 3);
    println!("download {:.0} MB/s", 20.0 / t.elapsed().as_secs_f64());
    assert!(std::fs::read(back.join("sub/big.bin")).unwrap() == big);
    assert!(back.join("sub/empty").is_dir() && back.join("filelink").is_file() && back.join("a_b").is_file());
    assert_eq!(std::fs::read_to_string(back.join("small299")).unwrap(), "299");
    // Something was left out, so moving must not delete it.
    assert!(shift(&server, &down, &Disk::Here, &Arc::default()).await.is_err());
    assert!(server.exists(&format!("{remote}/папка/dirlink")).await.unwrap());

    // Replacing keeps the mode; cancelling leaves neither damage nor leftovers.
    let file = pairs(&[(local.join("sub/big.bin").to_str().unwrap(), &format!("{remote}/big.bin"))]);
    c.exec(&format!("echo old > {remote}/big.bin; chmod 750 {remote}/big.bin")).await.unwrap();
    let stop = Arc::new(Progress::default());
    let (cancel, disk) = (stop.clone(), server.clone());
    let copying = tokio::spawn(async move { copy(&Disk::Here, &file, &disk, &cancel).await.map_err(|e| e.to_string()) });
    while stop.done.load(Relaxed) == 0 {
        tokio::task::yield_now().await;
    }
    stop.cancel.store(true, Relaxed);
    assert_eq!(copying.await.unwrap().unwrap_err(), "cancelled");
    let ls = c.exec(&format!("cat {remote}/big.bin; ls {remote} | grep -c part")).await.unwrap();
    assert_eq!(ls, "old\n0\n");
    let file = pairs(&[(local.join("sub/big.bin").to_str().unwrap(), &format!("{remote}/big.bin"))]);
    copy(&Disk::Here, &file, &server, &p).await.unwrap();
    assert_eq!(c.exec(&format!("stat -c '%a %s' {remote}/big.bin")).await.unwrap(), "750 20000000\n");

    // Deleting follows no links.
    c.exec(&format!("mkdir {remote}/keep; touch {remote}/keep/me; ln -s {remote}/keep {remote}/папка/out; ln -s {remote}/keep {remote}/top")).await.unwrap();
    server.remove(&[format!("{remote}/папка"), format!("{remote}/top")], &Arc::default()).await.unwrap();
    assert_eq!(c.exec(&format!("ls {remote}; ls {remote}/keep")).await.unwrap(), "big.bin\nkeep\nme\n");
}

#[tokio::test]
async fn copies_and_moves_inside_the_server() {
    let (c, s, server) = files("inside", "test", Arc::new(drop)).await;
    let d = format!("/tmp/in-{}", std::process::id());
    c.exec(&format!("mkdir -p {d}/a/x {d}/b/x; echo 1 > {d}/a/x/one; echo 2 > {d}/b/x/two; echo q > \"{d}/a/it's; \\$(touch bad)\"")).await.unwrap();
    let p = Arc::new(Progress::default());
    // Folders are merged, strange names are only names.
    copy_there(&s, &[(format!("{d}/a/x"), format!("{d}/b/x")), (format!("{d}/a/it's; $(touch bad)"), format!("{d}/b/it's; $(touch bad)"))], &p).await.unwrap();
    assert_eq!(c.exec(&format!("cd {d}/b; ls . x")).await.unwrap(), ".:\nit's; $(touch bad)\nx\n\nx:\none\ntwo\n");
    shift(&server, &[(format!("{d}/a/x"), format!("{d}/moved"))], &server, &p).await.unwrap();
    assert_eq!(c.exec(&format!("ls {d} {d}/a {d}/moved")).await.unwrap(), format!("{d}:\na\nb\nmoved\n\n{d}/a:\nit's; $(touch bad)\n\n{d}/moved:\none\n"));
    assert!(server.rename(&format!("{d}/moved"), &format!("{d}/b")).await.is_err());
    server.rename(&format!("{d}/moved"), &format!("{d}/c")).await.unwrap();
    assert!(server.exists(&format!("{d}/c/one")).await.unwrap());
}

/// The same with both kinds of `sudo`.
#[tokio::test]
async fn sudo_is_asked_for_only_when_needed() {
    tokio::join!(with_sudo("test"), with_sudo("rust"));
}

async fn with_sudo(user: &str) {
    let (ask, asked) = sudo(&["wrong", "test"]);
    let (c, s, server) = files(&format!("sudo-{user}"), user, ask).await;
    let d = format!("/etc/w-{user}-{}", std::process::id());
    let home = format!("/home/{user}");
    server.write(&format!("{home}/mine"), b"1").await.unwrap();
    assert_eq!(asked.load(Relaxed), 0);
    assert!(!s.has_root());
    server.make_dir(&d).await.unwrap();
    assert_eq!(asked.load(Relaxed), 2);
    assert!(s.has_root());
    // Changing a file of root keeps the owner and the permissions, and a link stays one.
    server.write(&format!("{d}/conf"), b"old").await.unwrap();
    s.command(&d, &format!("chmod 640 {d}/conf; chgrp daemon {d}/conf; ln -s conf {d}/link")).await.unwrap();
    let big = vec![b'x'; 300_000];
    server.write(&format!("{d}/link"), &big).await.unwrap();
    assert!(server.read(&format!("{d}/conf"), 1 << 20).await.unwrap() == big);
    let look = c.exec(&format!("stat -c '%U %G %a %F' {d}/conf {d}/link; stat -c %U {home}/mine")).await.unwrap();
    assert_eq!(look, format!("root daemon 640 regular file\nroot root 777 symbolic link\n{user}\n"));
    // A file of root in a folder of one's own doesn't change its owner either.
    s.command(&d, &format!("cp {d}/conf {home}/theirs; chown root:root {home}/theirs")).await.unwrap();
    server.write(&format!("{home}/theirs"), b"new").await.unwrap();
    assert_eq!(c.exec(&format!("stat -c '%U %s' {home}/theirs")).await.unwrap(), "root 3\n");
    // Copying there and deleting; new files at home still belong to the person.
    copy_there(&s, &[(format!("{home}/mine"), format!("{d}/mine"))], &Progress::default()).await.unwrap();
    server.write(&format!("{home}/more"), b"1").await.unwrap();
    assert_eq!(c.exec(&format!("stat -c %U {home}/more")).await.unwrap(), format!("{user}\n"));
    server.remove(std::slice::from_ref(&d), &Arc::default()).await.unwrap();
    assert!(!server.exists(&d).await.unwrap());
    assert_eq!(asked.load(Relaxed), 2);
    // Given up: the next time the password is asked for again.
    s.give_up_root().await;
    assert!(!s.has_root());
}

#[tokio::test]
async fn refused_sudo_changes_nothing() {
    // One "no" is enough for all files of a copy.
    let (ask, asked) = sudo(&[]);
    let (_c, _, server) = files("nosudo", "test", ask).await;
    let dir = temp("many");
    let list: Vec<_> = (0..20).map(|i| {
        let f = dir.join(format!("f{i}"));
        std::fs::write(&f, "x").unwrap();
        (f.to_str().unwrap().to_owned(), format!("/etc/f{i}"))
    }).collect();
    let e = copy(&Disk::Here, &list, &server, &Arc::default()).await.unwrap_err();
    assert_eq!((e.to_string().as_str(), asked.load(Relaxed)), ("cancelled", 1));
    // Someone who isn't allowed to is told so.
    let (ask, _) = sudo(&["test"]);
    let (_c, _, server) = files("notallowed", "nobody2", ask).await;
    let e = server.write("/etc/no", b"").await.unwrap_err().to_string();
    assert!(e.contains("sudo doesn't work") && e.contains("sudoers"), "{e}");
}

/// Counts what really goes over the network.
#[tokio::test]
async fn compression_shrinks_traffic() {
    let mut sizes = vec![];
    for compress in [false, true] {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let relay = tokio::spawn(async move {
            let mut a = l.accept().await.unwrap().0;
            let mut b = tokio::net::TcpStream::connect("127.0.0.1:2222").await.unwrap();
            tokio::io::copy_bidirectional(&mut a, &mut b).await.map(|n| n.1).unwrap_or(0)
        });
        let c = Connection::open(&Profile { port, compress, ..profile("zip") }, accept()).await.unwrap();
        let out = c.exec("yes 0123456789 | head -c 20000000").await.unwrap();
        assert!(out.len() == 20_000_000 && out.starts_with("0123456789\n0123"));
        c.handle.disconnect(russh::Disconnect::ByApplication, "", "").await.unwrap();
        drop(c);
        sizes.push(relay.await.unwrap());
    }
    assert!(sizes[0] > 20_000_000 && sizes[1] < 1_000_000, "{sizes:?}");
}

/// A window kept its connection, and so its program, alive after the session.
#[tokio::test]
async fn windows_close_with_the_session() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let display = l.local_addr().unwrap().port() - 6000;
    let p = Profile { x11: Some(Screen::Own(display)), ..profile("closing") };
    let rt = tokio::runtime::Handle::current();
    let s = winminal::session::Session::start(&rt, p, 100, 0, Arc::new(|| {}));
    for _ in 0..50 {
        if let Some(Ask::HostKey { reply, .. }) = s.shared.lock().unwrap().asks.pop_front() { let _ = reply.send(true); }
        if s.shared.lock().unwrap().status == winminal::session::Status::Open { break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    s.send(winminal::session::Cmd::Input(b"exec -a closing-test xclock\n".to_vec()));
    let mut x = tokio::time::timeout(Duration::from_secs(5), l.accept()).await.unwrap().unwrap().0;
    let watcher = Connection::open(&profile("closing2"), accept()).await.unwrap();
    let count = "pgrep -fc '^closing-tes[t]'";
    assert_eq!(watcher.exec(count).await.unwrap().trim(), "1");
    drop(s);
    let mut rest = vec![];
    let closed = tokio::time::timeout(Duration::from_secs(5), x.read_to_end(&mut rest)).await;
    assert!(closed.is_ok(), "the window stayed open");
    for _ in 0..30 {
        if watcher.exec(count).await.unwrap().trim() == "0" { return; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the program is still running");
}

/// Files in the clipboard keep the connection, but not its windows.
#[tokio::test]
async fn windows_close_while_the_connection_stays() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let display = l.local_addr().unwrap().port() - 6000;
    let c = Connection::open(&Profile { x11: Some(Screen::Own(display)), ..profile("staying") }, accept()).await.unwrap();
    let (mut rx, tx) = c.shell(80, 24).await.unwrap();
    tokio::spawn(async move { while rx.wait().await.is_some() {} });
    tx.data_bytes(&b"(exec -a staying-test xclock) &\n"[..]).await.unwrap();
    let _window = tokio::time::timeout(Duration::from_secs(5), l.accept()).await.unwrap().unwrap();
    let count = "pgrep -fc '^staying-tes[t]'";
    assert_eq!(c.exec(count).await.unwrap().trim(), "1");
    c.close_windows();
    for _ in 0..30 {
        if c.exec(count).await.unwrap().trim() == "0" { return; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the program is still running");
}

#[tokio::test]
async fn x11_reaches_local_display_without_cookie() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let display = l.local_addr().unwrap().port() - 6000;
    let c = Connection::open(&Profile { x11: Some(Screen::Own(display)), ..profile("x11") }, accept()).await.unwrap();
    let (mut rx, tx) = c.shell(80, 24).await.unwrap();
    tx.data_bytes(&b"xdpyinfo; echo code=$?\n"[..]).await.unwrap();
    let mut out = String::new();
    let (mut x, _) = loop {
        tokio::select! {
            r = l.accept() => break r.unwrap(),
            m = rx.wait() => if let Some(ChannelMsg::Data { data }) = m { out.push_str(&String::from_utf8_lossy(&data)) },
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("no X11 client: {out}"),
        }
    };
    let mut head = [0u8; 12];
    x.read_exact(&mut head).await.unwrap();
    assert_eq!((head[0], &head[6..10]), (b'l', &[0u8; 4][..]));
    // Answer "refused" with a reason, and expect the remote client to show it.
    x.write_all(&[0, 4, 11, 0, 0, 0, 1, 0]).await.unwrap();
    x.write_all(b"nope").await.unwrap();
    while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(10), rx.wait()).await {
        if let ChannelMsg::Data { data } = m { out.push_str(&String::from_utf8_lossy(&data)); }
        if out.contains("nope") { return; }
    }
    panic!("{out}");
}

/// Logs in with a key from the test server, without any password.
async fn key_login(name: &str, secret: Option<&'static str>) {
    let dir = temp(name);
    let (_c, _, disk) = files(name, "test", accept()).await;
    for f in [name.to_owned(), format!("{name}-cert.pub")] {
        if let Ok(b) = disk.read(&format!("/keys/{f}"), 1 << 20).await {
            std::fs::write(dir.join(f), b).unwrap();
        }
    }
    let p = Profile { password: None, key_file: Some(dir.join(name)), ..profile(name) };
    let ask: Asker = Arc::new(move |a| {
        if let (Ask::Secret { title, reply, .. }, Some(s)) = (a, secret) {
            assert!(title.contains("Passphrase"), "asked for {title}");
            let _ = reply.send(vec![s.into()]);
        }
    });
    let c = Connection::open(&p, ask).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(c.exec("whoami").await.unwrap(), "test\n");
}

#[tokio::test]
async fn logs_in_with_keys_and_certificate() {
    tokio::join!(
        key_login("plain", None),
        key_login("rsa", None),
        key_login("locked", Some("secret")),
        key_login("plain.ppk", None),
        key_login("signed", None),
    );
}

#[tokio::test]
async fn asks_for_user_and_password_after_connecting() {
    let p = Profile { user: "".into(), password: None, ..profile("login") };
    let ask: Asker = Arc::new(|a| match a {
        Ask::HostKey { reply, .. } => drop(reply.send(true)),
        Ask::Note(_) | Ask::Sudo { .. } => {}
        Ask::Secret { prompts, reply, .. } => {
            assert_eq!(prompts.len(), 2);
            let _ = reply.send(vec!["test".into(), "test".into()]);
        }
    });
    let c = Connection::open(&p, ask).await.unwrap();
    assert_eq!(c.exec("whoami").await.unwrap(), "test\n");
}

#[tokio::test]
async fn reports_server_load_only_while_watched() {
    let c = Connection::open(&profile("load"), accept()).await.unwrap();
    let (watch, watched) = tokio::sync::watch::channel(false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move { winminal::stats::monitor(&c, watched, |s| drop(tx.send(s))).await.map_err(|e| e.to_string()) });
    assert!(tokio::time::timeout(Duration::from_millis(500), rx.recv()).await.is_err());
    watch.send(true).unwrap();
    let first = rx.recv().await.unwrap();
    assert!(first.total > 0 && first.available > 0 && first.cpu.is_empty());
    assert!(first.disks.iter().any(|d| d.mount == "/"), "{:?}", first.disks);
    let second = rx.recv().await.unwrap();
    assert!(second.cpu.len() > 1 && second.uptime > first.uptime && !second.disks.is_empty());
}

#[tokio::test]
async fn tells_when_there_is_no_x_server() {
    // Nothing listens on this port any more.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ask: Asker = Arc::new(move |a| match a {
        Ask::HostKey { reply, .. } => drop(reply.send(true)),
        Ask::Note(text) => drop(tx.send(text)),
        Ask::Secret { .. } | Ask::Sudo { .. } => {}
    });
    let c = Connection::open(&Profile { x11: Some(Screen::Own(port - 6000)), ..profile("nox") }, ask).await.unwrap();
    let (mut out, input) = c.shell(80, 24).await.unwrap();
    tokio::spawn(async move { while out.wait().await.is_some() {} });
    input.data_bytes(&b"xdpyinfo\n"[..]).await.unwrap();
    let note = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
    assert!(note.contains("no X server"), "{note}");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn rule(kind: Kind, listen: impl ToString, to: impl ToString) -> Rule {
    Rule { kind, listen: listen.to_string(), to: to.to_string() }
}

struct Ports {
    c: Arc<Connection>,
    rules: tokio::sync::watch::Sender<Vec<Rule>>,
    board: Board,
    said: Arc<std::sync::Mutex<Vec<(String, bool)>>>,
    task: tokio::task::JoinHandle<()>,
}

async fn ports(name: &str, list: Vec<Rule>) -> Ports {
    let c = Arc::new(Connection::open(&profile(name), accept()).await.unwrap());
    let (rules, rx) = tokio::sync::watch::channel(list);
    let (board, said) = (Board::default(), Arc::new(std::sync::Mutex::new(vec![])));
    let log = said.clone();
    let say = Arc::new(move |s: &str, on| log.lock().unwrap().push((s.to_owned(), on)));
    let task = tokio::spawn(winminal::forward::run(c.clone(), rx, board.clone(), say));
    Ports { c, rules, board, said, task }
}

impl Ports {
    /// Waits until every rule is ready or has a problem.
    async fn settled(&self) -> Vec<State> {
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let b = self.board.lock().unwrap();
            if b.len() == self.rules.borrow().len() && b.iter().all(|r| r.1.ready || r.1.problem.is_some()) {
                return b.iter().map(|r| r.1.clone()).collect();
            }
        }
        panic!("{:?}", self.board.lock().unwrap());
    }
}

/// An echo server on this computer.
async fn echo() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = w.shutdown().await;
            });
        }
    });
    port
}

/// Sends everything, ends its side, and expects all of it back.
async fn round_trip(mut s: tokio::net::TcpStream, data: Vec<u8>) {
    let (mut r, mut w) = s.split();
    let mut got = vec![];
    let send = async { w.write_all(&data).await.unwrap(); w.shutdown().await.unwrap() };
    tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(send, r.read_to_end(&mut got)) }).await.expect("stuck").1.unwrap();
    assert!(got == data, "sent {}, got {}", data.len(), got.len());
}

/// Out through a port here to a port of the server that leads back: both
/// directions at once, many connections, big data, ends of streams.
#[tokio::test]
async fn forwards_ports_both_ways() {
    let (here, there) = (free_port(), free_port());
    let p = ports("ports", vec![rule(Kind::Remote, there, echo().await), rule(Kind::Local, here, format!("localhost:{there}"))]).await;
    assert!(p.settled().await.iter().all(|s| s.ready), "{:?}", p.said);
    // Only the server itself may connect to its port.
    let list = p.c.exec("cat /proc/net/tcp").await.unwrap();
    assert!(list.contains(&format!("0100007F:{there:04X}")) && !list.contains(&format!("00000000:{there:04X}")));

    // One that nobody reads must not stop the others.
    let mut stuck = tokio::net::TcpStream::connect(("127.0.0.1", here)).await.unwrap();
    let junk = vec![1u8; 1 << 20];
    let _ = tokio::time::timeout(Duration::from_secs(2), async { loop { stuck.write_all(&junk).await.unwrap() } }).await;

    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let t = std::time::Instant::now();
    round_trip(tokio::net::TcpStream::connect(("127.0.0.1", here)).await.unwrap(), big).await;
    println!("forwarded twice there and back {:.0} MB/s", 20.0 / t.elapsed().as_secs_f64());
    let many = (0..50u8).map(|i| tokio::spawn(async move {
        round_trip(tokio::net::TcpStream::connect(("127.0.0.1", here)).await.unwrap(), vec![i; 10_000]).await
    }));
    for m in many.collect::<Vec<_>>() { m.await.unwrap(); }
    assert!(p.said.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ports_change_and_stop_with_the_session() {
    let (here, there) = (free_port(), free_port());
    let local = rule(Kind::Local, here, 22);
    let p = ports("ports2", vec![local.clone(), rule(Kind::Remote, there, 1)]).await;
    assert!(p.settled().await.iter().all(|s| s.ready), "{:?}", p.said);
    let mut greeting = [0; 7];
    let mut open = tokio::net::TcpStream::connect(("127.0.0.1", here)).await.unwrap();
    open.read_exact(&mut greeting).await.unwrap();
    assert_eq!(&greeting, b"SSH-2.0");

    // The same port with another target; the untouched one keeps its connection.
    let to = echo().await;
    p.rules.send(vec![local, rule(Kind::Remote, there, to)]).unwrap();
    assert!(p.settled().await.iter().all(|s| s.ready), "{:?}", p.said);
    let ask = format!("exec 3<>/dev/tcp/localhost/{there} && echo hi >&3 && head -1 <&3");
    assert_eq!(p.c.exec(&format!("bash -c '{ask}'")).await.unwrap(), "hi\n");
    assert_eq!(p.board.lock().unwrap()[0].1.open, 1);

    // The connection stays, for example while files are being copied.
    p.task.abort();
    assert!(tokio::time::timeout(Duration::from_secs(5), open.read_to_end(&mut vec![])).await.is_ok());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", here)).await.is_err());
    assert_eq!(p.c.exec(&format!("bash -c '{ask}' 2>/dev/null; echo $?")).await.unwrap(), "1\n");
}

#[tokio::test]
async fn tells_about_problems_with_ports() {
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (busy, here, there) = (taken.local_addr().unwrap().port(), free_port(), free_port());
    let p = ports("ports3", vec![
        rule(Kind::Local, busy, 22),
        rule(Kind::Remote, 22, 22),
        rule(Kind::Local, here, 1),
        rule(Kind::Remote, there, 1),
    ]).await;
    let s = p.settled().await;
    assert!(s[0].problem.as_ref().unwrap().contains("in use on this computer"), "{s:?}");
    assert!(s[1].problem.as_ref().unwrap().contains("refused to open port 22"), "{s:?}");
    assert!(s[2].ready && s[3].ready, "{s:?}");
    for _ in 0..2 {
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", here)).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut vec![])).await.is_ok());
    }
    p.c.exec(&format!("bash -c 'exec 3<>/dev/tcp/localhost/{there} && head -1 <&3'")).await.unwrap();
    let said: Vec<String> = p.said.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    let count = |t: &str| said.iter().filter(|s| s.contains(t)).count();
    assert_eq!((count("server can't connect to localhost:1"), count("computer can't connect to localhost:1")), (1, 1), "{said:?}");
    // It is taken as soon as it becomes free.
    drop(taken);
    for _ in 0..120 {
        if p.board.lock().unwrap()[0].1.ready {
            assert!(p.said.lock().unwrap().iter().any(|s| !s.1 && s.0.contains("in use on this computer")));
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never tried again");
}

#[tokio::test]
async fn curl_goes_through_the_proxy() {
    let (proxy, there) = (free_port(), free_port());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let _ = s.read(&mut [0; 1000]).await;
            let _ = s.write_all(b"HTTP/1.0 200 OK\r\n\r\nfrom here").await;
        }
    });
    // The site exists only on the server, where its port leads back here.
    let p = ports("proxy", vec![rule(Kind::Dynamic, proxy, ""), rule(Kind::Remote, there, site)]).await;
    assert!(p.settled().await.iter().all(|s| s.ready), "{:?}", p.said);
    for (scheme, port, code) in [("socks5", there, 0), ("socks5h", there, 0), ("socks4", there, 0), ("socks4a", there, 0), ("socks5h", 1, 97)] {
        let out = tokio::process::Command::new("curl")
            .args(["-sS", "--noproxy", "", "-m", "10", "-x", &format!("{scheme}://127.0.0.1:{proxy}"), &format!("http://127.0.0.1:{port}/")])
            .output().await.unwrap();
        assert_eq!(out.status.code(), Some(code), "{scheme}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout, if code == 0 { &b"from here"[..] } else { b"" }, "{scheme}");
    }
}
