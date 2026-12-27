//! D60: sign-in limits shared by every api replica. Each replica appends
//! what it saw (wrong passwords, wrong second factors, accepted TOTP steps)
//! to the stream `regency.auth` and counts what every replica appended, so
//! a lockout or a used code holds whichever replica the next try reaches.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

/// Wrong second factors allowed per account in [`MFA_WINDOW_MS`] (D37).
pub const MFA_ATTEMPTS: u32 = 5;
pub const MFA_WINDOW_MS: i64 = 300_000;
/// D53: longer than any sign-in ticket (5 min) carrying a challenge.
pub const CHALLENGE_LIFETIME_MS: i64 = 600_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthEvent {
    /// A wrong password for an account name (lower-cased).
    LoginFailed {
        name: String,
    },
    /// A right password: the account's failures are forgotten.
    LoginSucceeded {
        name: String,
    },
    MfaFailed {
        name: String,
    },
    MfaSucceeded {
        name: String,
    },
    /// A TOTP step accepted for an account: never accepted again.
    TotpUsed {
        name: String,
        step: i64,
    },
    /// D53: a WebAuthn challenge answered (hex SHA-256 of it): never
    /// accepted again while its ticket lives.
    ChallengeUsed {
        name: String,
        challenge: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMessage {
    pub schema_version: u32,
    /// `<service>/<instance>` of the api replica that saw it.
    pub origin: String,
    /// Unix milliseconds.
    pub at_ms: i64,
    pub event: AuthEvent,
}

impl AuthMessage {
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("auth message serializes")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let message: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if message.schema_version > SCHEMA_VERSION {
            return Err(format!("schema_version {} unknown", message.schema_version));
        }
        Ok(message)
    }
}

/// What the replicas saw, counted. Times are the events' own (Unix ms), so
/// every replica reaches the same counts from the same stream.
#[derive(Debug, Default)]
pub struct AuthLimits {
    /// name → (failures, first failure at)
    logins: HashMap<String, (u64, i64)>,
    mfa: HashMap<String, (u32, i64)>,
    totp: HashMap<String, i64>,
    /// challenge → answered at
    challenges: HashMap<String, i64>,
}

impl AuthLimits {
    /// `lockout_window_ms`: the D39 `login_lockout_minutes`, to restart a
    /// count whose window ended.
    pub fn apply(&mut self, at_ms: i64, event: &AuthEvent, lockout_window_ms: i64) {
        match event {
            AuthEvent::LoginFailed { name } => {
                let entry = self.logins.entry(name.to_lowercase()).or_insert((0, at_ms));
                if at_ms - entry.1 >= lockout_window_ms {
                    *entry = (0, at_ms);
                }
                entry.0 += 1;
            }
            AuthEvent::LoginSucceeded { name } => {
                self.logins.remove(&name.to_lowercase());
            }
            AuthEvent::MfaFailed { name } => {
                let entry = self.mfa.entry(name.clone()).or_insert((0, at_ms));
                if at_ms - entry.1 >= MFA_WINDOW_MS {
                    *entry = (0, at_ms);
                }
                entry.0 += 1;
            }
            AuthEvent::MfaSucceeded { name } => {
                self.mfa.remove(name);
            }
            AuthEvent::TotpUsed { name, step } => {
                let last = self.totp.entry(name.clone()).or_insert(*step);
                *last = (*last).max(*step);
            }
            AuthEvent::ChallengeUsed { name, challenge } => {
                self.challenges.insert(format!("{name}:{challenge}"), at_ms);
            }
        }
    }

    /// Minutes left of a lockout of `name`, if it is locked.
    pub fn login_locked(
        &self,
        name: &str,
        now_ms: i64,
        failures: u64,
        window_ms: i64,
    ) -> Option<i64> {
        if failures == 0 {
            return None;
        }
        let (count, since) = self.logins.get(&name.to_lowercase())?;
        let left = since + window_ms - now_ms;
        (left > 0 && *count >= failures).then_some((left + 59_999) / 60_000)
    }

    pub fn mfa_locked(&self, name: &str, now_ms: i64) -> bool {
        self.mfa
            .get(name)
            .is_some_and(|(count, since)| now_ms - since < MFA_WINDOW_MS && *count >= MFA_ATTEMPTS)
    }

    /// A step at or before the last one accepted for `name`.
    pub fn totp_replayed(&self, name: &str, step: i64) -> bool {
        self.totp.get(name).is_some_and(|last| step <= *last)
    }

    pub fn challenge_used(&self, name: &str, challenge: &str) -> bool {
        self.challenges.contains_key(&format!("{name}:{challenge}"))
    }

    /// Forget what no longer counts (a TOTP step is 30 s; ±1 step accepted).
    pub fn prune(&mut self, now_ms: i64, lockout_window_ms: i64) {
        self.logins
            .retain(|_, (_, since)| now_ms - *since < lockout_window_ms);
        self.mfa
            .retain(|_, (_, since)| now_ms - *since < MFA_WINDOW_MS);
        let step = now_ms / 30_000;
        self.totp.retain(|_, last| *last >= step - 2);
        self.challenges
            .retain(|_, at| now_ms - *at < CHALLENGE_LIFETIME_MS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(name: &str) -> AuthEvent {
        AuthEvent::LoginFailed {
            name: name.to_string(),
        }
    }

    #[test]
    fn failures_seen_by_any_replica_lock_the_name_for_its_window() {
        let window = 15 * 60_000;
        let mut limits = AuthLimits::default();
        limits.apply(1_000, &failed("Alice"), window);
        limits.apply(2_000, &failed("alice"), window);
        assert_eq!(limits.login_locked("alice", 3_000, 3, window), None);
        limits.apply(3_000, &failed("alice"), window);
        assert_eq!(limits.login_locked("ALICE", 4_000, 3, window), Some(15));
        assert_eq!(limits.login_locked("alice", 4_000, 0, window), None);
        assert_eq!(
            limits.login_locked("alice", 1_000 + window, 3, window),
            None
        );
        limits.apply(
            5_000,
            &AuthEvent::LoginSucceeded {
                name: "alice".to_string(),
            },
            window,
        );
        assert_eq!(limits.login_locked("alice", 6_000, 3, window), None);
    }

    #[test]
    fn a_failure_after_the_window_starts_a_new_count() {
        let window = 60_000;
        let mut limits = AuthLimits::default();
        limits.apply(0, &failed("bob"), window);
        limits.apply(1, &failed("bob"), window);
        limits.apply(window + 5, &failed("bob"), window);
        assert_eq!(limits.login_locked("bob", window + 6, 2, window), None);
    }

    #[test]
    fn second_factors_are_limited_and_steps_never_reused() {
        let mut limits = AuthLimits::default();
        for at in 0..MFA_ATTEMPTS as i64 {
            limits.apply(
                at,
                &AuthEvent::MfaFailed {
                    name: "alice".to_string(),
                },
                0,
            );
        }
        assert!(limits.mfa_locked("alice", 10));
        assert!(!limits.mfa_locked("alice", MFA_WINDOW_MS + 1));
        limits.apply(
            0,
            &AuthEvent::TotpUsed {
                name: "alice".to_string(),
                step: 100,
            },
            0,
        );
        assert!(limits.totp_replayed("alice", 100));
        assert!(limits.totp_replayed("alice", 99));
        assert!(!limits.totp_replayed("alice", 101));
        assert!(!limits.totp_replayed("bob", 100));
    }

    #[test]
    fn webauthn_challenges_are_single_use() {
        let mut limits = AuthLimits::default();
        let used = AuthEvent::ChallengeUsed {
            name: "alice".to_string(),
            challenge: "c1".to_string(),
        };
        limits.apply(1_000, &used, 60_000);
        assert!(limits.challenge_used("alice", "c1"));
        assert!(!limits.challenge_used("bob", "c1"));
        limits.prune(1_000 + CHALLENGE_LIFETIME_MS, 60_000);
        assert!(!limits.challenge_used("alice", "c1"));
    }

    #[test]
    fn messages_round_trip() {
        let message = AuthMessage {
            schema_version: SCHEMA_VERSION,
            origin: "api/api-1".to_string(),
            at_ms: 1,
            event: AuthEvent::TotpUsed {
                name: "alice".to_string(),
                step: 7,
            },
        };
        let json: serde_json::Value = serde_json::from_slice(&message.to_bytes()).unwrap();
        assert_eq!(json["event"]["kind"], "totp_used");
        assert_eq!(
            AuthMessage::from_bytes(&message.to_bytes()).unwrap(),
            message
        );
    }
}
