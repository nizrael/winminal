//! Saved connections and settings in one JSON file; passwords are encrypted.
use crate::master::{self, Key, Master};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Saved {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Encrypted for the current Windows user (DPAPI), in hex, and before that
    /// with the master password if there is one.
    pub secret: Option<String>,
    pub key_file: String,
    pub cert_file: String,
    pub use_agent: bool,
    pub x11: bool,
    /// Not chosen: only with `x11`, whose windows come as plain pictures.
    pub compress: Option<bool>,
    pub forwards: Vec<crate::forward::Rule>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            name: String::new(),
            host: String::new(),
            port: 22,
            user: String::new(),
            secret: None,
            key_file: String::new(),
            cert_file: String::new(),
            use_agent: true,
            x11: false,
            compress: None,
            forwards: vec![],
        }
    }
}

impl Saved {
    pub fn title(&self) -> &str {
        if self.name.is_empty() { &self.host } else { &self.name }
    }

    pub fn compressed(&self) -> bool {
        self.compress.unwrap_or(self.x11)
    }

    pub fn same_target(&self, o: &Self) -> bool {
        (self.host.to_lowercase(), self.port, &self.user) == (o.host.to_lowercase(), o.port, &o.user)
    }

    pub fn address(&self) -> String {
        let at = if self.user.is_empty() { "" } else { "@" };
        format!("{}{at}{}:{}", self.user, self.host, self.port)
    }

    /// Reads `host`, also as `user@host:port`; `port` is used if none is given.
    pub fn parse(s: &str, port: u16) -> Option<Self> {
        let (user, rest) = s.trim().rsplit_once('@').unwrap_or(("", s.trim()));
        let (host, port) = match rest.rsplit_once(':') {
            // More than one colon is a bare IPv6 address.
            Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h, p.parse().ok()?),
            _ => (rest, port),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        (!host.is_empty() && !host.contains(char::is_whitespace))
            .then(|| Self { host: host.into(), user: user.into(), port, ..Default::default() })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub font_size: f32,
    pub theme: usize,
    pub scrollback: usize,
    pub copy_on_select: bool,
    pub right_click_paste: bool,
    /// Use an X server of the person instead of the built-in one.
    pub x11_own: bool,
    pub x11_display: u16,
    pub server_load: bool,
    /// How much of the desktop shines through the window, in percent.
    pub transparency: u8,
    pub check_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { font_size: 14.0, theme: 0, scrollback: 5000, copy_on_select: true, right_click_paste: true, x11_own: false, x11_display: 0, server_load: true, transparency: 30, check_updates: true }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub connections: Vec<Saved>,
    pub settings: Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master: Option<Master>,
}

/// A session that was open when the program ended.
#[derive(Serialize, Deserialize)]
pub struct OpenSession {
    /// Without the password.
    pub saved: Saved,
    /// Name of a shell of this computer.
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub active: bool,
}

/// Makes this window the one that remembers its sessions. With `wait` the
/// window before this one may still be closing.
pub fn lock_sessions(wait: bool) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir()).ok()?;
    let f = std::fs::File::options().create(true).truncate(false).write(true).open(dir().join("sessions.lock")).ok()?;
    for _ in 0..if wait { 50 } else { 1 } {
        if f.try_lock().is_ok() {
            return Some(f);
        }
        std::thread::sleep(std::time::Duration::from_millis(if wait { 100 } else { 0 }));
    }
    None
}

/// A damaged list is only worth starting anew.
pub fn load_sessions() -> Vec<OpenSession> {
    std::fs::read(dir().join("sessions.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_sessions(list: &[OpenSession]) -> Result<(), String> {
    write("sessions.json", &list).map_err(|e| e.to_string())
}

/// Written aside first, so that a crash can't leave half a file.
fn write(name: &str, value: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(dir())?;
    let tmp = dir().join(format!("{name}.new"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(tmp, dir().join(name))
}

/// Argument of a program that takes over from one that is closing.
pub const RESTARTED: &str = "--restarted";

/// Asks Windows to start the program again after it had to restart the
/// computer, for an update for example.
pub fn restart_with_windows() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Recovery::*;
        let args: Vec<u16> = RESTARTED.encode_utf16().chain([0]).collect();
        RegisterApplicationRestart(args.as_ptr(), RESTART_NO_CRASH | RESTART_NO_HANG);
    }
}

pub fn dir() -> PathBuf {
    let base = if cfg!(windows) { "APPDATA" } else { "XDG_CONFIG_HOME" };
    std::env::var_os(base).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Winminal")
}

impl Store {
    /// A damaged file is an error, so that it never gets silently overwritten.
    pub fn load() -> Result<Self, String> {
        match std::fs::read(dir().join("winminal.json")) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        write("winminal.json", self).map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
fn dpapi(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let src = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let (n, flag) = (std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN);
    unsafe {
        let ok = if protect {
            CryptProtectData(&src, n, std::ptr::null(), n.cast(), std::ptr::null(), flag, &mut out)
        } else {
            CryptUnprotectData(&src, std::ptr::null_mut(), std::ptr::null(), n.cast(), std::ptr::null(), flag, &mut out)
        };
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(v)
    }
}

/// Passwords are only stored on Windows, where the system can encrypt them.
#[cfg(not(windows))]
fn dpapi(_: &[u8], _: bool) -> Option<Vec<u8>> {
    None
}

pub fn protect(b: &[u8]) -> Option<Vec<u8>> {
    dpapi(b, true)
}

pub fn unprotect(b: &[u8]) -> Option<Vec<u8>> {
    dpapi(b, false)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// In front of passwords that are also encrypted with the master password.
const MASTER: &str = "master:";

pub fn needs_master(secret: &str) -> bool {
    secret.starts_with(MASTER)
}

pub fn encrypt(password: &str, key: Option<&Key>) -> Option<String> {
    Some(match key {
        Some(k) => format!("{MASTER}{}", hex(&protect(&master::seal(k, password.as_bytes())?)?)),
        None => hex(&protect(password.as_bytes())?),
    })
}

pub fn decrypt(secret: &str, key: Option<&Key>) -> Option<String> {
    let bytes = match secret.strip_prefix(MASTER) {
        Some(s) => master::open(key?, &unprotect(&unhex(s)?)?)?,
        None => unprotect(&unhex(secret)?)?,
    };
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quick_connect() {
        let p = |s| Saved::parse(s, 22).map(|c| (c.user, c.host, c.port));
        assert_eq!(p("root@10.0.0.1:2222"), Some(("root".into(), "10.0.0.1".into(), 2222)));
        assert_eq!(p("host"), Some(("".into(), "host".into(), 22)));
        assert_eq!(p("u@fe80::1"), Some(("u".into(), "fe80::1".into(), 22)));
        assert_eq!(p("u@[fe80::1]:23"), Some(("u".into(), "fe80::1".into(), 23)));
        assert_eq!(p("host:abc"), None);
        assert_eq!(p(" "), None);
        assert_eq!(Saved::parse("host", 2222).unwrap().port, 2222);
        assert_eq!(Saved::parse("host:23", 2222).unwrap().port, 23);
    }
}
