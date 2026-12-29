//! A secret that only the TPM of this computer can open. The key for it is made
//! inside the TPM and never leaves it.
use crate::ssh::Result;
use crate::store::{hex, unhex};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub type Secret = Zeroizing<[u8; 32]>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Sealed {
    /// Name of the key in the TPM.
    key: String,
    secret: String,
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub struct Provider;
    pub fn found() -> bool {
        false
    }
    impl Provider {
        pub fn tpm() -> Result<Self> {
            Err("only on Windows".into())
        }
        pub fn create(&self, _: &str) -> Result<()> {
            Err("only on Windows".into())
        }
        pub fn delete(&self, _: &str) {}
        pub fn run(&self, _: &str, _: &[u8], _: bool) -> Result<Zeroizing<Vec<u8>>> {
            Err("only on Windows".into())
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::core::{HRESULT, PCWSTR};

    /// A provider or a key, freed when dropped.
    pub struct Handle(usize);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { NCryptFreeObject(self.0) };
        }
    }

    pub struct Provider(Handle);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn check(step: &str, r: HRESULT) -> Result<()> {
        if r >= 0 { Ok(()) } else { Err(format!("{step}: {} ({r:#010x})", std::io::Error::from_raw_os_error(r)).into()) }
    }

    /// Asks Windows for the chip itself: the provider of its keys is always
    /// there and doesn't tell reliably what it can do.
    pub fn found() -> bool {
        use windows_sys::Win32::System::TpmBaseServices::*;
        let mut info = TPM_DEVICE_INFO::default();
        let r = unsafe { Tbsi_GetDeviceInfo(size_of_val(&info) as u32, (&raw mut info).cast()) };
        r == 0 && info.tpmVersion == TPM_VERSION_20
    }

    impl Provider {
        pub fn tpm() -> Result<Self> {
            Self::open(MS_PLATFORM_CRYPTO_PROVIDER)
        }

        /// The same functions without a TPM.
        #[cfg(test)]
        pub fn software() -> Result<Self> {
            Self::open(MS_KEY_STORAGE_PROVIDER)
        }

        fn open(name: PCWSTR) -> Result<Self> {
            let mut p = 0;
            check("opening the provider", unsafe { NCryptOpenStorageProvider(&mut p, name, 0) })?;
            Ok(Self(Handle(p)))
        }

        pub fn create(&self, name: &str) -> Result<()> {
            unsafe {
                let mut k = 0;
                check("creating a key", NCryptCreatePersistedKey(self.0.0, &mut k, NCRYPT_RSA_ALGORITHM, wide(name).as_ptr(), 0, 0))?;
                let k = Handle(k);
                for (what, value) in [(NCRYPT_LENGTH_PROPERTY, 2048u32), (NCRYPT_KEY_USAGE_PROPERTY, NCRYPT_ALLOW_DECRYPT_FLAG)] {
                    check("setting up the key", NCryptSetProperty(k.0, what, (&raw const value).cast(), 4, 0))?;
                }
                check("making the key", NCryptFinalizeKey(k.0, 0))
            }
        }

        fn key(&self, name: &str) -> Result<Handle> {
            let mut k = 0;
            check("finding the key", unsafe { NCryptOpenKey(self.0.0, &mut k, wide(name).as_ptr(), 0, 0) })?;
            Ok(Handle(k))
        }

        pub fn delete(&self, name: &str) {
            if let Ok(k) = self.key(name) {
                // Frees the handle as well, unless it fails.
                if unsafe { NCryptDeleteKey(k.0, 0) } >= 0 {
                    std::mem::forget(k);
                }
            }
        }

        pub fn run(&self, name: &str, input: &[u8], encrypt: bool) -> Result<Zeroizing<Vec<u8>>> {
            let k = self.key(name)?;
            let padding = BCRYPT_OAEP_PADDING_INFO { pszAlgId: BCRYPT_SHA256_ALGORITHM, pbLabel: std::ptr::null_mut(), cbLabel: 0 };
            let mut out = Zeroizing::new(vec![0; 256]);
            let mut n = 0;
            let f = if encrypt { NCryptEncrypt } else { NCryptDecrypt };
            let flags = NCRYPT_PAD_OAEP_FLAG;
            check(if encrypt { "encrypting" } else { "decrypting" }, unsafe { f(k.0, input.as_ptr(), input.len() as u32, (&raw const padding).cast(), out.as_mut_ptr(), out.len() as u32, &mut n, flags) })?;
            out.truncate(n as usize);
            Ok(out)
        }
    }
}
use imp::Provider;

/// Whether this computer has a TPM 2.0. The first call may take a moment.
pub fn available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(imp::found)
}

/// Makes a key in the TPM and a secret that it protects. Takes seconds.
pub fn create() -> Result<(Sealed, Secret)> {
    create_with(&Provider::tpm()?)
}

fn create_with(p: &Provider) -> Result<(Sealed, Secret)> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut random = [0; 8];
    let mut secret = Secret::default();
    SystemRandom::new().fill(&mut random).map_err(|_| "no random numbers")?;
    SystemRandom::new().fill(&mut *secret).map_err(|_| "no random numbers")?;
    let key = format!("Winminal {}", hex(&random));
    p.create(&key)?;
    let sealed = p.run(&key, &*secret, true).map(|s| Sealed { key: key.clone(), secret: hex(&s) });
    // Nobody finds out later that the way back doesn't work.
    match sealed.and_then(|s| if open_with(p, &s)? == secret { Ok(s) } else { Err("the TPM gave a wrong answer".into()) }) {
        Ok(s) => Ok((s, secret)),
        Err(e) => {
            p.delete(&key);
            Err(e)
        }
    }
}

pub fn open(s: &Sealed) -> Result<Secret> {
    open_with(&Provider::tpm()?, s)
}

fn open_with(p: &Provider, s: &Sealed) -> Result<Secret> {
    let plain = p.run(&s.key, &unhex(&s.secret).ok_or("damaged settings")?, false)?;
    Ok(Zeroizing::new(plain.as_slice().try_into()?))
}

/// The secret can't be opened by anyone after this.
pub fn delete(s: &Sealed) {
    if let Ok(p) = Provider::tpm() {
        p.delete(&s.key);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Wine doesn't have such keys; run it on Windows"]
    fn opens_only_with_its_key() {
        let p = Provider::software().unwrap();
        let (a, secret) = create_with(&p).unwrap();
        assert!(open_with(&p, &a).unwrap() == secret);
        let (b, _) = create_with(&p).unwrap();
        assert!(open_with(&p, &Sealed { key: b.key.clone(), ..a.clone() }).is_err());
        p.delete(&a.key);
        p.delete(&b.key);
        assert!(open_with(&p, &a).is_err());
    }
}
