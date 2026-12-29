//! New versions from GitHub: finds, checks and installs them.
//!
//! Each release is signed with a key that is not on GitHub. The signature covers
//! the version and the program, so nobody who gets into the repository can pass
//! off another program, or an old version as a new one.
use crate::ssh::Result;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const REPO: &str = "nizrael/winminal";
/// Ed25519; the other half is needed by scripts/release.sh.
const KEY: &str = "412b700f54d3930d72b08f315cc178dd6bd49ba40c6fe5678261912e2b9644ee";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LIMIT: u64 = 100 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Not checked yet, or the check failed.
    Unknown(Option<String>),
    Checking,
    Latest,
    Found(Release),
    /// Bytes so far, and all of them if known.
    Loading(Release, Arc<Bytes>),
    Failed(Release, String),
    /// The new version is running; this one has to close.
    Installed,
}

#[derive(Debug, Default)]
pub struct Bytes {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

impl PartialEq for Bytes {
    fn eq(&self, o: &Self) -> bool {
        std::ptr::eq(self, o)
    }
}

type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    rt: tokio::runtime::Handle,
    wake: Wake,
    /// Whether to check without being asked.
    pub auto: Arc<AtomicBool>,
}

impl Updater {
    /// With `auto`, checks now and then once a day.
    pub fn new(rt: tokio::runtime::Handle, auto: bool, wake: Wake) -> Self {
        let me = Self { state: Arc::new(Mutex::new(State::Unknown(None))), rt, wake, auto: Arc::new(auto.into()) };
        let daily = me.clone();
        me.rt.spawn(async move {
            clean_up().await;
            loop {
                if daily.auto.load(Relaxed) {
                    daily.check();
                }
                tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            }
        });
        me
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap() = s;
        (self.wake)();
    }

    /// Looks for a new version, unless one is already found or being installed.
    pub fn check(&self) {
        {
            let mut s = self.state.lock().unwrap();
            if !matches!(*s, State::Unknown(_) | State::Latest) {
                return;
            }
            *s = State::Checking;
        }
        let me = self.clone();
        self.rt.spawn_blocking(move || {
            me.set(match latest() {
                Ok(r) if newer(&r.version, VERSION) => State::Found(r),
                Ok(_) => State::Latest,
                Err(e) => State::Unknown(Some(e.to_string())),
            });
        });
    }

    pub fn install(&self) {
        let bytes = Arc::new(Bytes::default());
        let release = {
            let mut s = self.state.lock().unwrap();
            let (State::Found(r) | State::Failed(r, _)) = &*s else { return };
            let r = r.clone();
            *s = State::Loading(r.clone(), bytes.clone());
            r
        };
        let me = self.clone();
        self.rt.spawn_blocking(move || {
            let run = || -> Result<()> {
                let program = download(&release.version, &bytes)?;
                let exe = std::env::current_exe()?;
                replace(&exe, &program).map_err(|e| format!("can't replace {}: {e}", exe.display()))?;
                std::process::Command::new(&exe).arg(crate::store::RESTARTED).spawn()?;
                Ok(())
            };
            me.set(match run() {
                Ok(()) => State::Installed,
                Err(e) => State::Failed(release.clone(), e.to_string()),
            });
        });
    }
}

fn get(url: &str, seconds: u64) -> Result<ureq::http::Response<ureq::Body>> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent("Winminal")
        .build();
    match ureq::Agent::new_with_config(config).get(url).call() {
        Ok(r) => Ok(r),
        Err(ureq::Error::StatusCode(404)) => Err("nothing has been published there".into()),
        Err(e) => Err(format!("can't reach GitHub: {e}").into()),
    }
}

fn latest() -> Result<Release> {
    let mut r = get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), 30)?;
    let text = r.body_mut().with_config().limit(1 << 20).read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let tag = v["tag_name"].as_str().unwrap_or("");
    let version = tag.strip_prefix('v').filter(|v| parts(v).is_some()).ok_or("the latest release has an unknown version")?;
    let notes = v["body"].as_str().unwrap_or("").chars().filter(|c| *c != '\r').take(3000).collect();
    Ok(Release { version: version.into(), notes })
}

/// `1.2.3` as numbers; anything else is not a version.
fn parts(v: &str) -> Option<[u32; 3]> {
    let n: Vec<u32> = v.split('.').map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok())?).collect::<Option<_>>()?;
    n.try_into().ok()
}

fn newer(a: &str, b: &str) -> bool {
    parts(a) > parts(b)
}

fn download(version: &str, bytes: &Bytes) -> Result<Vec<u8>> {
    let base = format!("https://github.com/{REPO}/releases/download/v{version}/winminal.exe");
    let signature = get(&format!("{base}.sig"), 30)?.body_mut().with_config().limit(1000).read_to_string()?;
    let mut r = get(&base, 1800)?;
    bytes.total.store(r.body().content_length().unwrap_or(0), Relaxed);
    let mut from = r.body_mut().with_config().limit(LIMIT).reader();
    let (mut program, mut buf) = (vec![], vec![0u8; 64 * 1024]);
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        program.extend_from_slice(&buf[..n]);
        bytes.done.store(program.len() as u64, Relaxed);
    }
    if !signed(KEY, version, &program, &signature) {
        return Err("the signature of the new version is wrong, so it was not installed".into());
    }
    Ok(program)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn signed(key: &str, version: &str, program: &[u8], signature: &str) -> bool {
    use ring::{digest, signature as sig};
    let hash: String = digest::digest(&digest::SHA256, program).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let text = format!("winminal {version} {hash}\n");
    let (Some(key), Some(signature)) = (unhex(key), unhex(signature)) else { return false };
    sig::UnparsedPublicKey::new(&sig::ED25519, key).verify(text.as_bytes(), &signature).is_ok()
}

fn beside(exe: &Path, ending: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_owned();
    name.push(ending);
    exe.with_file_name(name)
}

/// Windows doesn't let a running program be overwritten, but renamed.
fn replace(exe: &Path, program: &[u8]) -> std::io::Result<()> {
    let (new, old) = (beside(exe, ".new"), beside(exe, ".old"));
    let put = || {
        std::fs::write(&new, program)?;
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old)?;
        std::fs::rename(&new, exe).inspect_err(|_| drop(std::fs::rename(&old, exe)))
    };
    put().inspect_err(|_| drop(std::fs::remove_file(&new)))
}

/// Removes the previous version, which may still be closing.
async fn clean_up() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = beside(&exe, ".old");
    for _ in 0..20 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.1.0", "0.1.0") && !newer("0.0.9", "0.1.0"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.+3", "1.2.3/../x", "1..3", "9.9.99999999999"] {
            assert!(!newer(bad, "0.0.0"), "{bad}");
        }
        assert!(parts(VERSION).is_some());
    }

    #[test]
    fn accepts_only_signed_programs() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key = hex(pair.public_key().as_ref());
        let text = "winminal 1.2.3 0000\n";
        assert!(!signed(&key, "1.2.3", b"program", &hex(pair.sign(text.as_bytes()).as_ref())));
        let hash = hex(ring::digest::digest(&ring::digest::SHA256, b"program").as_ref());
        let good = hex(pair.sign(format!("winminal 1.2.3 {hash}\n").as_bytes()).as_ref());
        assert!(signed(&key, "1.2.3", b"program", &format!("{good}\n")));
        assert!(!signed(&key, "1.2.4", b"program", &good));
        assert!(!signed(&key, "1.2.3", b"Program", &good));
        assert!(!signed(KEY, "1.2.3", b"program", &good));
        for bad in ["", "zz", "я", &good[2..]] {
            assert!(!signed(&key, "1.2.3", b"program", bad));
        }
    }

    #[test]
    fn replaces_the_program() {
        let dir = std::env::temp_dir().join(format!("winminal-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("winminal (2).exe");
        std::fs::write(&exe, "1").unwrap();
        for v in ["2", "3"] {
            replace(&exe, v.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), v);
        }
        assert_eq!(std::fs::read_to_string(beside(&exe, ".old")).unwrap(), "2");
        assert!(!beside(&exe, ".new").exists());
        // Failing leaves the program as it was.
        assert!(replace(&dir.join("missing.exe"), b"x").is_err());
        assert!(!dir.join("missing.exe.new").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
