//! The optional master password. With it a saved password is encrypted twice:
//! with a key made from the master password, then by Windows. So neither the
//! file alone nor a program of the same user can read it.
use crate::store::{hex, protect, unhex, unprotect};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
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

fn cipher(key: &Key) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &**key).expect("the length is right"))
}

pub fn seal(key: &Key, text: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0; NONCE_LEN];
    SystemRandom::new().fill(&mut out).ok()?;
    let nonce = Nonce::try_assume_unique_for_key(&out).ok()?;
    let mut body = text.to_vec();
    cipher(key).seal_in_place_append_tag(nonce, Aad::empty(), &mut body).ok()?;
    out.extend(body);
    Some(out)
}

pub fn open(key: &Key, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, body) = sealed.split_at_checked(NONCE_LEN)?;
    let mut body = body.to_vec();
    let n = cipher(key).open_in_place(Nonce::try_assume_unique_for_key(nonce).ok()?, Aad::empty(), &mut body).ok()?.len();
    body.truncate(n);
    Some(body)
}

impl Master {
    pub fn new(password: &str) -> Option<(Self, Key)> {
        let mut salt = [0; 16];
        SystemRandom::new().fill(&mut salt).ok()?;
        let key = derive(password, &salt, MEMORY_KB, ROUNDS)?;
        let check = hex(&protect(&seal(&key, CHECK)?)?);
        Some((Self { salt: hex(&salt), memory_kb: MEMORY_KB, rounds: ROUNDS, check }, key))
    }

    pub fn unlock(&self, password: &str) -> Result<Key, &'static str> {
        const FOREIGN: &str = "Windows can't read the saved passwords. They were saved by another user or on another computer.";
        let check = unhex(&self.check).and_then(|c| unprotect(&c)).ok_or(FOREIGN)?;
        let key = unhex(&self.salt).and_then(|s| derive(password, &s, self.memory_kb, self.rounds)).ok_or("The settings are damaged")?;
        if open(&key, &check).as_deref() == Some(CHECK) { Ok(key) } else { Err("Wrong master password") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_key_opens() {
        let key = |p| derive(p, b"saltsaltsaltsalt", 64, 1).unwrap();
        let sealed = seal(&key("one"), "пароль".as_bytes()).unwrap();
        assert_eq!(open(&key("one"), &sealed).unwrap(), "пароль".as_bytes());
        assert!(open(&key("two"), &sealed).is_none());
        assert!(open(&key("one"), &sealed[..10]).is_none());
        let mut damaged = sealed.clone();
        damaged[15] ^= 1;
        assert!(open(&key("one"), &damaged).is_none());
        // The same password never looks the same.
        assert_ne!(seal(&key("one"), "пароль".as_bytes()).unwrap(), sealed);
    }

    #[cfg(windows)]
    #[test]
    fn protects_passwords() {
        use crate::store::{decrypt, encrypt, needs_master};
        let (master, key) = Master::new("correct horse").unwrap();
        let secret = encrypt("p@ss", Some(&key)).unwrap();
        assert!(needs_master(&secret) && !needs_master(&encrypt("p@ss", None).unwrap()));
        assert_eq!(decrypt(&secret, None), None);
        let text = serde_json::to_string(&master).unwrap();
        let again: Master = serde_json::from_str(&text).unwrap();
        assert_eq!(decrypt(&secret, Some(&again.unlock("correct horse").unwrap())).as_deref(), Some("p@ss"));
        assert_eq!(again.unlock("wrong").unwrap_err(), "Wrong master password");
        // Saved before the master password was set.
        assert_eq!(decrypt(&encrypt("old", None).unwrap(), Some(&key)).as_deref(), Some("old"));
    }
}
