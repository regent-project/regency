//! D37: second factor of local users. TOTP (RFC 6238: HMAC-SHA1, 30 s
//! steps, 6 digits, one step of clock drift either way), its secret
//! encrypted for storage, and single-use recovery codes.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};

pub const STEP_SEC: i64 = 30;
pub const DIGITS: u32 = 6;
pub const RECOVERY_CODES: usize = 10;
const SECRET_BYTES: usize = 20;
const VERSION: &str = "v1:";

/// Key of the stored TOTP secrets, derived from `api.session_key` (shared by
/// every replica): changing that key means enrolling again.
#[derive(Clone)]
pub struct SecretBox {
    key: [u8; 32],
}

impl SecretBox {
    pub fn from_session_key(session_key: &[u8]) -> Self {
        let mut key = [0u8; 32];
        hkdf::Hkdf::<Sha256>::new(Some(b"regency-mfa"), session_key)
            .expand(b"totp-secret v1", &mut key)
            .expect("32 bytes is a valid HKDF output");
        Self { key }
    }

    pub fn seal(&self, secret: &[u8]) -> String {
        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("32-byte key");
        let nonce_bytes: [u8; 12] = rand::random();
        let nonce = Nonce::from(nonce_bytes);
        let sealed = cipher
            .encrypt(&nonce, secret)
            .expect("AES-GCM encryption of a short secret");
        let mut out = nonce_bytes.to_vec();
        out.extend_from_slice(&sealed);
        format!("{VERSION}{}", STANDARD.encode(out))
    }

    pub fn open(&self, sealed: &str) -> Option<Vec<u8>> {
        let raw = STANDARD.decode(sealed.strip_prefix(VERSION)?).ok()?;
        if raw.len() < 12 {
            return None;
        }
        let (nonce, data) = raw.split_at(12);
        let nonce: [u8; 12] = nonce.try_into().ok()?;
        Aes256Gcm::new_from_slice(&self.key)
            .ok()?
            .decrypt(&Nonce::from(nonce), data)
            .ok()
    }
}

pub fn new_secret() -> Vec<u8> {
    (0..SECRET_BYTES).map(|_| rand::random::<u8>()).collect()
}

pub fn base32(secret: &[u8]) -> String {
    BASE32_NOPAD.encode(secret)
}

/// `otpauth://` URI read by authenticator apps (QR code).
pub fn otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let label = url::form_urlencoded::byte_serialize(format!("{issuer}:{account}").as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    let issuer_param = url::form_urlencoded::byte_serialize(issuer.as_bytes()).collect::<String>();
    format!(
        "otpauth://totp/{label}?secret={}&issuer={issuer_param}&algorithm=SHA1&digits={DIGITS}&period={STEP_SEC}",
        base32(secret)
    )
}

pub fn code_at(secret: &[u8], step: i64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(&(step as u64).to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let value = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    value % 10u32.pow(DIGITS)
}

/// The step `code` is valid at, within one step of `now` (Unix seconds).
pub fn matching_step(secret: &[u8], code: &str, now: i64) -> Option<i64> {
    let code = code.trim().replace(' ', "");
    if code.len() != DIGITS as usize || !code.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let wanted: u32 = code.parse().ok()?;
    let current = now.div_euclid(STEP_SEC);
    [current - 1, current, current + 1]
        .into_iter()
        .find(|step| code_at(secret, *step) == wanted)
}

/// Is `input` shaped like a TOTP code (else: a recovery code)?
pub fn looks_like_totp(input: &str) -> bool {
    let compact = input.trim().replace(' ', "");
    compact.len() == DIGITS as usize && compact.chars().all(|c| c.is_ascii_digit())
}

const RECOVERY_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// New recovery codes (`xxxxx-xxxxx`) and their hashes.
pub fn new_recovery_codes() -> (Vec<String>, Vec<String>) {
    let codes: Vec<String> = (0..RECOVERY_CODES)
        .map(|_| {
            let chars: String = (0..10)
                .map(|_| RECOVERY_ALPHABET[rand::random_range(0..RECOVERY_ALPHABET.len())] as char)
                .collect();
            format!("{}-{}", &chars[..5], &chars[5..])
        })
        .collect();
    let hashes = codes.iter().map(|c| recovery_hash(c)).collect();
    (codes, hashes)
}

/// SHA-256 (hex) of a recovery code, whatever its case or dashes.
pub fn recovery_hash(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_vectors() {
        // RFC 6238 appendix B, SHA1 secret, 8 digits truncated to our 6
        let secret = b"12345678901234567890";
        for (time, eight) in [
            (59, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
        ] {
            assert_eq!(
                code_at(secret, time / STEP_SEC),
                eight % 1_000_000,
                "{time}"
            );
        }
    }

    #[test]
    fn codes_are_accepted_within_one_step() {
        let secret = new_secret();
        let now = 1_800_000_000;
        let code = format!("{:06}", code_at(&secret, now / STEP_SEC - 1));
        assert_eq!(matching_step(&secret, &code, now), Some(now / STEP_SEC - 1));
        let old = format!("{:06}", code_at(&secret, now / STEP_SEC - 3));
        assert_ne!(matching_step(&secret, &old, now), Some(now / STEP_SEC - 3));
        assert_eq!(matching_step(&secret, "12345", now), None);
        assert_eq!(matching_step(&secret, "abcdef", now), None);
    }

    #[test]
    fn secrets_are_sealed_with_the_session_key() {
        let boxed = SecretBox::from_session_key(&[7u8; 32]);
        let secret = new_secret();
        let sealed = boxed.seal(&secret);
        assert!(sealed.starts_with("v1:"));
        assert!(!sealed.contains(&base32(&secret)));
        assert_eq!(boxed.open(&sealed), Some(secret.clone()));
        let other = SecretBox::from_session_key(&[8u8; 32]);
        assert_eq!(other.open(&sealed), None);
    }

    #[test]
    fn recovery_codes_hash_whatever_the_typing() {
        let (codes, hashes) = new_recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert_eq!(
            recovery_hash(&codes[0].to_uppercase().replace('-', "")),
            hashes[0]
        );
        assert!(!looks_like_totp(&codes[0]));
        assert!(looks_like_totp("123 456"));
    }

    #[test]
    fn otpauth_uri_names_the_account() {
        let uri = otpauth_uri("regency", "alice", b"12345678901234567890");
        assert!(
            uri.starts_with(
                "otpauth://totp/regency%3Aalice?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
            )
        );
        assert!(uri.contains("issuer=regency"));
    }
}
