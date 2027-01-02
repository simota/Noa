use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::device::PublicKey;

const PREFIX: &str = "SHA256:";
const DIGEST_SYMBOLS: usize = 43;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint(String);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("a fingerprint is `SHA256:` and 43 base64 characters, as `ssh-keygen -l` prints it")]
pub struct InvalidFingerprint;

impl PublicKey {
    pub fn fingerprint(&self) -> Fingerprint {
        let digest = sha256_of_one_block(&self.blob());
        Fingerprint(format!("{PREFIX}{}", unpadded_base64(&digest)))
    }
}

impl FromStr for Fingerprint {
    type Err = InvalidFingerprint;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digest = text.strip_prefix(PREFIX).ok_or(InvalidFingerprint)?;
        let valid =
            digest.len() == DIGEST_SYMBOLS && digest.bytes().all(|symbol| BASE64.contains(&symbol));
        valid
            .then(|| Self(text.to_owned()))
            .ok_or(InvalidFingerprint)
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = InvalidFingerprint;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Fingerprint> for String {
    fn from(fingerprint: Fingerprint) -> Self {
        fingerprint.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn unpadded_base64(bytes: &[u8]) -> String {
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let mut padded = [0; 4];
        padded[1..=group.len()].copy_from_slice(group);
        let bits = u32::from_be_bytes(padded);
        for symbol in 0..=group.len() {
            let index = bits >> (18 - 6 * symbol) & 63;
            text.push(char::from(BASE64[index as usize]));
        }
    }
    text
}

/// FIPS 180-4 §5.3.3.
const INITIAL_HASH: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// FIPS 180-4 §4.2.2.
const ROUND_CONSTANTS: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// FIPS 180-4 §5.1.1: at most 55 bytes leave room for the padding in one block.
fn sha256_of_one_block(message: &[u8]) -> [u8; 32] {
    assert!(message.len() <= 55, "{} bytes", message.len());
    let mut block = [0u8; 64];
    block[..message.len()].copy_from_slice(message);
    block[message.len()] = 0x80;
    block[56..].copy_from_slice(&(message.len() as u64 * 8).to_be_bytes());

    let mut schedule = [0u32; 64];
    for (word, bytes) in schedule.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for t in 16..64 {
        let (early, late) = (schedule[t - 15], schedule[t - 2]);
        let sigma0 = early.rotate_right(7) ^ early.rotate_right(18) ^ early >> 3;
        let sigma1 = late.rotate_right(17) ^ late.rotate_right(19) ^ late >> 10;
        schedule[t] = schedule[t - 16]
            .wrapping_add(sigma0)
            .wrapping_add(schedule[t - 7])
            .wrapping_add(sigma1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = INITIAL_HASH;
    for (constant, word) in ROUND_CONSTANTS.iter().zip(schedule) {
        let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = e & f ^ !e & g;
        let t1 = h
            .wrapping_add(sum1)
            .wrapping_add(choice)
            .wrapping_add(*constant)
            .wrapping_add(word);
        let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = a & b ^ a & c ^ b & c;
        let t2 = sum0.wrapping_add(majority);
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
    }

    let mut digest = [0; 32];
    let state = [a, b, c, d, e, f, g, h];
    for ((bytes, initial), word) in digest
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(INITIAL_HASH)
        .zip(state)
    {
        *bytes = initial.wrapping_add(word).to_be_bytes();
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIST SHA-256 example (FIPS 180-4, one block) and the empty message.
    #[test]
    fn sha256_agrees_with_the_published_digests() {
        let hex = |message: &[u8]| -> String {
            sha256_of_one_block(message)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    /// Fingerprints printed by `ssh-keygen -lf`.
    #[test]
    fn a_fingerprint_is_the_one_ssh_keygen_prints() {
        for (key, fingerprint) in [
            (
                "AAAAC3NzaC1lZDI1NTE5AAAAIIzn5xo5TsdRcSIzwXFsC4M8HMM8jcvBOkp06kaTHpZO",
                "SHA256:AT3U6F37IodF3pJaQqaoawaFWtfaRL5NkVzR+Yif0sM",
            ),
            (
                "AAAAC3NzaC1lZDI1NTE5AAAAILIocSljKNDlS/rjQCAcN0lsrRGFXNkd/jWJ/1Fvygp4",
                "SHA256:l4LdypV1a2exv+PnTqtZFt0G5evK/63zYVLvUpNpIoQ",
            ),
            (
                "AAAAC3NzaC1lZDI1NTE5AAAAIOmcsw3xLdWcbYNZiNeMbSmyRMGRX6nOb233S8Nmv26h",
                "SHA256:Y5ROmvLVJ0XVgUbBcDAwFTpZ/8PsfovBqkKSPEVpA+I",
            ),
            (
                "AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g",
                "SHA256:mKqU+0K8OhKmA8bBQi9Rz0Q5l7/g160hIP+rJYSTNj4",
            ),
        ] {
            let key: PublicKey = format!("ssh-ed25519 {key}").parse().unwrap();
            assert_eq!(key.fingerprint().to_string(), fingerprint);
            assert_eq!(fingerprint.parse(), Ok(key.fingerprint()));
        }
    }

    #[test]
    fn a_fingerprint_is_parsed_whole() {
        let good = "SHA256:mKqU+0K8OhKmA8bBQi9Rz0Q5l7/g160hIP+rJYSTNj4";
        for bad in [
            "",
            "SHA256:",
            &good[7..],
            &good[..good.len() - 1],
            &format!("{good}="),
            &format!("{good}\n"),
            &good.replace("SHA256", "MD5"),
            &good.replace('+', "-"),
        ] {
            assert_eq!(
                bad.parse::<Fingerprint>(),
                Err(InvalidFingerprint),
                "{bad:?}"
            );
        }
    }
}
