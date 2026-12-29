//! Copying files and folders over SFTP.
use crate::ssh::{Connection, Result};
use russh_sftp::client::SftpSession;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteEntry {
    pub path: String,
    /// Path inside the pasted selection, `/`-separated and safe on Windows.
    pub rel: String,
    pub is_dir: bool,
    /// In bytes; 0 for folders.
    pub size: u64,
    pub mtime: Option<u32>,
}

pub async fn sftp(c: &Connection) -> Result<SftpSession> {
    let ch = c.handle.channel_open_session().await?;
    ch.request_subsystem(true, "sftp").await?;
    Ok(SftpSession::new(ch.into_stream()).await?)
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

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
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

/// Lists a file, or a folder with everything in it, folders before contents.
pub async fn walk(s: &SftpSession, path: &str) -> Result<Vec<RemoteEntry>> {
    let top = s.canonicalize(path).await?;
    let meta = s.metadata(top.as_str()).await?;
    let name = top.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("root");
    let mut out = vec![RemoteEntry {
        rel: safe_name(name),
        is_dir: meta.file_type().is_dir(),
        size: if meta.file_type().is_dir() { 0 } else { meta.len() },
        mtime: meta.mtime,
        path: top,
    }];
    let mut i = 0;
    while i < out.len() {
        if out[i].is_dir {
            let (dir, rel) = (out[i].path.clone(), out[i].rel.clone());
            let mut used = HashSet::new();
            for e in s.read_dir(dir.as_str()).await? {
                let name = e.file_name();
                let path = join(&dir, &name);
                let mut meta = e.metadata();
                if meta.file_type().is_symlink() {
                    match s.metadata(path.as_str()).await {
                        // Linked folders may form loops, so only linked files are copied.
                        Ok(m) if m.file_type().is_file() => meta = m,
                        _ => continue,
                    }
                }
                let is_dir = meta.file_type().is_dir();
                if !is_dir && !meta.file_type().is_file() {
                    continue;
                }
                // Windows ignores case: "A" and "a" would overwrite each other.
                let mut safe = safe_name(&name);
                while !used.insert(safe.to_lowercase()) {
                    safe.insert(0, '_');
                }
                out.push(RemoteEntry { rel: join(&rel, &safe), path, is_dir, size: if is_dir { 0 } else { meta.len() }, mtime: meta.mtime });
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Names from `sources` that already exist in `dir`.
pub async fn conflicts(s: &SftpSession, sources: &[PathBuf], dir: &str) -> Result<Vec<String>> {
    let mut found = vec![];
    for name in sources.iter().filter_map(|p| p.file_name()?.to_str()) {
        if s.try_exists(join(dir, name)).await? {
            found.push(name.to_owned());
        }
    }
    Ok(found)
}

/// Copies local files and folders into the remote `dir`, replacing files.
/// Each file appears under its real name only once it is complete.
pub async fn upload(s: &SftpSession, sources: &[PathBuf], dir: &str, p: &Progress) -> Result<()> {
    let mut todo = vec![];
    for src in sources {
        let name = src.file_name().ok_or("this item has no name")?;
        collect(src, &join(dir, name.to_str().ok_or("file name is not valid text")?), &mut todo)?;
    }
    p.total.store(todo.iter().map(|t| t.2.unwrap_or(0)).sum(), Relaxed);
    for (local, remote, size) in &todo {
        if size.is_some() {
            upload_file(s, local, remote, p).await?;
        } else if !s.try_exists(remote.as_str()).await? {
            s.create_dir(remote.as_str()).await?;
        }
    }
    Ok(())
}

/// (local, remote, size); no size means a folder.
fn collect(local: &Path, remote: &str, out: &mut Vec<(PathBuf, String, Option<u64>)>) -> Result<()> {
    let meta = std::fs::metadata(local)?;
    if !meta.is_dir() {
        out.push((local.into(), remote.into(), Some(meta.len())));
        return Ok(());
    }
    out.push((local.into(), remote.into(), None));
    for e in std::fs::read_dir(local)? {
        let e = e?;
        // Links and junctions to folders may form loops.
        if e.file_type()?.is_symlink() && e.path().is_dir() {
            continue;
        }
        let name = e.file_name();
        collect(&e.path(), &join(remote, name.to_str().ok_or("file name is not valid text")?), out)?;
    }
    Ok(())
}

async fn upload_file(s: &SftpSession, local: &Path, remote: &str, p: &Progress) -> Result<()> {
    let mut src = std::fs::File::open(local)?;
    let part = format!("{remote}.winminal-part");
    let old = s.metadata(remote).await.ok();
    let result: Result<()> = async {
        let mut dst = s.create(part.as_str()).await?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if p.cancel.load(Relaxed) {
                return Err("cancelled".into());
            }
            let n = std::io::Read::read(&mut src, &mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).await?;
            p.done.fetch_add(n as u64, Relaxed);
        }
        dst.flush().await?;
        dst.close().await?;
        // Replacing a script must not lose its executable bit.
        if let Some(mode) = old.as_ref().and_then(|m| m.permissions) {
            let mut m = russh_sftp::protocol::FileAttributes::empty();
            m.permissions = Some(mode);
            s.set_metadata(part.as_str(), m).await?;
        }
        if !s.posix_rename(part.as_str(), remote).await? {
            if old.is_some() {
                s.remove_file(remote).await?;
            }
            s.rename(part.as_str(), remote).await?;
        }
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = s.remove_file(part.as_str()).await;
    }
    result
}

/// Reads a remote file in chunks, for handing to the Windows clipboard.
pub async fn download(
    s: &SftpSession,
    path: &str,
    p: &Progress,
    mut sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut f = s.open(path).await?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if p.cancel.load(Relaxed) {
            return Err("cancelled".into());
        }
        let n = f.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        sink(&buf[..n])?;
        p.done.fetch_add(n as u64, Relaxed);
    }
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
}
