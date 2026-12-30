//! Files and folders on this computer and on servers: listing, copying, deleting.
use crate::server::{Server, quote};
use crate::ssh::Result;
use futures_util::StreamExt;
use russh_sftp::protocol::OpenFlags;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    work: Mutex<Work>,
}

#[derive(Default)]
struct Work {
    /// Files being copied right now, and when the last one ended.
    open: usize,
    ended: Option<Instant>,
    /// Files copied since the count began.
    seen: HashSet<String>,
}

/// Held while a file is being copied.
pub struct Busy(Arc<Progress>);

impl Drop for Busy {
    fn drop(&mut self) {
        let mut w = self.0.work.lock().unwrap();
        w.open -= 1;
        w.ended = Some(Instant::now());
    }
}

impl Progress {
    /// Explorer may skip files, stop halfway or paste again, and never tells.
    /// So the bytes alone don't show whether a copy is still going on.
    pub fn begin(self: &Arc<Self>, file: &str) -> Busy {
        let mut w = self.work.lock().unwrap();
        w.open += 1;
        if !w.seen.insert(file.to_owned()) {
            // The same file once more: this is another paste.
            w.seen = HashSet::from([file.to_owned()]);
            self.done.store(0, Relaxed);
        }
        Busy(self.clone())
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Relaxed) { Err("cancelled".into()) } else { Ok(()) }
    }

    pub fn active(&self) -> bool {
        self.active_at(Instant::now())
    }

    fn active_at(&self, now: Instant) -> bool {
        let w = self.work.lock().unwrap();
        // There is a short pause before the next file of a folder.
        let pause = self.done.load(Relaxed) < self.total.load(Relaxed)
            && w.ended.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2));
        (w.open > 0 || pause) && !self.cancel.load(Relaxed)
    }
}

/// What is known about a file or folder; for a link, about what it leads to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meta {
    pub dir: bool,
    /// Neither: a device, a socket, a broken link.
    pub file: bool,
    pub size: u64,
    /// Changed, in seconds since 1970.
    pub time: Option<i64>,
    /// Permissions on a server.
    pub mode: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub meta: Meta,
    /// Where a link leads to.
    pub link: Option<String>,
    pub hidden: bool,
}

/// Where files are: on this computer or on the server of a session.
#[derive(Clone)]
pub enum Disk {
    Here,
    Server(Arc<Server>),
}

/// Turns text selected in the terminal into a full path.
pub fn resolve(cwd: Option<&str>, home: &str, selected: &str) -> Option<String> {
    let mut s = selected.trim();
    for q in ['\'', '"'] {
        if let Some(inner) = s.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            s = inner;
        }
    }
    if s.is_empty() || s.contains(['\n', '\0']) {
        return None;
    }
    if s == "~" {
        return Some(home.to_owned());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return Some(join(home, rest));
    }
    if s.starts_with('/') {
        return Some(s.to_owned());
    }
    Some(join(cwd?, s))
}

/// `/` also works on Windows, except at the end of a drive letter.
pub fn join(dir: &str, name: &str) -> String {
    match dir {
        // The list of drives.
        "" if cfg!(windows) => name.to_owned(),
        _ if cfg!(windows) && dir.contains('\\') => format!("{}\\{name}", dir.trim_end_matches('\\')),
        _ => format!("{}/{name}", dir.trim_end_matches('/')),
    }
}

/// The folder something is in, and its name there.
pub fn split(path: &str) -> (String, String) {
    let sep = |c| c == '/' || cfg!(windows) && c == '\\';
    let p = path.trim_end_matches(sep);
    match p.rfind(sep) {
        Some(0) => ("/".into(), p[1..].into()),
        // The root of a drive needs its backslash.
        Some(i) if p[..i].ends_with(':') => (p[..=i].into(), p[i + 1..].into()),
        Some(i) => (p[..i].into(), p[i + 1..].into()),
        None => (String::new(), p.into()),
    }
}

/// A server controls these names, so they must not escape the target folder.
pub fn safe_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c < ' ' || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    if s.ends_with(['.', ' ']) {
        s.pop();
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if device || s.is_empty() {
        s.insert(0, '_');
    }
    s
}

/// The folder above; None at the top.
pub fn parent(path: &str) -> Option<String> {
    if path.is_empty() || path == "/" {
        return None;
    }
    let (dir, _) = split(path);
    // The computer of a network folder isn't a folder itself.
    Some(if dir.starts_with(r"\\") && !dir[2..].contains('\\') { String::new() } else { dir })
}

/// Date and time in the time zone of this computer.
pub fn local_time(t: i64) -> String {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{Foundation::FILETIME, System::Time::*};
        let n = t.saturating_mul(10_000_000).saturating_add(116_444_736_000_000_000).max(0) as u64;
        let file = FILETIME { dwLowDateTime: n as u32, dwHighDateTime: (n >> 32) as u32 };
        let (mut utc, mut s) = (std::mem::zeroed(), std::mem::zeroed());
        if FileTimeToSystemTime(&file, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut s) == 0 {
            return String::new();
        }
        format!("{}-{:02}-{:02} {:02}:{:02}", s.wYear, s.wMonth, s.wDay, s.wHour, s.wMinute)
    }
    // Development: UTC is enough.
    #[cfg(not(windows))]
    {
        let (days, s) = (t.div_euclid(86400) + 719_468, t.rem_euclid(86400));
        let era = days.div_euclid(146_097);
        let doe = days.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
        format!("{}-{m:02}-{d:02} {:02}:{:02}", yoe + era * 400 + i64::from(m <= 2), s / 3600, s / 60 % 60)
    }
}

/// Like `ls`: "rwxr-xr-x".
pub fn rights(mode: u32) -> String {
    (0..9).map(|i| {
        let special = mode >> (11 - i / 3) & 1 == 1 && i % 3 == 2;
        let on = mode >> (8 - i) & 1 == 1;
        match (special, on, i) {
            (true, true, 8) => 't',
            (true, false, 8) => 'T',
            (true, true, _) => 's',
            (true, false, _) => 'S',
            (_, true, _) => ['r', 'w', 'x'][i % 3],
            _ => '-',
        }
    }).collect()
}

impl Disk {
    pub fn is_here(&self) -> bool {
        matches!(self, Self::Here)
    }

    /// The same files, so moving doesn't need copying.
    pub fn same(&self, o: &Self) -> bool {
        match (self, o) {
            (Self::Here, Self::Here) => true,
            (Self::Server(a), Self::Server(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Lists a folder; "" stands for the home folder on a server and for the
    /// drives on Windows. Returns the full path as well.
    pub async fn list(&self, dir: &str) -> Result<(String, Vec<Entry>)> {
        match self {
            Self::Here => {
                let dir = dir.to_owned();
                tokio::task::spawn_blocking(move || list_here(dir)).await?
            }
            Self::Server(s) => {
                let dir = if dir.is_empty() { "." } else { dir };
                let dir = s.run(dir, |s| async move { s.canonicalize(dir).await }).await?;
                let list = s.list(&dir).await?.into_iter().map(|(name, meta, link)| Entry { hidden: name.starts_with('.'), name, meta, link });
                Ok((dir, list.collect()))
            }
        }
    }

    /// None if there is nothing.
    pub async fn meta(&self, path: &str) -> Result<Option<Meta>> {
        match self {
            Self::Here => match tokio::fs::metadata(path).await {
                Ok(m) => Ok(Some(meta_here(&m))),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(here(path, e)),
            },
            Self::Server(s) => s.meta(path).await,
        }
    }

    pub async fn exists(&self, path: &str) -> Result<bool> {
        match self {
            Self::Here => match tokio::fs::symlink_metadata(path).await {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
                Err(e) => Err(here(path, e)),
            },
            Self::Server(s) => s.exists(path).await,
        }
    }

    async fn free(&self, path: &str) -> Result<()> {
        if self.exists(path).await? { Err(format!("{path} already exists").into()) } else { Ok(()) }
    }

    pub async fn make_dir(&self, path: &str) -> Result<()> {
        self.free(path).await?;
        match self {
            Self::Here => tokio::fs::create_dir(path).await.map_err(|e| here(path, e)),
            Self::Server(s) => s.run(path, |s| async move { s.create_dir(path).await }).await,
        }
    }

    pub async fn make_file(&self, path: &str) -> Result<()> {
        self.free(path).await?;
        match self {
            Self::Here => tokio::fs::File::create_new(path).await.map(drop).map_err(|e| here(path, e)),
            Self::Server(s) => s.run(path, |s| async move {
                let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
                Ok(s.open_with_flags(path, flags).await?.close().await?)
            }).await,
        }
    }

    /// Gives another name in the same or another folder, never replacing anything.
    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        // Only the case differs: on Windows this is the same file.
        if !(self.is_here() && cfg!(windows) && from.to_lowercase() == to.to_lowercase()) {
            self.free(to).await?;
        }
        match self {
            Self::Here => tokio::fs::rename(from, to).await.map_err(|e| here(from, e)),
            Self::Server(s) => s.run(from, |s| async move { s.rename(from, to).await }).await,
        }
    }

    /// Deletes files and folders with everything inside; links, not what they
    /// lead to. On Windows they go to the recycle bin.
    pub async fn remove(&self, paths: &[String], p: &Arc<Progress>) -> Result<()> {
        match self {
            Self::Here => {
                let paths = paths.to_vec();
                tokio::task::spawn_blocking(move || remove_here(&paths)).await?
            }
            Self::Server(s) => {
                let mut dirs = vec![];
                for path in paths {
                    let m = s.run(path, |s| async move { s.symlink_metadata(path.as_str()).await }).await?;
                    if m.file_type().is_dir() {
                        dirs.push(path.clone());
                    } else {
                        s.run(path, |s| async move { s.remove_file(path.as_str()).await }).await?;
                    }
                }
                // Folders are emptied from the top and removed from the bottom.
                let mut i = 0;
                while i < dirs.len() {
                    p.check()?;
                    let dir = dirs[i].clone();
                    let rows = s.run(&dir, |s| { let dir = &dir; async move { Ok(s.read_dir(dir.as_str()).await?.map(|e| (e.file_name(), e.file_type().is_dir())).collect::<Vec<_>>()) } }).await?;
                    let (sub, files): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.1);
                    each(files, p, |(name, _)| { let path = join(&dir, &name); async move { s.run(&path, |s| { let path = &path; async move { s.remove_file(path.as_str()).await } }).await } }).await?;
                    dirs.extend(sub.into_iter().map(|(name, _)| join(&dir, &name)));
                    i += 1;
                }
                for dir in dirs.iter().rev() {
                    p.check()?;
                    s.run(dir, |s| async move { s.remove_dir(dir.as_str()).await }).await?;
                }
                Ok(())
            }
        }
    }

    /// Reads a whole file; it is an error if there is more than `limit`.
    pub async fn read(&self, path: &str, limit: u64) -> Result<Vec<u8>> {
        let mut out = vec![];
        self.reader(path).await?.take(limit + 1).read_to_end(&mut out).await.map_err(|e| here(path, e))?;
        if out.len() as u64 > limit {
            return Err(format!("{path}: the file is too large").into());
        }
        Ok(out)
    }

    /// Writes a whole file, keeping its owner and permissions.
    pub async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        match self {
            // In place: this keeps links, attributes and who may open it.
            Self::Here => tokio::fs::write(path, data).await.map_err(|e| here(path, e)),
            Self::Server(s) => {
                let mut w = s.writer(path, false).await?;
                match w.file.write_all(data).await {
                    Ok(()) => w.finish(None, None).await,
                    Err(e) => {
                        w.abort().await;
                        Err(here(path, e))
                    }
                }
            }
        }
    }

    pub async fn reader(&self, path: &str) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        Ok(match self {
            Self::Here => Box::new(tokio::fs::File::open(path).await.map_err(|e| here(path, e))?),
            Self::Server(s) => Box::new(s.open(path).await?),
        })
    }
}

fn here(path: &str, e: std::io::Error) -> crate::ssh::Error {
    match e.kind() {
        ErrorKind::PermissionDenied if cfg!(windows) => format!("{path}: Windows doesn't allow this").into(),
        _ => format!("{path}: {e}").into(),
    }
}

fn meta_here(m: &std::fs::Metadata) -> Meta {
    let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    Meta { dir: m.is_dir(), file: m.is_file(), size: if m.is_dir() { 0 } else { m.len() }, time, mode: None }
}

fn list_here(dir: String) -> Result<(String, Vec<Entry>)> {
    #[cfg(windows)]
    if dir.is_empty() {
        let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        let list = (0..26u8).filter(|i| drives >> i & 1 == 1).map(|i| Entry {
            name: format!("{}:\\", (b'A' + i) as char),
            meta: Meta { dir: true, ..Default::default() },
            link: None,
            hidden: false,
        });
        return Ok((dir, list.collect()));
    }
    let dir = match dir.as_str() {
        "" => "/".into(),
        d if cfg!(windows) && d.len() == 2 && d.ends_with(':') => format!("{d}\\"),
        // Also turns "/" around on Windows.
        d => std::path::absolute(d)?.to_str().ok_or("this name is not valid text")?.to_owned(),
    };
    let mut out = vec![];
    for e in std::fs::read_dir(&dir).map_err(|e| here(&dir, e))?.flatten() {
        // Names that aren't valid text can't be shown, and so not used.
        let Ok(name) = e.file_name().into_string() else { continue };
        let Ok(own) = e.metadata() else { continue };
        #[cfg(windows)]
        let hidden = {
            use std::os::windows::fs::MetadataExt;
            // Windows itself doesn't show those that are "system" as well.
            if own.file_attributes() & 6 == 6 {
                continue;
            }
            own.file_attributes() & 2 != 0
        };
        #[cfg(not(windows))]
        let hidden = name.starts_with('.');
        let link = own.is_symlink().then(|| std::fs::read_link(e.path()).map(|p| p.display().to_string()).unwrap_or_default());
        let meta = if link.is_some() { std::fs::metadata(e.path()).unwrap_or(own) } else { own };
        out.push(Entry { name, meta: meta_here(&meta), link, hidden });
    }
    Ok((dir, out))
}

#[cfg(windows)]
fn remove_here(paths: &[String]) -> Result<()> {
    use windows_sys::Win32::UI::Shell::*;
    // Each ends with a zero, the list with one more.
    let list: Vec<u16> = paths.iter().flat_map(|p| p.replace('/', "\\").encode_utf16().chain([0]).collect::<Vec<_>>()).chain([0]).collect();
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = list.as_ptr();
    // Asked already, but not about files that are too big for the recycle bin.
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING) as u16;
    match unsafe { SHFileOperationW(&mut op) } {
        _ if op.fAnyOperationsAborted != 0 => Err("cancelled".into()),
        0 => Ok(()),
        // Windows has shown the reason itself.
        code => Err(format!("Windows couldn't delete everything (error {code})").into()),
    }
}

#[cfg(not(windows))]
fn remove_here(paths: &[String]) -> Result<()> {
    for p in paths {
        if std::fs::symlink_metadata(p)?.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.map_err(|e| here(p, e))?;
    }
    Ok(())
}

/// Many small files spend their time waiting for answers, so several are
/// handled at once. After an error the ones that have begun are finished.
async fn each<T, R: Future<Output = Result<()>>>(list: Vec<T>, p: &Progress, f: impl Fn(T) -> R) -> Result<()> {
    let first = Mutex::new(None);
    futures_util::stream::iter(list).for_each_concurrent(8, |t| async {
        if first.lock().unwrap().is_some() {
            return;
        }
        let r = match p.check() {
            Ok(()) => f(t).await,
            e => e,
        };
        if let Err(e) = r {
            first.lock().unwrap().get_or_insert(e);
        }
    }).await;
    first.into_inner().unwrap().map_or(Ok(()), Err)
}

/// A file or folder on its way from one place to another.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub from: String,
    pub to: String,
    pub meta: Meta,
}

/// Everything to copy, folders before their contents, and how many links to
/// folders were left out: they may form loops.
/// `list` holds sources and their new full paths.
pub async fn walk(disk: &Disk, list: &[(String, String)], to_here: bool) -> Result<(Vec<Item>, usize)> {
    let (mut out, mut skipped) = (vec![], 0);
    for (from, to) in list {
        let meta = disk.meta(from).await?.ok_or_else(|| format!("{from}: no such file or folder"))?;
        out.push(Item { from: from.clone(), to: to.clone(), meta });
    }
    let mut level: Vec<(String, String)> = out.iter().filter(|i| i.meta.dir).map(|i| (i.from.clone(), i.to.clone())).collect();
    while !level.is_empty() {
        let lists = futures_util::stream::iter(level).map(|(from, to)| async move { (disk.list(&from).await, to) }).buffered(8).collect::<Vec<_>>().await;
        level = vec![];
        for (list, to) in lists {
            let (from, list) = list?;
            // Windows ignores case: "A" and "a" would overwrite each other.
            let mut used = HashSet::new();
            for e in list {
                if e.link.is_some() && !e.meta.file || !e.meta.dir && !e.meta.file {
                    skipped += 1;
                    continue;
                }
                let mut name = e.name.clone();
                if to_here {
                    name = safe_name(&name);
                    while !used.insert(name.to_lowercase()) {
                        name.insert(0, '_');
                    }
                }
                let item = Item { from: join(&from, &e.name), to: join(&to, &name), meta: e.meta };
                if e.meta.dir {
                    level.push((item.from.clone(), item.to.clone()));
                }
                out.push(item);
            }
        }
    }
    Ok((out, skipped))
}

/// Copies between two places, replacing files. Each file appears under its
/// real name only once it is complete. Returns how many links were left out.
pub async fn copy(from: &Disk, list: &[(String, String)], to: &Disk, p: &Arc<Progress>) -> Result<usize> {
    let (items, skipped) = walk(from, list, to.is_here()).await?;
    p.total.store(items.iter().map(|i| i.meta.size).sum(), Relaxed);
    let (dirs, files): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| i.meta.dir);
    // Nothing can be in the way inside folders that are new.
    let mut new = HashSet::new();
    for d in &dirs {
        p.check()?;
        let old = if new.contains(&split(&d.to).0) { None } else { to.meta(&d.to).await? };
        match old {
            Some(m) if m.dir => continue,
            Some(_) => return Err(format!("{}: there is a file with this name", d.to).into()),
            None => {}
        }
        match to {
            Disk::Here => tokio::fs::create_dir(&d.to).await.map_err(|e| here(&d.to, e))?,
            Disk::Server(s) => s.run(&d.to, |s| async move { s.create_dir(d.to.as_str()).await }).await?,
        }
        new.insert(d.to.clone());
    }
    let new = &new;
    each(files, p, |i| async move { copy_file(from, &i, to, new.contains(&split(&i.to).0), p).await }).await?;
    Ok(skipped)
}

async fn copy_file(from: &Disk, i: &Item, to: &Disk, fresh: bool, p: &Progress) -> Result<()> {
    let mut src = from.reader(&i.from).await?;
    match to {
        Disk::Here => {
            if tokio::fs::metadata(&i.to).await.is_ok_and(|m| m.is_dir()) {
                return Err(format!("{}: there is a folder with this name", i.to).into());
            }
            let part = format!("{}.winminal-part", i.to);
            let result: Result<()> = async {
                let mut dst = tokio::fs::File::create(&part).await.map_err(|e| here(&i.to, e))?;
                pump(&mut src, &mut dst, i, p).await?;
                dst.flush().await?;
                let file = dst.into_std().await;
                if let Some(t) = i.meta.time.and_then(|t| std::time::UNIX_EPOCH.checked_add(Duration::from_secs(t.try_into().ok()?))) {
                    let _ = file.set_modified(t);
                }
                drop(file);
                tokio::fs::rename(&part, &i.to).await.map_err(|e| here(&i.to, e))
            }
            .await;
            if result.is_err() {
                let _ = tokio::fs::remove_file(&part).await;
            }
            result
        }
        Disk::Server(s) => {
            let mut w = s.writer(&i.to, fresh).await?;
            match pump(&mut src, &mut w.file, i, p).await {
                Ok(()) => w.finish(i.meta.mode.map(|m| m & 0o777), i.meta.time.and_then(|t| t.try_into().ok())).await,
                Err(e) => {
                    w.abort().await;
                    Err(e)
                }
            }
        }
    }
}

async fn pump(src: &mut (impl AsyncRead + Unpin), dst: &mut (impl AsyncWrite + Unpin), i: &Item, p: &Progress) -> Result<()> {
    let mut buf = vec![0u8; i.meta.size.clamp(1, 256 * 1024) as usize];
    loop {
        p.check()?;
        let n = src.read(&mut buf).await.map_err(|e| here(&i.from, e))?;
        if n == 0 {
            return Ok(());
        }
        dst.write_all(&buf[..n]).await.map_err(|e| here(&i.to, e))?;
        p.done.fetch_add(n as u64, Relaxed);
    }
}

/// Moves; within one place without copying where possible.
pub async fn shift(from: &Disk, list: &[(String, String)], to: &Disk, p: &Arc<Progress>) -> Result<usize> {
    if let (Disk::Server(s), true) = (from, from.same(to)) {
        for (a, b) in list {
            p.check()?;
            s.command(a, &place("mv -f", a, b)).await?;
        }
        return Ok(0);
    }
    let mut left = vec![];
    for (a, b) in list {
        // Doesn't work between drives, nor onto a folder that exists.
        if !from.same(to) || tokio::fs::rename(a, b).await.is_err() {
            left.push((a.clone(), b.clone()));
        }
    }
    if left.is_empty() {
        return Ok(0);
    }
    let skipped = copy(from, &left, to, p).await?;
    if skipped > 0 {
        // Deleting now would lose them.
        return Err("Everything was copied except links to folders, so the originals were not deleted".into());
    }
    let old: Vec<_> = left.into_iter().map(|l| l.0).collect();
    from.remove(&old, p).await?;
    Ok(0)
}

/// Copies inside one server, by the server itself.
pub async fn copy_there(s: &Arc<Server>, list: &[(String, String)], p: &Progress) -> Result<()> {
    for (a, b) in list {
        p.check()?;
        s.command(b, &place("cp -a", a, b)).await?;
    }
    Ok(())
}

/// With the same name, folders are given as the target: `cp` and `mv` would
/// put a folder inside an existing one otherwise.
fn place(command: &str, from: &str, to: &str) -> String {
    let (dir, name) = split(to);
    let to = if split(from).1 == name { join(&dir, "") } else { to.to_owned() };
    format!("{command} -- {} {}", quote(from), quote(&to))
}

/// Names from `list` that are taken already.
pub async fn taken(disk: &Disk, list: &[(String, String)]) -> Result<Vec<String>> {
    let names: Vec<String> = list.iter().map(|l| l.1.clone()).collect();
    let found = futures_util::stream::iter(names).map(|to| async move { Ok::<_, crate::ssh::Error>(disk.exists(&to).await?.then(|| split(&to).1)) }).buffered(8);
    Ok(futures_util::TryStreamExt::try_collect::<Vec<_>>(found).await?.into_iter().flatten().collect())
}

/// A name nobody uses yet, for a copy in the same folder.
pub fn copy_name(name: &str, dir: bool, used: impl Fn(&str) -> bool) -> String {
    let (stem, end) = match name.rfind('.').filter(|i| *i > 0 && !dir) {
        Some(i) => name.split_at(i),
        None => (name, ""),
    };
    (1..).map(|n| if n == 1 { format!("{stem} copy{end}") } else { format!("{stem} copy {n}{end}") }).find(|n| !used(n)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_ends_with_the_copy() {
        let p = Arc::new(Progress::default());
        p.total.store(100, Relaxed);
        let later = || Instant::now() + Duration::from_secs(3);
        assert!(!p.active());
        let a = p.begin("a");
        p.done.fetch_add(40, Relaxed);
        assert!(p.active_at(later()));
        drop(a);
        // The next file may follow, but "b" was skipped in Explorer.
        assert!(p.active() && !p.active_at(later()));
        // Pasted again, now completely: counts from zero and ends at once.
        let a = p.begin("a");
        assert_eq!(p.done.load(Relaxed), 0);
        p.done.fetch_add(40, Relaxed);
        let b = p.begin("b");
        p.done.fetch_add(60, Relaxed);
        assert!(p.active());
        drop((a, b));
        assert!(!p.active());
    }

    #[test]
    fn resolves_selection() {
        let r = |s| resolve(Some("/srv"), "/home/u", s);
        assert_eq!(r(" a b.txt ").as_deref(), Some("/srv/a b.txt"));
        assert_eq!(r("'a b'").as_deref(), Some("/srv/a b"));
        assert_eq!(r("/etc/hosts").as_deref(), Some("/etc/hosts"));
        assert_eq!(r("~/x").as_deref(), Some("/home/u/x"));
        assert_eq!(r("\"").as_deref(), Some("/srv/\""));
        assert_eq!(r("a\nb"), None);
        assert_eq!(resolve(None, "/home/u", "x"), None);
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name("..\\..\\evil:x"), ".._.._evil_x");
        assert_eq!(safe_name(".."), "._");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("отчёт.pdf"), "отчёт.pdf");
    }

    #[test]
    fn paths_are_split() {
        let s = |p| { let (a, b) = split(p); (a, b) };
        assert_eq!(s("/etc/hosts"), ("/etc".into(), "hosts".into()));
        assert_eq!(s("/etc/"), ("/".into(), "etc".into()));
        assert_eq!(join("/", "etc"), "/etc");
        #[cfg(windows)]
        {
            assert_eq!(s("C:\\Users"), ("C:\\".into(), "Users".into()));
            assert_eq!(s("C:\\"), ("".into(), "C:".into()));
            assert_eq!(join("C:\\", "a"), "C:\\a");
            assert_eq!(join("", "C:\\"), "C:\\");
        }
    }

    #[test]
    fn copies_get_free_names() {
        assert_eq!(copy_name("a.txt", false, |_| false), "a copy.txt");
        assert_eq!(copy_name("a.txt", false, |n| n == "a copy.txt"), "a copy 2.txt");
        assert_eq!(copy_name(".profile", false, |_| false), ".profile copy");
        assert_eq!(copy_name("v1.2", true, |_| false), "v1.2 copy");
    }

    #[test]
    fn folders_are_merged_not_nested() {
        assert_eq!(place("cp -a", "/a/x", "/b/x"), "cp -a -- '/a/x' '/b/'");
        assert_eq!(place("mv -f", "/a/x", "/a/y"), "mv -f -- '/a/x' '/a/y'");
        assert_eq!(place("mv -f", "/a/x", "/x"), "mv -f -- '/a/x' '/'");
    }

    #[test]
    fn rights_and_times_are_shown() {
        assert_eq!([0o755, 0o640, 0o4755, 0o1777, 0o2644].map(rights), ["rwxr-xr-x", "rw-r-----", "rwsr-xr-x", "rwxrwxrwt", "rw-r-Sr--"]);
        #[cfg(not(windows))]
        assert_eq!([0, 951_782_400, 1_798_627_080].map(local_time), ["1970-01-01 00:00", "2000-02-29 00:00", "2026-12-30 10:38"]);
        assert_eq!(parent("/etc").as_deref(), Some("/"));
        assert_eq!(parent("/"), None);
        #[cfg(windows)]
        assert_eq!(["C:\\", "C:\\Users", r"\\nas\films", r"\\nas\films\a"].map(|p| parent(p).unwrap()), ["", "C:\\", "", r"\\nas\films"]);
    }
}
