//! 密码慢哈希与摘要工具：PBKDF2-HMAC-SHA256 + 常量时间比较 + SHA-256 十六进制摘要。

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use rand::RngCore;
use ring::pbkdf2;
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;
use subtle::ConstantTimeEq;

const PBKDF2_ITERATIONS: u32 = 100_000;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;
const PREFIX: &str = "pbkdf2_sha256";

pub fn hash_password(password: &str) -> Result<String, &'static str> {
    let mut salt = [0u8; SALT_LEN];
    rand::rng().fill_bytes(&mut salt);

    let mut derived = [0u8; HASH_LEN];
    let iters = NonZeroU32::new(PBKDF2_ITERATIONS).ok_or("invalid iterations")?;
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        &salt,
        password.as_bytes(),
        &mut derived,
    );

    Ok(format!(
        "{PREFIX}${PBKDF2_ITERATIONS}${}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(derived)
    ))
}

pub fn verify_password(stored_hash: &str, candidate: &str) -> bool {
    let parts: Vec<&str> = stored_hash.split('$').collect();
    if parts.len() != 4 || parts[0] != PREFIX {
        return false;
    }
    let Ok(iter_num) = parts[1].parse::<u32>() else {
        return false;
    };
    let Some(iters) = NonZeroU32::new(iter_num) else {
        return false;
    };
    let Ok(salt) = STANDARD_NO_PAD.decode(parts[2]) else {
        return false;
    };
    let Ok(expected) = STANDARD_NO_PAD.decode(parts[3]) else {
        return false;
    };
    pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        &salt,
        candidate.as_bytes(),
        &expected,
    )
    .is_ok()
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_roundtrip_and_rejects_wrong_password() {
        let hashed = hash_password("strong-secret-!@#").unwrap();
        assert!(hashed.starts_with("pbkdf2_sha256$100000$"));
        assert!(verify_password(&hashed, "strong-secret-!@#"));
        assert!(!verify_password(&hashed, "wrong-password"));
        assert!(!verify_password("plain-text", "plain-text"));
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(constant_time_eq("token-a", "token-a"));
        assert!(!constant_time_eq("token-a", "token-b"));
    }
}
