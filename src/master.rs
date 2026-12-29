//! The optional master password. With it a saved password is encrypted twice:
//! with a key made from the master password, then by Windows. So neither the
//! file alone nor a program of the same user can read it. The key can also need
//! the TPM, then guessing is only possible on this very computer.
use crate::store::{hex, protect, unhex, unprotect};
use crate::tpm;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use zeroize::Zeroizing;

/// Wiped from the memory when dropped.
pub type Key = Zeroizing<[u8; 32]>;

/// What is stored to check the password and to make the key from it.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Master {
    salt: String,
    memory_kb: u32,
    rounds: u32,
    /// A known text, encrypted like the passwords.
    check: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm: Option<tpm::Sealed>,
}

const CHECK: &[u8] = b"winminal";
/// Makes each guess take a noticeable time and a lot of memory.
const MEMORY_KB: u32 = 64 * 1024;
const ROUNDS: u32 = 3;

fn derive(password: &str, salt: &[u8], memory_kb: u32, rounds: u32) -> Option<Key> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let mut key = Key::default();
    let params = Params::new(memory_kb, rounds, 1, Some(32)).ok()?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(password.as_bytes(), salt, &mut *key).ok()?;
    Some(key)
}

/// A key that needs both.
fn combine(key: &Key, secret: &tpm::Secret) -> Key {
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &**secret);
    let mut out = Key::default();
    out.copy_from_slice(ring::hmac::sign(&k, &**key).as_ref());
    out
}

fn cipher(key: &Key) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &**key).expect("the length is right"))
}

/// `place` isn't secret, but `open` needs the same one.
pub fn seal(key: &Key, text: &[u8], place: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0; NONCE_LEN];
    SystemRandom::new().fill(&mut out).ok()?;
    let nonce = Nonce::try_assume_unique_for_key(&out).ok()?;
    let mut body = text.to_vec();
    cipher(key).seal_in_place_append_tag(nonce, Aad::from(place), &mut body).ok()?;
    out.extend(body);
    Some(out)
}

pub fn open(key: &Key, sealed: &[u8], place: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (nonce, body) = sealed.split_at_checked(NONCE_LEN)?;
    let mut body = Zeroizing::new(body.to_vec());
    let n = cipher(key).open_in_place(Nonce::try_assume_unique_for_key(nonce).ok()?, Aad::from(place), &mut body).ok()?.len();
    body.truncate(n);
    Some(body)
}

impl Master {
    /// Slow, by intention; even slower with the TPM.
    pub fn new(password: &str, with_tpm: bool) -> Result<(Self, Key), String> {
        const FAILED: &str = "Windows couldn't encrypt anything, so nothing was changed";
        let mut salt = [0; 16];
        SystemRandom::new().fill(&mut salt).map_err(|_| FAILED)?;
        let mut key = derive(password, &salt, MEMORY_KB, ROUNDS).ok_or("There isn't enough memory")?;
        let mut tpm = None;
        if with_tpm {
            let (sealed, secret) = tpm::create().map_err(|e| format!("The TPM can't be used, so nothing was changed: {e}"))?;
            key = combine(&key, &secret);
            tpm = Some(sealed);
        }
        match seal(&key, CHECK, b"").and_then(|c| protect(&c, b"")) {
            Some(check) => Ok((Self { salt: hex(&salt), memory_kb: MEMORY_KB, rounds: ROUNDS, check: hex(&check), tpm }, key)),
            None => {
                tpm.iter().for_each(tpm::delete);
                Err(FAILED.into())
            }
        }
    }

    pub fn unlock(&self, password: &str) -> Result<Key, String> {
        const FOREIGN: &str = "Windows can't read the saved passwords. They were saved by another user or on another computer.";
        let check = unhex(&self.check).and_then(|c| unprotect(&c, b"")).ok_or(FOREIGN)?;
        let mut key = unhex(&self.salt).and_then(|s| derive(password, &s, self.memory_kb, self.rounds)).ok_or("The settings are damaged, or there isn't enough memory")?;
        if let Some(t) = &self.tpm {
            let secret = tpm::open(t).map_err(|e| format!("The TPM can't open the saved passwords. It may have been cleared or replaced. {e}"))?;
            key = combine(&key, &secret);
        }
        if open(&key, &check, b"").is_some_and(|c| *c == CHECK) { Ok(key) } else { Err("Wrong master password".into()) }
    }
}

/// Whether someone who knows how people choose passwords would guess it soon.
/// Common words and simple rows count as one character.
pub fn weak(password: &str) -> bool {
    const COMMON: [&str; 34] = [
        "password", "passwort", "passw0rd", "p@ssw0rd", "p@ssword", "qwerty", "qwertz", "asdfgh", "zxcvbn", "1q2w3e", "q1w2e3", "admin", "administrator",
        "letmein", "welcome", "iloveyou", "monkey", "dragon", "master", "secret", "winminal", "windows", "root", "user", "login", "test",
        "пароль", "gfhjkm", "йцукен", "фывапр", "привет", "ghbdtn", "люблю", "секрет",
    ];
    let mut text = password.to_lowercase();
    if password.chars().count() < 12 {
        return true;
    }
    for w in COMMON {
        text = text.replace(w, "\u{1}");
    }
    let c: Vec<i64> = text.chars().map(|c| c as i64).collect();
    // Rows like 1234, dcba or aaaa.
    let step = |i: usize| c[i] - c[i - 1];
    let simple = (2..c.len()).filter(|&i| step(i) == step(i - 1) && step(i).abs() <= 1).count();
    let mut different = c.clone();
    different.sort();
    different.dedup();
    c.len() - simple < 10 || different.len() < 6
}

#[derive(Default)]
struct Inner {
    key: Option<Key>,
    used: Option<Instant>,
    /// Without use for so long the key is forgotten.
    limit: Option<Duration>,
}

impl Inner {
    fn left(&self) -> Option<Duration> {
        self.key.as_ref()?;
        Some(self.limit?.saturating_sub(self.used?.elapsed()))
    }

    fn check(&mut self) {
        if self.left() == Some(Duration::ZERO) {
            self.key = None;
        }
    }
}

/// Keeps the key while it is needed.
#[derive(Clone, Default)]
pub struct Vault {
    inner: Arc<Mutex<Inner>>,
    changed: Arc<Notify>,
}

impl Vault {
    pub fn set(&self, key: Option<Key>) {
        let mut v = self.inner.lock().unwrap();
        (v.key, v.used) = (key, Some(Instant::now()));
        self.changed.notify_one();
    }

    pub fn set_limit(&self, limit: Option<Duration>) {
        self.inner.lock().unwrap().limit = limit;
        self.changed.notify_one();
    }

    /// The program is being used.
    pub fn touch(&self) {
        let mut v = self.inner.lock().unwrap();
        v.check();
        v.used = Some(Instant::now());
    }

    /// A copy that wipes itself.
    pub fn key(&self) -> Option<Key> {
        let mut v = self.inner.lock().unwrap();
        v.check();
        v.key.clone()
    }

    pub fn is_open(&self) -> bool {
        self.key().is_some()
    }

    /// Forgets the key in time, also while nobody looks at the window.
    pub async fn watch(self, locked: impl Fn() + Send) {
        loop {
            let left = {
                let mut v = self.inner.lock().unwrap();
                let had = v.key.is_some();
                v.check();
                if had && v.key.is_none() {
                    locked();
                }
                v.left()
            };
            match left {
                Some(d) => tokio::select! {
                    _ = tokio::time::sleep(d) => {}
                    _ = self.changed.notified() => {}
                },
                None => self.changed.notified().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_key_opens() {
        let key = |p| derive(p, b"saltsaltsaltsalt", 64, 1).unwrap();
        let text = "пароль".as_bytes();
        let sealed = seal(&key("one"), text, b"a:22").unwrap();
        assert_eq!(**open(&key("one"), &sealed, b"a:22").unwrap(), *text);
        assert!(open(&key("two"), &sealed, b"a:22").is_none());
        assert!(open(&key("one"), &sealed, b"b:22").is_none(), "good for another server");
        assert!(open(&key("one"), &sealed[..10], b"a:22").is_none());
        let mut damaged = sealed.clone();
        damaged[15] ^= 1;
        assert!(open(&key("one"), &damaged, b"a:22").is_none());
        // The same password never looks the same.
        assert_ne!(seal(&key("one"), text, b"a:22").unwrap(), sealed);
        let with = combine(&key("one"), &Zeroizing::new([1; 32]));
        assert!(with != key("one") && with != combine(&key("one"), &Zeroizing::new([2; 32])) && with != combine(&key("two"), &Zeroizing::new([1; 32])));
    }

    #[test]
    fn recognizes_weak_passwords() {
        for p in ["", "Tr0ub4dor&3", "password1234", "123456789012", "aaaaaaaaaaaaaaaa", "abababababababab", "qwertyqwerty12", "Winminal2026!", "Пароль123456", "abcdefghijklmnop"] {
            assert!(weak(p), "{p}");
        }
        for p in ["correct horse battery", "кот ушёл гулять ночью", "vR7#kd92LmQx!", "зелёный-трамвай-82"] {
            assert!(!weak(p), "{p}");
        }
    }

    #[tokio::test]
    async fn forgets_the_key_without_use() {
        let v = Vault::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(v.clone().watch(move || {
            let _ = tx.send(());
        }));
        v.set(Some(Key::default()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(v.is_open());
        v.set_limit(Some(Duration::from_millis(400)));
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            v.touch();
        }
        assert!(v.is_open() && rx.try_recv().is_err());
        tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
        assert!(v.inner.lock().unwrap().key.is_none());
        // Coming back doesn't open it again.
        v.touch();
        assert!(!v.is_open());
    }

    #[cfg(windows)]
    #[test]
    fn protects_passwords() {
        use crate::store::{decrypt, encrypt, is_old, needs_master};
        let (master, key) = Master::new("correct horse", false).map_err(|_| "").unwrap();
        let secret = encrypt("p@ss", Some(&key), "a:22").unwrap();
        let plain = encrypt("p@ss", None, "a:22").unwrap();
        assert!(needs_master(&secret) && !needs_master(&plain) && !is_old(&secret) && !is_old(&plain));
        assert!(decrypt(&secret, None, "a:22").is_none());
        assert!(decrypt(&secret, Some(&key), "b:22").is_none() && decrypt(&plain, None, "b:22").is_none());
        assert_eq!(**decrypt(&plain, Some(&key), "a:22").unwrap(), *"p@ss");
        let text = serde_json::to_string(&master).unwrap();
        assert!(!text.contains("tpm"));
        let again: Master = serde_json::from_str(&text).unwrap();
        assert_eq!(**decrypt(&secret, Some(&again.unlock("correct horse").unwrap()), "a:22").unwrap(), *"p@ss");
        assert_eq!(again.unlock("wrong").unwrap_err(), "Wrong master password");
        // As saved by the versions up to 0.1.4.
        let old = hex(&protect(b"old", b"").unwrap());
        let old_master = format!("master:{}", hex(&protect(&seal(&key, b"old", b"").unwrap(), b"").unwrap()));
        for s in [old, old_master] {
            assert!(is_old(&s));
            assert_eq!(**decrypt(&s, Some(&key), "a:22").unwrap(), *"old");
        }
    }
}
