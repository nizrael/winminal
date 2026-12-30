//! Shells of this computer: finding them and running them in a pseudo console.
use crate::ssh::Result;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    PowerShell,
    Cmd,
    Wsl,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shell {
    pub name: String,
    pub kind: Kind,
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Shell {
    fn new(name: &str, kind: Kind, program: PathBuf) -> Self {
        Self { name: name.into(), kind, program, args: vec![] }
    }

    /// Paths of files as this shell wants them typed.
    pub fn quote(&self, files: &[PathBuf]) -> String {
        let one = |f: &PathBuf| {
            let f = f.to_string_lossy();
            match self.kind {
                Kind::PowerShell => format!("'{}'", f.replace('\'', "''")),
                Kind::Cmd => format!("\"{f}\""),
                Kind::Wsl => {
                    let b = f.as_bytes();
                    let f = if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                        format!("/mnt/{}{}", (b[0] as char).to_ascii_lowercase(), f[2..].replace('\\', "/"))
                    } else {
                        f.into_owned()
                    };
                    format!("'{}'", f.replace('\'', r"'\''"))
                }
            }
        };
        files.iter().map(one).collect::<Vec<_>>().join(" ")
    }
}

/// Everything installed, PowerShell first.
pub fn find() -> Vec<Shell> {
    if !cfg!(windows) {
        return vec![];
    }
    let base = |name: &str| std::env::var_os(name).map(PathBuf::from).unwrap_or_default();
    // Programs of the Microsoft Store are links that can't be followed.
    let there = |p: &Path| p.is_absolute() && std::fs::symlink_metadata(p).is_ok();
    let system = base("SystemRoot").join("System32");
    let mut list = vec![Shell::new("Windows PowerShell", Kind::PowerShell, system.join(r"WindowsPowerShell\v1.0\powershell.exe"))];

    // Folders are named after the version: 7, 7-preview.
    for root in [base("ProgramFiles"), base("ProgramFiles(x86)"), base("ProgramW6432")] {
        let mut versions: Vec<_> = std::fs::read_dir(root.join("PowerShell")).into_iter().flatten().flatten().map(|d| d.file_name().to_string_lossy().into_owned()).collect();
        versions.sort();
        for v in versions {
            let name = format!("PowerShell {}", v.replace("-preview", " Preview"));
            list.push(Shell::new(&name, Kind::PowerShell, root.join("PowerShell").join(&v).join("pwsh.exe")));
        }
    }
    let store = base("LOCALAPPDATA").join(r"Microsoft\WindowsApps");
    list.push(Shell::new("PowerShell (Store)", Kind::PowerShell, store.join(r"Microsoft.PowerShell_8wekyb3d8bbwe\pwsh.exe")));
    list.push(Shell::new("PowerShell Preview (Store)", Kind::PowerShell, store.join(r"Microsoft.PowerShellPreview_8wekyb3d8bbwe\pwsh.exe")));
    list.push(Shell::new("PowerShell (.NET tool)", Kind::PowerShell, base("USERPROFILE").join(r".dotnet\tools\pwsh.exe")));
    list.retain(|s| there(&s.program));
    // Installed in some other way.
    if !list.iter().any(|s| s.program.ends_with("pwsh.exe"))
        && let Some(p) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join("pwsh.exe")).find(|p| there(p))
    {
        list.push(Shell::new("PowerShell", Kind::PowerShell, p));
    }
    let mut seen: Vec<PathBuf> = vec![];
    list.retain(|s| !seen.contains(&s.program) && { seen.push(s.program.clone()); true });

    list.push(Shell::new("Command Prompt", Kind::Cmd, system.join("cmd.exe")));
    let wsl = system.join("wsl.exe");
    if there(&wsl) {
        for (_, v) in crate::import::registry(r"Software\Microsoft\Windows\CurrentVersion\Lxss", &["DistributionName"]) {
            // Docker's own ones have no shell for people.
            if let Some(name) = v.get("DistributionName").filter(|n| !n.starts_with("docker-desktop") && !n.contains('"')) {
                list.push(Shell { args: vec!["-d".into(), name.clone(), "--cd".into(), "~".into()], ..Shell::new(&format!("WSL: {name}"), Kind::Wsl, wsl.clone()) });
            }
        }
    }
    list
}

/// A running shell. Dropping it closes the console with everything in it.
pub struct Console {
    /// Ends when the shell has ended.
    pub output: mpsc::Receiver<Vec<u8>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    input: std::sync::mpsc::Sender<Vec<u8>>,
    #[cfg(windows)]
    handle: win::Handle,
}

impl Console {
    pub fn write(&self, b: Vec<u8>) {
        let _ = self.input.send(b);
    }
}

#[cfg(not(windows))]
impl Console {
    pub fn open(_: &Shell, _: u16, _: u16) -> Result<Self> {
        Err("local shells are only for Windows".into())
    }

    pub fn resize(&self, _: u16, _: u16) {}
}

#[cfg(not(windows))]
pub fn elevated() -> bool {
    false
}

#[cfg(not(windows))]
pub fn open_as_admin(_: &str) -> Result<()> {
    Err("only for Windows".into())
}

#[cfg(not(windows))]
pub fn open(_: &str) -> Result<()> {
    Err("only for Windows".into())
}

#[cfg(windows)]
pub use win::{elevated, open, open_as_admin};

#[cfg(windows)]
mod win {
    use super::*;
    use std::fs::File;
    use std::io::{Error, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Foundation::ERROR_CANCELLED;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType};
    use windows_sys::Win32::System::Console::*;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::*;

    /// The pseudo console; None once closed.
    #[derive(Clone)]
    pub struct Handle(Arc<Mutex<Option<HPCON>>>);

    impl Handle {
        /// Waits until all output has been read, on older Windows.
        fn close(&self) {
            let h = self.0.lock().unwrap().take();
            if let Some(h) = h {
                unsafe { ClosePseudoConsole(h) };
            }
        }
    }

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    fn pipe() -> Result<(File, File)> {
        let (mut r, mut w) = (null_mut(), null_mut());
        unsafe {
            if CreatePipe(&mut r, &mut w, null(), 0) == 0 {
                return Err(Error::last_os_error().into());
            }
            Ok((File::from_raw_handle(r), File::from_raw_handle(w)))
        }
    }

    fn start(shell: &Shell, console: HPCON) -> Result<OwnedHandle> {
        let mut line = std::ffi::OsString::from("\"");
        line.push(&shell.program);
        line.push("\"");
        for a in &shell.args {
            line.push(if a.contains(' ') { format!(" \"{a}\"") } else { format!(" {a}") });
        }
        let mut line = wide(line);
        let home = std::env::var_os("USERPROFILE").filter(|h| Path::new(h).is_dir()).map(wide);
        unsafe {
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            // Of usize, for the alignment.
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = buffer.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(Error::last_os_error().into());
            }
            let mut info: STARTUPINFOEXW = std::mem::zeroed();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Our own input and output, if they are files or programs, would be
            // passed on in place of the console. Empty handles prevent it.
            let is_console = |n| GetFileType(GetStdHandle(n)) == FILE_TYPE_CHAR;
            if ![STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].into_iter().all(is_console) {
                info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            }
            info.lpAttributeList = list;
            let mut process: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, console as *const _, size_of::<HPCON>(), null_mut(), null()) != 0
                && CreateProcessW(null(), line.as_mut_ptr(), null(), null(), 0, EXTENDED_STARTUPINFO_PRESENT, null(), home.as_ref().map_or(null(), |h| h.as_ptr()), &info.StartupInfo, &mut process) != 0;
            let e = Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if !ok {
                return Err(format!("can't start {}: {e}", shell.program.display()).into());
            }
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Ok(OwnedHandle::from_raw_handle(process.hProcess))
        }
    }

    impl Console {
        pub fn open(shell: &Shell, cols: u16, rows: u16) -> Result<Self> {
            let (console_in, mut to) = pipe()?;
            let (mut from, console_out) = pipe()?;
            let mut h: HPCON = 0;
            let r = unsafe { CreatePseudoConsole(COORD { X: cols as i16, Y: rows as i16 }, console_in.as_raw_handle(), console_out.as_raw_handle(), 0, &mut h) };
            if r < 0 {
                return Err(format!("can't open a console: {}", Error::from_raw_os_error(r)).into());
            }
            let handle = Handle(Arc::new(Mutex::new(Some(h))));
            let (tx, output) = mpsc::channel(16);
            // Goes on reading when nobody listens any more: closing waits for it.
            std::thread::spawn(move || {
                let mut b = vec![0; 16384];
                while let Ok(n @ 1..) = from.read(&mut b) {
                    let _ = tx.blocking_send(b[..n].to_vec());
                }
            });
            let process = start(shell, h);
            // The console has its own copies. With ours open the output would never end.
            drop((console_in, console_out));
            let process = process.inspect_err(|_| handle.close())?;
            let ended = handle.clone();
            std::thread::spawn(move || {
                unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
                ended.close();
            });
            let (input, rx) = std::sync::mpsc::channel::<Vec<u8>>();
            std::thread::spawn(move || {
                while let Ok(b) = rx.recv() {
                    if to.write_all(&b).is_err() {
                        break;
                    }
                }
            });
            Ok(Self { output, input, handle })
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            if let Some(h) = *self.handle.0.lock().unwrap() {
                unsafe { ResizePseudoConsole(h, COORD { X: cols as i16, Y: rows as i16 }) };
            }
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            let h = self.handle.clone();
            std::thread::spawn(move || h.close());
        }
    }

    /// Whether this program runs with the rights of an administrator.
    pub fn elevated() -> bool {
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let _close = OwnedHandle::from_raw_handle(token);
            let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut n = 0;
            GetTokenInformation(token, TokenElevation, (&raw mut e).cast(), size_of::<TOKEN_ELEVATION>() as u32, &mut n) != 0 && e.TokenIsElevated != 0
        }
    }

    /// Opens another window of this program as administrator, after Windows has
    /// asked the user. Only the name is passed on: the other window finds the
    /// program itself.
    /// Opens a file with the program Windows has for it.
    pub fn open(path: &str) -> Result<()> {
        shell_execute(windows_sys::w!("open"), path.into(), None).map_err(|e| format!("Can't open {path}: {e}").into())
    }

    fn shell_execute(verb: *const u16, program: std::path::PathBuf, args: Option<String>) -> std::io::Result<()> {
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let (program, args) = (wide(program), args.map(wide));
        unsafe {
            let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0;
            let r = ShellExecuteW(null_mut(), verb, program.as_ptr(), args.as_ref().map_or(null(), |a| a.as_ptr()), null(), SW_SHOWNORMAL) as isize;
            let e = Error::last_os_error();
            if com {
                CoUninitialize();
            }
            // Saying no is not an error.
            if r > 32 || e.raw_os_error() == Some(ERROR_CANCELLED as i32) { Ok(()) } else { Err(e) }
        }
    }

    pub fn open_as_admin(name: &str) -> Result<()> {
        shell_execute(windows_sys::w!("runas"), std::env::current_exe()?, Some(format!("{ADMIN} \"{name}\"")))
            .map_err(|e| format!("Can't open a window as administrator: {e}").into())
    }
}

/// Argument of the window for shells with administrator rights.
pub const ADMIN: &str = "--admin";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths() {
        let files = [PathBuf::from(r"C:\My files\it's.txt"), PathBuf::from(r"D:\b")];
        let q = |kind| Shell::new("", kind, PathBuf::new()).quote(&files);
        assert_eq!(q(Kind::PowerShell), r"'C:\My files\it''s.txt' 'D:\b'");
        assert_eq!(q(Kind::Cmd), r#""C:\My files\it's.txt" "D:\b""#);
        assert_eq!(q(Kind::Wsl), r"'/mnt/c/My files/it'\''s.txt' '/mnt/d/b'");
    }

    /// Also works in Wine, if run in a terminal.
    #[cfg(windows)]
    #[tokio::test]
    async fn runs_a_shell() {
        use std::time::Duration;
        let shells = find();
        println!("{shells:#?}");
        let cmd = shells.iter().find(|s| s.kind == Kind::Cmd).unwrap();
        let mut c = Console::open(cmd, 80, 24).unwrap();
        c.resize(100, 30);
        c.write(b"set /a 1200+34\r".to_vec());
        let mut text = String::new();
        let all = async {
            while let Some(b) = c.output.recv().await {
                text.push_str(&String::from_utf8_lossy(&b));
                if text.contains("1234") {
                    c.write(b"exit\r".to_vec());
                }
            }
        };
        let ended = tokio::time::timeout(Duration::from_secs(10), all).await;
        assert!(text.contains("1234"), "{text:?}");
        assert!(ended.is_ok(), "the end of the shell went unnoticed: {text:?}");
        let none = Shell::new("", Kind::Cmd, r"C:\no such.exe".into());
        assert!(Console::open(&none, 80, 24).is_err());
    }
}
