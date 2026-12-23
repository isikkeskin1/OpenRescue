//! The backup keybag: a tag-length-value list holding key derivation
//! parameters and one wrapped key per protection class.

use crate::crypto::{Key, pbkdf2, unwrap_key};
use crate::error::{BackupError, Result};
use hmac::Hmac;
use rescue_core::Job;
use sha1::Sha1;
use sha2::Sha256;
use std::collections::HashMap;
use zeroize::Zeroizing;

/// Real backups use 10,000,000 and 10,000 rounds. Counts come from the backup,
/// so without a limit a hostile one could keep the computer busy for hours.
const MAX_DPIC: u32 = 20_000_000;
const MAX_ITER: u32 = 1_000_000;
const MAX_LEN: usize = 1 << 20;
const MAX_CLASSES: usize = 256;

/// The class key is wrapped with the password-derived key.
const WRAP_PASSWORD: u32 = 2;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Class {
    number: Option<u32>,
    wrap: u32,
    key: Option<[u8; 40]>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Keybag {
    salt: Vec<u8>,
    iter: u32,
    /// Salt and rounds of the extra SHA-256 stage, added in iOS 10.2.
    first_stage: Option<(Vec<u8>, u32)>,
    classes: Vec<Class>,
}

pub(crate) struct ClassKeys {
    keys: HashMap<u32, Key>,
    /// Classes whose key failed its integrity check although others passed.
    pub damaged: Vec<u32>,
}

impl ClassKeys {
    pub fn unwrap_file_key(&self, class: u32, wrapped: &[u8; 40]) -> Option<Key> {
        unwrap_key(self.keys.get(&class)?, wrapped)
    }
}

impl Keybag {
    pub fn parse(blob: &[u8]) -> Result<Self> {
        if blob.len() > MAX_LEN {
            return Err(BackupError::damaged("the keybag is implausibly large"));
        }
        let mut bag = Self::default();
        let (mut salt, mut iter, mut dpsl, mut dpic) = (None, None, None, None);
        let mut seen_uuid = false;
        let mut rest = blob;
        // A cut-off last record is ignored; what is missing shows up below.
        while let Some((head, tail)) = rest.split_first_chunk::<8>() {
            let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
            let Some((data, next)) = tail.split_at_checked(len) else {
                break;
            };
            rest = next;
            let number = <[u8; 4]>::try_from(data).ok().map(u32::from_be_bytes);
            match (&head[..4], bag.classes.last_mut()) {
                // The first UUID names the keybag, later ones start a class.
                (b"UUID", _) if !seen_uuid => seen_uuid = true,
                (b"UUID", _) => {
                    if bag.classes.len() == MAX_CLASSES {
                        return Err(BackupError::damaged("the keybag has too many classes"));
                    }
                    bag.classes.push(Class::default());
                }
                (b"CLAS", Some(c)) => c.number = number,
                (b"WRAP", Some(c)) => c.wrap = number.unwrap_or(0),
                (b"WPKY", Some(c)) => c.key = data.try_into().ok(),
                (b"SALT", None) => salt = Some(data.to_vec()),
                (b"ITER", None) => iter = number,
                (b"DPSL", None) => dpsl = Some(data.to_vec()),
                (b"DPIC", None) => dpic = number,
                _ => {}
            }
        }
        bag.salt = salt.ok_or_else(|| BackupError::damaged("the keybag has no salt"))?;
        bag.iter = bounded(iter, MAX_ITER)?;
        bag.first_stage = match (dpsl, dpic) {
            (None, None) => None,
            (Some(s), n) => Some((s, bounded(n, MAX_DPIC)?)),
            (None, Some(_)) => return Err(BackupError::damaged("the keybag lacks a salt")),
        };
        if !bag.classes.iter().any(Class::openable) {
            return Err(BackupError::damaged(
                "the keybag has no key that a password can open",
            ));
        }
        Ok(bag)
    }

    fn derive(&self, password: &str, job: &Job) -> Result<Key> {
        let first = self.first_stage.as_ref().map_or(0, |(_, n)| u64::from(*n));
        // 32 bytes from SHA-1 take two output blocks.
        job.set_total(first + 2 * u64::from(self.iter));
        let mut done = 0;
        job.set_done(0);
        let mut tick = |n| {
            done += n;
            job.set_done(done);
            Ok(job.check()?)
        };
        let mut stage = Zeroizing::new([0; 32]);
        let mut key = Zeroizing::new([0; 32]);
        let input: &[u8] = match &self.first_stage {
            Some((salt, rounds)) => {
                pbkdf2::<Hmac<Sha256>>(password.as_bytes(), salt, *rounds, &mut *stage, &mut tick)?;
                &*stage
            }
            None => password.as_bytes(),
        };
        pbkdf2::<Hmac<Sha1>>(input, &self.salt, self.iter, &mut *key, &mut tick)?;
        Ok(key)
    }

    pub fn unlock(&self, password: &str, job: &Job) -> Result<ClassKeys> {
        let derived = self.derive(password, job)?;
        let mut out = ClassKeys {
            keys: HashMap::new(),
            damaged: Vec::new(),
        };
        for c in self.classes.iter().filter(|c| c.openable()) {
            let (Some(number), Some(wrapped)) = (c.number, &c.key) else {
                continue;
            };
            match unwrap_key(&derived, wrapped) {
                Some(k) => drop(out.keys.insert(number, k)),
                None => out.damaged.push(number),
            }
        }
        // The unwrap is authenticated: one success proves the password, so
        // failures beside it are damage and not a wrong password.
        if out.keys.is_empty() {
            return Err(BackupError::WrongPassword);
        }
        Ok(out)
    }
}

impl Class {
    fn openable(&self) -> bool {
        self.wrap & WRAP_PASSWORD != 0 && self.number.is_some() && self.key.is_some()
    }
}

fn bounded(rounds: Option<u32>, max: u32) -> Result<u32> {
    match rounds {
        Some(n) if (1..=max).contains(&n) => Ok(n),
        Some(n) => Err(BackupError::Damaged(format!(
            "the keybag asks for {n} key derivation rounds, outside the accepted range"
        ))),
        None => Err(BackupError::damaged("the keybag has no round count")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::tests::hex;
    use crate::testkit::{BagSpec, keybag};
    use proptest::prelude::*;

    #[test]
    fn derivation_matches_python_hashlib() {
        // hashlib.pbkdf2_hmac('sha1', hashlib.pbkdf2_hmac('sha256',
        //   b'correct horse', bytes(range(20)), 1234, 32), bytes(range(20,40)), 567, 32)
        // which is the call sequence of iphone_backup_decrypt.
        let bag = Keybag {
            salt: (20..40).collect(),
            iter: 567,
            first_stage: Some(((0..20).collect(), 1234)),
            classes: vec![],
        };
        let key = bag.derive("correct horse", &Job::new()).unwrap();
        assert_eq!(
            key.as_slice(),
            hex("9ee6a59ecffeda99bcb94af48a650bddeeb3af4e5e1046beb685bdad956f702b")
        );
        let old = Keybag {
            first_stage: None,
            ..bag
        };
        let key = old.derive("correct horse", &Job::new()).unwrap();
        assert_eq!(
            key.as_slice(),
            hex("b63cc74fca012f90e9303f9897aefacb4e1528543fdb3bc7ebd821a004b0e4d8")
        );
    }

    #[test]
    fn hostile_round_counts_are_refused_before_any_work() {
        for (dpic, iter) in [(u32::MAX, 1), (0, 1), (1, u32::MAX), (1, 0)] {
            let spec = BagSpec {
                dpic,
                iter,
                derive: false,
                ..BagSpec::default()
            };
            let r = Keybag::parse(&keybag(&spec).0);
            assert!(matches!(r, Err(BackupError::Damaged(_))), "{dpic} {iter}");
        }
    }

    #[test]
    fn one_damaged_class_key_does_not_look_like_a_wrong_password() {
        let spec = BagSpec::default();
        let (mut blob, _) = keybag(&spec);
        let at = blob.windows(4).position(|w| w == b"WPKY").unwrap();
        blob[at + 12] ^= 0xff;
        let keys = Keybag::parse(&blob)
            .unwrap()
            .unlock(spec.password, &Job::new())
            .unwrap();
        assert_eq!(keys.damaged.len(), 1);
        assert!(!keys.keys.is_empty());
    }

    proptest! {
        #[test]
        fn random_blobs_never_panic(blob: Vec<u8>) {
            let _ = Keybag::parse(&blob);
        }

        #[test]
        fn mutated_keybags_never_panic(at in any::<prop::sample::Index>(), b: u8, cut in any::<prop::sample::Index>()) {
            let (mut blob, _) = keybag(&BagSpec { derive: false, ..BagSpec::default() });
            let i = at.index(blob.len());
            blob[i] = b;
            let _ = Keybag::parse(&blob);
            blob.truncate(cut.index(blob.len()));
            let _ = Keybag::parse(&blob);
        }
    }
}
