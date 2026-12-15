//! Password and token hashing (D12): argon2id, PHC strings. Hashing happens
//! in the component that receives the secret (api, regencyctl), never
//! after RabbitMQ.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};

pub fn hash(secret: &str) -> Result<String, String> {
    Argon2::default()
        .hash_password(secret.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify(secret: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|parsed| {
            Argon2::default()
                .verify_password(secret.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn roundtrip() {
        let hash = super::hash("s3cret").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(super::verify("s3cret", &hash));
        assert!(!super::verify("nope", &hash));
    }

    #[test]
    fn two_hashes_of_one_secret_differ() {
        assert_ne!(
            super::hash("s3cret").unwrap(),
            super::hash("s3cret").unwrap()
        );
    }

    // stored accounts and API tokens were hashed by argon2 0.5
    #[test]
    fn hashes_of_argon2_0_5_still_verify() {
        let stored = "$argon2id$v=19$m=19456,t=2,p=1$nSQ2yRLtCbSEvnN2F/7sOg$oAqXa/kt3REPh1xABttmQmjK4KNKzquhvX+S9xdnrnU";
        assert!(super::verify("regency-0.5-password", stored));
        assert!(!super::verify("regency-0.5-passwore", stored));
    }
}
