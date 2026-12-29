//! Saved connections of PuTTY and WinSCP. Only reads them. WinSCP's passwords
//! are left alone.
use crate::store::Saved;
use std::collections::HashMap;

pub struct Found {
    pub from: &'static str,
    pub saved: Saved,
}

const PUTTY: &str = "PuTTY";
const WINSCP: &str = "WinSCP";
const VALUES: [&str; 11] =
    ["HostName", "PortNumber", "UserName", "Protocol", "FSProtocol", "PublicKeyFile", "DetachedCertificate", "TryAgent", "X11Forward", "PortForwardings", "IsWorkspace"];

type Values = HashMap<String, String>;

/// Everything that can be imported, sorted by name.
pub fn find() -> Vec<Found> {
    let mut list = vec![];
    for (from, key) in [(PUTTY, r"Software\SimonTatham\PuTTY\Sessions"), (WINSCP, r"Software\Martin Prikryl\WinSCP 2\Sessions")] {
        list.extend(registry(key, &VALUES).iter().filter_map(|(name, v)| convert(from, name, v)));
    }
    // WinSCP can keep its settings in a file instead.
    let folders = [("APPDATA", ""), ("LOCALAPPDATA", r"Programs\WinSCP"), ("ProgramFiles(x86)", "WinSCP"), ("ProgramFiles", "WinSCP")];
    for (base, rest) in folders {
        let Some(base) = std::env::var_os(base) else { continue };
        if let Ok(b) = std::fs::read(std::path::Path::new(&base).join(rest).join("WinSCP.ini")) {
            list.extend(ini(&b).iter().filter_map(|(name, v)| convert(WINSCP, name, v)));
        }
    }
    list.sort_by_key(|f| (f.from, f.saved.title().to_lowercase()));
    list.dedup_by(|a, b| a.from == b.from && a.saved == b.saved);
    list
}

fn convert(from: &'static str, name: &str, v: &Values) -> Option<Found> {
    // WinSCP encodes all values like names, PuTTY none.
    let get = |k: &str| v.get(k).map(|s| if from == WINSCP { decode(s) } else { s.clone() }).unwrap_or_default().trim().to_owned();
    let flag = |k: &str, default: bool| v.get(k).map_or(default, |s| s.trim() != "0");
    let ssh = if from == PUTTY {
        get("Protocol") == "ssh"
    } else {
        // SCP and SFTP; the others are FTP, WebDAV and S3.
        matches!(get("FSProtocol").as_str(), "" | "0" | "1" | "2") && !flag("IsWorkspace", false)
    };
    let name = decode(name);
    if !ssh || name == "Default Settings" {
        return None;
    }
    let address = get("HostName");
    let (user, host) = address.rsplit_once('@').unwrap_or(("", &address));
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    let path = |k| expand(get(k).trim_matches('"'));
    let saved = Saved {
        name: if name == host { String::new() } else { name },
        host: host.into(),
        port: get("PortNumber").parse().ok().filter(|p| *p > 0).unwrap_or(22),
        user: if user.is_empty() { get("UserName") } else { user.into() },
        secret: None,
        key_file: path("PublicKeyFile"),
        cert_file: path("DetachedCertificate"),
        use_agent: flag("TryAgent", true),
        x11: from == PUTTY && flag("X11Forward", false),
        compress: flag("Compression", false).then_some(true),
        forwards: if from == PUTTY { crate::forward::from_putty(&get("PortForwardings")) } else { vec![] },
    };
    Some(Found { from, saved })
}

/// Undoes the encoding of both programs: bytes as `%20`, in UTF-8 after a mark,
/// otherwise in the language of the system.
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        let code = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
        match code.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(c) => {
                out.push(c);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    let out = out.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&out);
    let text = String::from_utf8(out.to_vec()).unwrap_or_else(|_| system_text(out));
    text.chars().filter(|c| !c.is_control()).collect()
}

/// Replaces `%NAME%` by the environment variable.
fn expand(s: &str) -> String {
    let parts: Vec<&str> = s.split('%').collect();
    let mut out = parts[0].to_owned();
    let mut i = 1;
    while i < parts.len() {
        match std::env::var(parts[i]) {
            Ok(v) if i + 1 < parts.len() && !parts[i].is_empty() => {
                out += &v;
                out += parts[i + 1];
                i += 2;
            }
            _ => {
                out.push('%');
                out += parts[i];
                i += 1;
            }
        }
    }
    out
}

/// The `[Sessions\name]` sections of WinSCP.ini.
fn ini(file: &[u8]) -> Vec<(String, Values)> {
    let text = match file {
        [0xff, 0xfe, rest @ ..] => String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(file).into_owned(),
    };
    let mut list: Vec<(String, Values)> = vec![];
    let mut inside = false;
    for l in text.trim_start_matches('\u{feff}').lines() {
        if let Some(section) = l.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = section.strip_prefix(r"Sessions\");
            inside = name.is_some();
            list.extend(name.map(|n| (n.to_owned(), Values::new())));
        } else if inside && let (Some((k, v)), Some(last)) = (l.split_once('='), list.last_mut())
            && VALUES.contains(&k)
        {
            last.1.insert(k.into(), v.into());
        }
    }
    list
}

#[cfg(not(windows))]
fn system_text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(windows)]
fn system_text(b: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    // One byte never becomes more than one UTF-16 unit.
    let mut wide = vec![0u16; b.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, b.as_ptr(), b.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

#[cfg(not(windows))]
pub fn registry(_: &str, _: &[&str]) -> Vec<(String, Values)> {
    vec![]
}

/// The subkeys of a key of the current user, with the wanted values.
#[cfg(windows)]
pub fn registry(path: &str, wanted: &[&str]) -> Vec<(String, Values)> {
    use windows_sys::Win32::System::Registry::*;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let mut list = vec![];
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return list;
        }
        for i in 0.. {
            // Names of keys have at most 255 characters.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let none = std::ptr::null_mut();
            if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, std::ptr::null(), none, std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            let mut values = Values::new();
            for v in wanted {
                let mut kind = 0;
                let mut data = [0u16; 2048];
                let mut size = size_of_val(&data) as u32;
                let flags = RRF_RT_REG_SZ | RRF_RT_REG_DWORD;
                if RegGetValueW(key, name.as_ptr(), wide(v).as_ptr(), flags, &mut kind, data.as_mut_ptr().cast(), &mut size) != 0 {
                    continue;
                }
                let text = if kind == REG_DWORD {
                    (data[0] as u32 | (data[1] as u32) << 16).to_string()
                } else {
                    let end = data.iter().position(|c| *c == 0).unwrap_or(data.len());
                    String::from_utf16_lossy(&data[..end])
                };
                values.insert(v.to_string(), text);
            }
            list.push((String::from_utf16_lossy(&name[..len as usize]), values));
        }
        RegCloseKey(key);
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[(&str, &str)]) -> Values {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn converts_putty() {
        let v = values(&[("HostName", "root@10.0.0.5"), ("PortNumber", "2222"), ("Protocol", "ssh"), ("UserName", "ignored"),
            ("PublicKeyFile", r"C:\keys\100%25.ppk"), ("X11Forward", "1"), ("TryAgent", "0"), ("Compression", "1"), ("PortForwardings", "L8080=db:80,D1080=")]);
        let s = convert(PUTTY, "My%20server", &v).unwrap().saved;
        assert_eq!((s.name.as_str(), s.host.as_str(), s.port, s.user.as_str()), ("My server", "10.0.0.5", 2222, "root"));
        assert_eq!((s.key_file.as_str(), s.x11, s.use_agent, s.compress), (r"C:\keys\100%25.ppk", true, false, Some(true)));
        assert_eq!(s.forwards.iter().map(|r| r.path()).collect::<Vec<_>>(), ["8080 to db:80", "1080"]);
        assert!(convert(PUTTY, "Default%20Settings", &v).is_none());
        assert!(convert(PUTTY, "x", &values(&[("HostName", "com1"), ("Protocol", "serial")])).is_none());
        assert!(convert(PUTTY, "x", &values(&[("Protocol", "ssh")])).is_none());
    }

    #[test]
    fn converts_winscp_file() {
        let file = "[Configuration\\Interface]\r\nHostName=no\r\n[Sessions\\Work/%EF%BB%BF%D0%91%D0%B0%D0%B7%D0%B0]\r\nHostName=db.example.com\r\nUserName=admin\r\nPassword=A35C\r\nPublicKeyFile=C:%5CUsers%5Cme%5Cid.ppk\r\n[Sessions\\ftp]\r\nHostName=f\r\nFSProtocol=5\r\n[Sessions\\host]\r\nHostName=host\r\nPortNumber=23\r\nFSProtocol=2\r\n[Other]\r\nPortNumber=1\r\n";
        let list = ini(file.as_bytes());
        assert!(list.iter().all(|s| !s.1.contains_key("Password")));
        let found: Vec<Saved> = list.iter().filter_map(|(n, v)| convert(WINSCP, n, v)).map(|f| f.saved).collect();
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].host.as_str(), found[0].port, found[0].user.as_str()), ("db.example.com", 22, "admin"));
        assert_eq!(found[0].key_file, r"C:\Users\me\id.ppk");
        // The mark is at the start of the name when WinSCP writes it.
        assert!(found[0].name.starts_with("Work/") && found[0].name.ends_with("База"));
        assert_eq!((found[1].name.as_str(), found[1].port), ("", 23));
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain(file.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(ini(&utf16).len(), 3);
    }

    #[test]
    fn decodes_and_expands() {
        assert_eq!(decode("%EF%BB%BF%D0%AF%20a%2"), "Я a%2");
        assert_eq!(decode("50%zz%"), "50%zz%");
        assert_eq!(decode("%я"), "%я");
        assert_eq!(expand("a%b"), "a%b");
        assert_eq!(expand("%PATH%/x%"), format!("{}/x%", std::env::var("PATH").unwrap()));
    }
}
