//! System clipboard: text, files from Explorer, and remote files for Explorer.
use crate::files::{Progress, RemoteEntry};
use crate::ssh::Result;
use russh_sftp::client::SftpSession;
use std::path::PathBuf;
use std::sync::Arc;

pub fn files() -> Vec<PathBuf> {
    arboard::Clipboard::new().and_then(|mut c| c.get().file_list()).unwrap_or_default()
}

pub fn text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok().filter(|t| !t.is_empty())
}

pub struct Offer {
    pub entries: Vec<RemoteEntry>,
    pub sftp: Arc<SftpSession>,
    pub progress: Arc<Progress>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

/// Puts remote files on the clipboard. Nothing is downloaded until someone
/// pastes, then Explorer reads the contents straight from the server.
#[cfg(windows)]
pub async fn offer(o: Offer) -> Result<()> {
    let (reply, done) = tokio::sync::oneshot::channel();
    win::send((o, tokio::runtime::Handle::current(), reply))?;
    done.await?.map_err(Into::into)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::io;
    use std::sync::{Mutex, OnceLock, mpsc};
    use tokio::io::AsyncReadExt;
    use tokio::{runtime::Handle, sync::oneshot};
    use virtual_file_transfer::*;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    type Job = (Offer, Handle, oneshot::Sender<std::result::Result<(), String>>);

    /// Explorer calls back into the thread that owns the clipboard data, so it
    /// is a separate one: a long paste must not freeze the window.
    pub fn send(job: Job) -> crate::ssh::Result<()> {
        static THREAD: OnceLock<(Mutex<mpsc::Sender<Job>>, u32)> = OnceLock::new();
        let (tx, id) = THREAD.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let (id_tx, id_rx) = mpsc::channel();
            std::thread::spawn(move || unsafe {
                let mut msg: MSG = std::mem::zeroed();
                // Creates the message queue before anyone posts to it.
                PeekMessageW(&mut msg, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let _ = id_tx.send(GetCurrentThreadId());
                let mut current: Option<ClipboardSession> = None;
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.hwnd.is_null() && msg.message == WM_APP {
                        while let Ok((offer, rt, reply)) = rx.try_recv() {
                            let result = publish(offer, rt).map_err(|e| e.to_string());
                            let _ = reply.send(result.map(|s| drop(current.replace(s))));
                        }
                    } else {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });
            (Mutex::new(tx), id_rx.recv().unwrap())
        });
        tx.lock().unwrap().send(job)?;
        unsafe { PostThreadMessageW(*id, WM_APP, 0, 0) };
        Ok(())
    }

    fn publish(o: Offer, rt: Handle) -> virtual_file_transfer::Result<ClipboardSession> {
        let mut list = vec![];
        for e in o.entries.into_iter().filter(|e| !e.is_dir) {
            let (rt, sftp, progress, wake) = (rt.clone(), o.sftp.clone(), o.progress.clone(), o.wake.clone());
            let source = FactorySource::new(move || {
                let file = rt.block_on(sftp.open(e.path.as_str())).map_err(io::Error::other)?;
                let busy = progress.begin(&e.path);
                wake();
                Ok(SourceReader::streaming(Reader { rt: rt.clone(), file, progress: progress.clone(), left: e.size, busy: Some(busy) }))
            });
            list.push(VirtualFile::new(&e.rel, Box::new(source))?.with_size(e.size));
        }
        copy_to_clipboard(TransferRequest::new(list))
    }

    struct Reader {
        rt: Handle,
        file: russh_sftp::client::fs::File,
        progress: Arc<Progress>,
        left: u64,
        /// Given up with the last byte: Explorer may keep the file open for longer.
        busy: Option<crate::files::Busy>,
    }

    impl io::Read for Reader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            use std::sync::atomic::Ordering::Relaxed;
            if self.progress.cancel.load(Relaxed) {
                return Err(io::Error::other("cancelled"));
            }
            let n = self.rt.block_on(self.file.read(buf))?;
            self.progress.done.fetch_add(n as u64, Relaxed);
            self.left = self.left.saturating_sub(n as u64);
            if self.left == 0 || n == 0 && !buf.is_empty() {
                self.busy = None;
            }
            Ok(n)
        }
    }
}

/// Development on Linux: there are no virtual files, so download them first.
#[cfg(not(windows))]
pub async fn offer(o: Offer) -> Result<()> {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("winminal-clip-{}", std::process::id()));
    for e in &o.entries {
        let to = dir.join(&e.rel);
        if e.is_dir {
            std::fs::create_dir_all(to)?;
            continue;
        }
        std::fs::create_dir_all(to.parent().unwrap())?;
        let mut f = std::fs::File::create(to)?;
        let _busy = o.progress.begin(&e.path);
        (o.wake)();
        crate::files::download(&o.sftp, &e.path, &o.progress, |b| Ok(f.write_all(b)?)).await?;
    }
    let top = dir.join(&o.entries[0].rel);
    std::thread::spawn(move || {
        use arboard::SetExtLinux;
        let _ = arboard::Clipboard::new().and_then(|mut c| c.set().wait().file_list(&[top]));
    });
    Ok(())
}
