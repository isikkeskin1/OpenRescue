use crate::error::{BackupError, Result};
use aes::Aes256;
use aes::cipher::{Block, BlockModeDecrypt, InnerIvInit, KeyInit};
use aes_kw::KwAes256;
use hmac::Mac;
use rescue_core::Source;
use zeroize::{Zeroize, Zeroizing};

pub(crate) type Key = Zeroizing<[u8; 32]>;

const BLOCK: u64 = 16;

/// PBKDF2 with a callback every few thousand rounds, so that ten million
/// rounds can report progress and be cancelled.
pub(crate) fn pbkdf2<M: Mac + KeyInit + Clone>(
    password: &[u8],
    salt: &[u8],
    rounds: u32,
    out: &mut [u8],
    tick: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<()> {
    const STEP: u32 = 4096;
    let keyed = <M as KeyInit>::new_from_slice(password)
        .map_err(|_| BackupError::damaged("the password could not be used as a key"))?;
    for (i, chunk) in out.chunks_mut(M::output_size()).enumerate() {
        let mut mac = keyed.clone();
        mac.update(salt);
        mac.update(&(i as u32 + 1).to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        chunk.copy_from_slice(&u[..chunk.len()]);
        for round in 1..rounds {
            if round % STEP == 0 {
                tick(STEP.into())?;
            }
            let mut mac = keyed.clone();
            mac.update(&u);
            u = mac.finalize().into_bytes();
            for (o, b) in chunk.iter_mut().zip(&u) {
                *o ^= b;
            }
        }
        tick(u64::from((rounds.max(1) - 1) % STEP) + 1)?;
        u.as_mut_slice().zeroize();
    }
    Ok(())
}

/// RFC 3394 unwrap of a 256-bit key. `None` when the integrity check fails.
pub(crate) fn unwrap_key(kek: &Key, wrapped: &[u8; 40]) -> Option<Key> {
    let mut out = Zeroizing::new([0; 32]);
    KwAes256::new((&**kek).into())
        .unwrap_key(wrapped, &mut *out)
        .ok()?;
    Some(out)
}

/// Decrypts AES-256-CBC with a zero IV at any offset, so an encrypted file can
/// be read like any other source without holding it in memory.
pub(crate) struct CbcSource<S> {
    inner: S,
    cipher: Aes256,
    len: u64,
}

impl<S: Source> CbcSource<S> {
    /// Ciphertext after the last whole block cannot be decrypted and is left
    /// out. The length still includes any padding.
    pub fn new(inner: S, key: &Key) -> Self {
        Self {
            len: inner.len() / BLOCK * BLOCK,
            cipher: Aes256::new((&**key).into()),
            inner,
        }
    }

    pub fn has_partial_block(&self) -> bool {
        self.inner.len() != self.len
    }

    /// The last block, for padding checks.
    pub fn last_block(&self) -> rescue_core::Result<Option<[u8; 16]>> {
        if self.len == 0 {
            return Ok(None);
        }
        let mut b = [0; 16];
        self.read_exact_at(self.len - BLOCK, &mut b)?;
        Ok(Some(b))
    }
}

/// PKCS#7 padding length, if the block ends in valid padding.
pub(crate) fn padding(last: &[u8; 16]) -> Option<u64> {
    let n = last[15];
    let valid = (1..=16).contains(&n) && last[16 - usize::from(n)..].iter().all(|b| *b == n);
    valid.then_some(n.into())
}

impl<S: Source> Source for CbcSource<S> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rescue_core::Result<usize> {
        const MAX: u64 = 1 << 20;
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let start = offset / BLOCK * BLOCK;
        let want = (buf.len() as u64).min(self.len - offset).min(MAX);
        let end = (offset + want).div_ceil(BLOCK) * BLOCK;
        let mut iv = Block::<Aes256>::default();
        if start > 0 {
            self.inner.read_exact_at(start - BLOCK, &mut iv)?;
        }
        let mut blocks = vec![Block::<Aes256>::default(); ((end - start) / BLOCK) as usize];
        let raw = Block::<Aes256>::slice_as_flattened_mut(&mut blocks);
        self.inner.read_exact_at(start, raw)?;
        cbc::Decryptor::inner_iv_init(self.cipher.clone(), &iv).decrypt_blocks(&mut blocks);
        let raw = Block::<Aes256>::slice_as_flattened(&blocks);
        let skip = (offset - start) as usize;
        let n = want as usize;
        buf[..n].copy_from_slice(&raw[skip..skip + n]);
        Ok(n)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hmac::Hmac;
    use proptest::prelude::*;
    use rescue_core::MemorySource;
    use sha1::Sha1;
    use sha2::Sha256;

    pub fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn kdf<M: Mac + KeyInit + Clone>(pw: &str, salt: &str, rounds: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        pbkdf2::<M>(
            pw.as_bytes(),
            salt.as_bytes(),
            rounds,
            &mut out,
            &mut |_| Ok(()),
        )
        .unwrap();
        out
    }

    #[test]
    fn pbkdf2_sha1_rfc_6070() {
        let f = kdf::<Hmac<Sha1>>;
        assert_eq!(
            f("password", "salt", 1, 20),
            hex("0c60c80f961f0e71f3a9b524af6012062fe037a6")
        );
        assert_eq!(
            f("password", "salt", 2, 20),
            hex("ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957")
        );
        assert_eq!(
            f("password", "salt", 4096, 20),
            hex("4b007901b765489abead49d926f721d065a429c1")
        );
        assert_eq!(
            f(
                "passwordPASSWORDpassword",
                "saltSALTsaltSALTsaltSALTsaltSALTsalt",
                4096,
                25
            ),
            hex("3d2eec4fe41c849b80c8d83662c0e44a8b291a964cf2f07038")
        );
    }

    #[test]
    fn pbkdf2_sha256_rfc_7914() {
        assert_eq!(
            kdf::<Hmac<Sha256>>("passwd", "salt", 1, 64),
            hex(
                "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc
                 49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783"
            )
        );
    }

    #[test]
    fn key_wrap_rfc_3394_section_4_6() {
        let mut kek = Zeroizing::new([0; 32]);
        (0..32u8).for_each(|i| kek[usize::from(i)] = i);
        let wrapped: [u8; 40] = hex("28C9F404C4B810F4 CBCCB35CFB87F826 3F5786E2D80ED326
             CBC7F0E71A99F43B FB988B9B7A02DD21")
        .try_into()
        .unwrap();
        let plain = hex("00112233445566778899AABBCCDDEEFF000102030405060708090A0B0C0D0E0F");
        assert_eq!(unwrap_key(&kek, &wrapped).unwrap().as_slice(), plain);
        let mut bad = wrapped;
        bad[7] ^= 1;
        assert!(unwrap_key(&kek, &bad).is_none());
    }

    #[test]
    fn cbc_nist_sp800_38a_f_2_6() {
        let key = Zeroizing::new(
            <[u8; 32]>::try_from(hex(
                "603deb1015ca71be2b73aef0857d7781 1f352c073b6108d72d9810a30914dff4",
            ))
            .unwrap(),
        );
        // Backups use a zero IV, so the published IV goes in as ciphertext
        // block zero and the check covers every block after it.
        let data = hex("000102030405060708090a0b0c0d0e0f
             f58c4c04d6e5f1ba779eabfb5f7bfbd6 9cfc4e967edb808d679f777bc6702c7d
             39f23369a9d9bacfa530e26304231461 b2eb05e2c39be9fcda6c19078c6a9d1b");
        let plain = hex(
            "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
             30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710",
        );
        let src = CbcSource::new(MemorySource(data), &key);
        assert_eq!(src.read_vec(16, 64).unwrap(), plain);
        for start in 0..64 {
            for end in start..=64 {
                let got = src.read_vec(16 + start as u64, end - start).unwrap();
                assert_eq!(got, plain[start..end]);
            }
        }
    }

    #[test]
    fn padding_is_strict() {
        let mut b = [0u8; 16];
        assert_eq!(padding(&b), None);
        b[15] = 1;
        assert_eq!(padding(&b), Some(1));
        b[15] = 2;
        assert_eq!(padding(&b), None);
        assert_eq!(padding(&[16; 16]), Some(16));
        assert_eq!(padding(&[17; 16]), None);
    }

    #[test]
    fn derivation_can_be_cancelled_and_counts_rounds() {
        let mut out = [0; 32];
        let mut seen = 0;
        pbkdf2::<Hmac<Sha1>>(b"p", b"s", 10_000, &mut out, &mut |n| {
            seen += n;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, 20_000, "two output blocks of 10,000 rounds");
        let r = pbkdf2::<Hmac<Sha1>>(b"p", b"s", u32::MAX, &mut out, &mut |_| {
            Err(rescue_core::Error::Cancelled.into())
        });
        assert!(r.unwrap_err().is_cancelled());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]
        #[test]
        fn pbkdf2_matches_the_rustcrypto_crate(pw: Vec<u8>, salt: Vec<u8>, rounds in 1u32..50, len in 1usize..70) {
            let (mut a, mut b) = (vec![0; len], vec![0; len]);
            pbkdf2::<Hmac<Sha256>>(&pw, &salt, rounds, &mut a, &mut |_| Ok(())).unwrap();
            ::pbkdf2::pbkdf2_hmac::<Sha256>(&pw, &salt, rounds, &mut b);
            prop_assert_eq!(a, b);
        }
    }
}
