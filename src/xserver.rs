//! The built-in X server: VcXsrv, a separate program carried in the .exe.
//!
//! It is unpacked and started when a server first wants to open a window, and
//! ends some time after the last window. It listens on the whole network, there
//! is no way to limit it, so it only lets in those who know a random key.
use crate::ssh::Result;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex;

#[cfg(windows)]
const ARCHIVE: &[u8] = include_bytes!("../third_party/xserver/xserver.tar.xz");
#[cfg(not(windows))]
const ARCHIVE: &[u8] = &[];
/// Has to change together with the archive.
const VERSION: &str = "21.1.16.1-1";
const LINGER: Duration = Duration::from_secs(60);

struct Running {
    child: tokio::process::Child,
    display: u16,
    key: [u8; 16],
    /// Cloned for each window; alone again when all are closed.
    users: Arc<()>,
}

static SERVER: OnceLock<Mutex<Option<Running>>> = OnceLock::new();

/// Keeps the server running.
pub struct Lease {
    pub display: u16,
    pub key: [u8; 16],
    _user: Arc<()>,
}

/// Starts the server unless it is running already.
pub async fn lease() -> Result<Lease> {
    let mut server = SERVER.get_or_init(Default::default).lock().await;
    if let Some(r) = &mut *server {
        if r.child.try_wait()?.is_none() {
            return Ok(Lease { display: r.display, key: r.key, _user: r.users.clone() });
        }
        *server = None;
    }
    if ARCHIVE.is_empty() {
        return Err("the built-in X server is only for Windows".into());
    }
    let dir = tokio::task::spawn_blocking(unpack).await??;
    let mut key = [0u8; 16];
    use russh::keys::ssh_key::rand_core::Rng;
    russh::keys::key::safe_rng().fill_bytes(&mut key);
    // Away from 0, which other X servers take.
    let display = (20..100).find(|d| std::net::TcpListener::bind(("0.0.0.0", 6000 + d)).is_ok()).ok_or("no free display number")?;
    // Stays there: the server reads it again after its last window is closed,
    // and would let in others if it was gone. The next start writes a new key.
    let auth = dir.with_file_name(format!("xserver-{display}.key"));
    std::fs::write(&auth, key_file(display, &key))?;
    let child = start(&dir, display, &auth)?;
    let running = Running { child, display, key, users: Default::default() };
    let lease = Lease { display, key, _user: running.users.clone() };
    let running = server.insert(running);
    let ready = async {
        while tokio::net::TcpStream::connect(("127.0.0.1", 6000 + display)).await.is_err() {
            if let Some(s) = running.child.try_wait()? {
                return Err(format!("it has ended ({s})").into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Result::Ok(())
    };
    let ready = tokio::time::timeout(Duration::from_secs(20), ready).await.unwrap_or(Err("it doesn't answer".into()));
    if let Err(e) = ready {
        *server = None;
        return Err(e);
    }
    tokio::spawn(stop_when_unused());
    Ok(lease)
}

async fn stop_when_unused() {
    let mut idle = Duration::ZERO;
    let step = Duration::from_secs(5);
    loop {
        tokio::time::sleep(step).await;
        let mut server = SERVER.get().unwrap().lock().await;
        let Some(r) = &mut *server else { return };
        idle = if Arc::strong_count(&r.users) == 1 { idle + step } else { Duration::ZERO };
        if idle >= LINGER || !matches!(r.child.try_wait(), Ok(None)) {
            let _ = r.child.kill().await;
            *server = None;
            return;
        }
    }
}

fn start(dir: &Path, display: u16, auth: &Path) -> Result<tokio::process::Child> {
    let mut c = tokio::process::Command::new(dir.join("vcxsrv.exe"));
    c.current_dir(dir).arg(format!(":{display}")).arg("-auth").arg(auth);
    c.args(["-multiwindow", "-clipboard", "-notrayicon", "-nowgl", "-silent-dup-error", "-dpi", "auto"]);
    c.args(["-nolisten", "inet6", "-nolisten", "hyperv", "-logfile"]).arg(dir.with_file_name("xserver.log"));
    #[cfg(windows)]
    if let Ok(us) = std::env::current_exe() {
        c.env("COMSPEC", us).env(IN_PLACE_OF_CMD, "1");
    }
    c.kill_on_drop(true);
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let child = c.spawn().map_err(|e| format!("can't start it: {e}"))?;
    #[cfg(windows)]
    end_with_us(&child);
    Ok(child)
}

/// Set for the X server, and so for what it starts.
#[cfg(windows)]
const IN_PLACE_OF_CMD: &str = "WINMINAL_IN_PLACE_OF_CMD";

/// The X server runs its keyboard compiler through `cmd.exe`, which flashes a
/// console window. It takes us for that `cmd.exe`, and we do the same without a
/// window. Gives the exit code if this process was started for that.
#[cfg(windows)]
pub fn in_place_of_cmd() -> Option<i32> {
    use std::os::windows::{ffi::OsStringExt, process::CommandExt};
    std::env::var_os(IN_PLACE_OF_CMD)?;
    // As it is: the usual splitting doesn't know the quotes of cmd.
    let line = unsafe {
        let p = windows_sys::Win32::System::Environment::GetCommandLineW();
        let n = (0..).take_while(|i| *p.add(*i) != 0).count();
        std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n))
    };
    let run = |line: &str| {
        let (program, rest) = compiler(line)?;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new(program).raw_arg(rest).creation_flags(CREATE_NO_WINDOW).status().ok()?.code()
    };
    Some(run(&line.to_string_lossy()).unwrap_or(1))
}

/// Finds the program and its arguments in `cmd.exe /c ""program" arguments"`.
/// Nothing but the keyboard compiler is accepted.
#[cfg_attr(not(windows), allow(dead_code))]
fn compiler(line: &str) -> Option<(&str, &str)> {
    let command = line.split_once(" /c ")?.1.trim().strip_prefix('"')?.strip_suffix('"')?;
    let (program, rest) = command.strip_prefix('"')?.split_once('"')?;
    let name = program.rsplit(['\\', '/']).next()?.to_lowercase();
    matches!(name.as_str(), "xkbcomp" | "xkbcomp.exe").then_some((program, rest.trim()))
}

/// Even if this program is killed, the server must not stay behind.
#[cfg(windows)]
fn end_with_us(child: &tokio::process::Child) {
    use windows_sys::Win32::System::JobObjects::*;
    // The job lives as long as this process and ends everything in it.
    static JOB: OnceLock<usize> = OnceLock::new();
    unsafe {
        let job = *JOB.get_or_init(|| {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast(), size_of_val(&info) as u32);
            job as usize
        });
        if let Some(h) = child.raw_handle() {
            AssignProcessToJobObject(job as _, h as _);
        }
    }
}

fn unpack() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Winminal");
    let dir = base.join(format!("xserver-{VERSION}"));
    if !dir.exists() {
        // Appears under its name only when it is complete.
        let part = base.join(format!("xserver-{}.part", std::process::id()));
        std::fs::create_dir_all(&part)?;
        extract(ARCHIVE, &part)?;
        if let Err(e) = std::fs::rename(&part, &dir) {
            let _ = std::fs::remove_dir_all(&part);
            if !dir.exists() {
                return Err(e.into());
            }
        }
    }
    Ok(dir)
}

fn extract(archive: &[u8], to: &Path) -> Result<()> {
    let mut plain = vec![];
    lzma_rs::xz_decompress(&mut &archive[..], &mut plain).map_err(|e| format!("damaged archive: {e:?}"))?;
    Ok(tar::Archive::new(&plain[..]).unpack(to)?)
}

/// The format of `.Xauthority`: a key that is good for any address.
fn key_file(display: u16, key: &[u8; 16]) -> Vec<u8> {
    let mut out = vec![0xff, 0xff];
    for part in [&b""[..], display.to_string().as_bytes(), b"MIT-MAGIC-COOKIE-1", key] {
        out.extend((part.len() as u16).to_be_bytes());
        out.extend(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_the_archive() {
        let archive = include_bytes!("../third_party/xserver/xserver.tar.xz");
        let dir = std::env::temp_dir().join(format!("winminal-xserver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        extract(archive, &dir).unwrap();
        for f in ["vcxsrv.exe", "xkbcomp.exe", "xkbdata/symbols/us", "COPYING", "README.txt"] {
            assert!(dir.join(f).metadata().unwrap().len() > 100, "{f}");
        }
        std::fs::remove_dir_all(dir).unwrap();
        assert!(extract(&archive[..1000], Path::new("/nowhere")).is_err());
    }

    #[test]
    fn finds_the_keyboard_compiler() {
        let line = r#"C:\My Tools\winminal.exe /c ""C:\x y\xkbcomp" -w 1 "-RC:\x y\xkbdata" -eml "End" "C:\t\server-20.xkm"""#;
        assert_eq!(compiler(line), Some((r"C:\x y\xkbcomp", r#"-w 1 "-RC:\x y\xkbdata" -eml "End" "C:\t\server-20.xkm""#)));
        assert_eq!(compiler(r#"cmd.exe /c ""C:\calc.exe" 1""#), None);
        assert_eq!(compiler("winminal.exe"), None);
    }

    #[test]
    fn writes_the_key() {
        let f = key_file(20, &[7; 16]);
        assert_eq!(f[..8], [0xff, 0xff, 0, 0, 0, 2, b'2', b'0']);
        assert_eq!(f[8..10], [0, 18]);
        assert_eq!(f[28..30], [0, 16]);
        assert_eq!(f[30..], [7; 16]);
    }
}
