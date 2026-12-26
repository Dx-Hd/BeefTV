//! 新密码使用 PBKDF2-HMAC-SHA256，迁入的 Go 凭据由 bcrypt 库验证。

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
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
    // Go 拒绝超过 72 字节的密码，不能截断后当作相同凭据。
    if stored_hash.starts_with("$2") {
        return stored_hash.len() == 60
            && matches!(stored_hash.get(..4), Some("$2a$" | "$2b$" | "$2y$"))
            && stored_hash
                .get(4..6)
                .and_then(|c| c.parse::<u8>().ok())
                .is_some_and(|c| (4..=14).contains(&c))
            && (1..=72).contains(&candidate.len())
            && bcrypt::verify(candidate, stored_hash).unwrap_or(false);
    }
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
    fn imports_go_accounts_and_checks_password_byte_length() {
        let candidate = "中".repeat(24);
        let salt = bcrypt::hash(&candidate, 4)
            .unwrap()
            .replacen("$2b$", "$2a$", 1);
        assert!(verify_password(&salt, &candidate));
        assert!(!verify_password(&salt, &(candidate + "x")));
        assert!(!verify_password(&salt, "other"));
        assert!(!verify_password("$2a$10$invalid", "other"));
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
