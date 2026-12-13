//! D39: identity lifecycle. Settings of `regency_settings` read by api
//! (sign-in lockout, password expiry and history, second factor required,
//! mapping of external groups) and by the agent gateway (certificate
//! autosign), and the read-only scope of API tokens.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::SettingsDoc;

pub const LOCKOUT_FAILURES_KEY: &str = "login_lockout_failures";
pub const LOCKOUT_MINUTES_KEY: &str = "login_lockout_minutes";
pub const PASSWORD_MAX_AGE_KEY: &str = "password_max_age_days";
pub const PASSWORD_HISTORY_KEY: &str = "password_history";
pub const MFA_REQUIRED_KEY: &str = "mfa_required";
pub const GROUP_MAPPINGS_KEY: &str = "group_mappings";
pub const KEEP_UNMAPPED_GROUPS_KEY: &str = "keep_unmapped_groups";
pub const AUTOSIGN_KEY: &str = "autosign_hosts";
/// D53: WebAuthn relying party (the domain users reach the web client at);
/// empty = security keys cannot be used.
pub const WEBAUTHN_RP_ID_KEY: &str = "webauthn_rp_id";
/// D53: the web client's origins (`https://regency.example.com`), within
/// the relying party's domain.
pub const WEBAUTHN_ORIGINS_KEY: &str = "webauthn_origins";

pub const DEFAULT_LOCKOUT_FAILURES: u64 = 10;
pub const DEFAULT_LOCKOUT_MINUTES: u64 = 15;
/// Previous password hashes kept at most, whatever the setting.
pub const PASSWORD_HISTORY_MAX: usize = 24;

/// Cedar actions a read-only API token may use.
pub const READ_ACTIONS: [&str; 5] = [
    "read",
    "activity.read",
    "audit.read",
    "repl.read_raw",
    "evidence.export",
];

/// D54: what kind of actor a principal is, set by admins on service
/// accounts (users are always `human`); Cedar's `principal.kind`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Human,
    Ci,
    Agent,
    /// Service accounts whose kind was never set.
    #[default]
    Integration,
}

impl ActorKind {
    pub const ALL: [ActorKind; 4] = [
        ActorKind::Human,
        ActorKind::Ci,
        ActorKind::Agent,
        ActorKind::Integration,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::Ci => "ci",
            ActorKind::Agent => "agent",
            ActorKind::Integration => "integration",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == text)
    }
}

/// What an API token may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    /// Whatever its account may do.
    #[default]
    Full,
    /// Only reads, whatever its account may do.
    Read,
}

impl TokenScope {
    pub fn allows(self, action: &str) -> bool {
        self == TokenScope::Full || READ_ACTIONS.contains(&action)
    }
}

/// External groups (OIDC claim, LDAP) given regency groups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMapping {
    pub from: String,
    pub to: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentitySettings {
    /// Wrong passwords before an account name is locked; 0 = never.
    pub lockout_failures: u64,
    pub lockout_minutes: u64,
    /// 0 = passwords never expire.
    pub password_max_age_days: u64,
    /// Previous passwords a new one may not repeat; 0 = no check.
    pub password_history: usize,
    /// Local users signing in with a password must have a second factor.
    pub mfa_required: bool,
    pub group_mappings: Vec<GroupMapping>,
    pub keep_unmapped_groups: bool,
    /// Host id patterns (`*`, `?`) whose self-signed certificates are
    /// approved without an admin (D13 pinning, security level 1 at most).
    pub autosign: Vec<String>,
    /// D53
    pub webauthn_rp_id: String,
    pub webauthn_origins: Vec<String>,
}

impl Default for IdentitySettings {
    fn default() -> Self {
        Self::from_doc(&SettingsDoc::default())
    }
}

impl IdentitySettings {
    pub fn from_doc(doc: &SettingsDoc) -> Self {
        let number = |key: &str, default: u64| {
            doc.values
                .get(key)
                .and_then(Value::as_u64)
                .unwrap_or(default)
        };
        let flag = |key: &str, default: bool| {
            doc.values
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };
        Self {
            lockout_failures: number(LOCKOUT_FAILURES_KEY, DEFAULT_LOCKOUT_FAILURES),
            lockout_minutes: number(LOCKOUT_MINUTES_KEY, DEFAULT_LOCKOUT_MINUTES).max(1),
            password_max_age_days: number(PASSWORD_MAX_AGE_KEY, 0),
            password_history: (number(PASSWORD_HISTORY_KEY, 0) as usize).min(PASSWORD_HISTORY_MAX),
            mfa_required: flag(MFA_REQUIRED_KEY, false),
            group_mappings: doc
                .values
                .get(GROUP_MAPPINGS_KEY)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
            keep_unmapped_groups: flag(KEEP_UNMAPPED_GROUPS_KEY, true),
            autosign: doc
                .values
                .get(AUTOSIGN_KEY)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
            webauthn_rp_id: doc
                .values
                .get(WEBAUTHN_RP_ID_KEY)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            webauthn_origins: doc
                .values
                .get(WEBAUTHN_ORIGINS_KEY)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
        }
    }

    /// The regency groups of a principal whose identity provider says it
    /// is in `external`.
    pub fn map_groups(&self, external: &[String]) -> Vec<String> {
        let mut groups = std::collections::BTreeSet::new();
        for group in external {
            let mapped: Vec<&GroupMapping> = self
                .group_mappings
                .iter()
                .filter(|m| m.from == *group)
                .collect();
            if mapped.is_empty() {
                if self.keep_unmapped_groups {
                    groups.insert(group.clone());
                }
            } else {
                groups.extend(mapped.iter().flat_map(|m| m.to.iter().cloned()));
            }
        }
        groups.into_iter().collect()
    }

    /// Whether a password changed at `changed_at` (Unix s) has expired at
    /// `now`. A password of unknown age never expires (accounts created
    /// before D39 get an age at their next change).
    pub fn password_expired(&self, changed_at: Option<i64>, now: i64) -> bool {
        self.password_max_age_days > 0
            && changed_at.is_some_and(|at| now - at > self.password_max_age_days as i64 * 86_400)
    }

    pub fn autosigned(&self, host_id: &str) -> bool {
        self.autosign.iter().any(|p| glob_match(p, host_id))
    }
}

/// Check a D39 setting set through `settings.set`; `None` when `key` is not
/// one.
pub fn validate(key: &str, value: &Value) -> Option<Result<Value, String>> {
    let checked = match key {
        LOCKOUT_FAILURES_KEY | PASSWORD_MAX_AGE_KEY => value
            .as_u64()
            .map(|_| value.clone())
            .ok_or_else(|| format!("{key} must be an integer >= 0 (0 = off)")),
        LOCKOUT_MINUTES_KEY => value
            .as_u64()
            .filter(|m| *m >= 1)
            .map(|_| value.clone())
            .ok_or_else(|| format!("{key} must be an integer >= 1")),
        PASSWORD_HISTORY_KEY => value
            .as_u64()
            .filter(|n| *n as usize <= PASSWORD_HISTORY_MAX)
            .map(|_| value.clone())
            .ok_or_else(|| format!("{key} must be an integer from 0 to {PASSWORD_HISTORY_MAX}")),
        MFA_REQUIRED_KEY | KEEP_UNMAPPED_GROUPS_KEY => value
            .as_bool()
            .map(|_| value.clone())
            .ok_or_else(|| format!("{key} must be true or false")),
        GROUP_MAPPINGS_KEY => serde_json::from_value::<Vec<GroupMapping>>(value.clone())
            .map_err(|e| format!("{key} is a list of {{\"from\": …, \"to\": [ … ]}}: {e}"))
            .and_then(|mappings| {
                let mut clean = Vec::new();
                for m in mappings {
                    let from = m.from.trim().to_string();
                    let to: Vec<String> = m
                        .to
                        .iter()
                        .map(|g| g.trim().to_string())
                        .filter(|g| !g.is_empty())
                        .collect();
                    if from.is_empty() || to.is_empty() {
                        return Err(format!(
                            "{key}: every mapping needs an external group and at least one regency group"
                        ));
                    }
                    clean.push(GroupMapping { from, to });
                }
                serde_json::to_value(clean).map_err(|e| e.to_string())
            }),
        AUTOSIGN_KEY => serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|e| format!("{key} is a list of host id patterns: {e}"))
            .and_then(|patterns| {
                let clean: Vec<String> = patterns
                    .iter()
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect();
                if clean.iter().any(|p| p.chars().all(|c| c == '*' || c == '?')) {
                    return Err(format!(
                        "{key}: a pattern made only of wildcards would approve every host"
                    ));
                }
                serde_json::to_value(clean).map_err(|e| e.to_string())
            }),
        WEBAUTHN_RP_ID_KEY => value
            .as_str()
            .map(|id| id.trim().to_lowercase())
            .filter(|id| id.is_empty() || valid_domain(id))
            .map(Value::from)
            .ok_or_else(|| {
                format!("{key} is a domain name without scheme or port (e.g. regency.example.com), or empty")
            }),
        WEBAUTHN_ORIGINS_KEY => serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|e| format!("{key} is a list of origins: {e}"))
            .and_then(|origins| {
                let mut clean = Vec::new();
                for origin in origins.iter().map(|o| o.trim().trim_end_matches('/')) {
                    if origin.is_empty() {
                        continue;
                    }
                    if origin_host(origin).is_none() {
                        return Err(format!(
                            "{key}: {origin} is not an origin (https://name[:port], or http://localhost[:port])"
                        ));
                    }
                    clean.push(origin.to_string());
                }
                Ok(Value::from(clean))
            }),
        _ => return None,
    };
    Some(checked)
}

fn valid_domain(name: &str) -> bool {
    !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
}

/// The host of a WebAuthn origin: `https://` (any domain) or `http://` for
/// `localhost` only, an optional port, nothing after it.
pub fn origin_host(origin: &str) -> Option<&str> {
    let (secure, rest) = if let Some(rest) = origin.strip_prefix("https://") {
        (true, rest)
    } else {
        (false, origin.strip_prefix("http://")?)
    };
    let host = match rest.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => host,
        Some(_) => return None,
        None => rest,
    };
    (valid_domain(host) && (secure || host == "localhost")).then_some(host)
}

/// D53: whether `origin` may use credentials of relying party `rp_id`
/// (the same domain or a subdomain of it).
pub fn origin_in_rp(origin: &str, rp_id: &str) -> bool {
    origin_host(origin).is_some_and(|host| host == rp_id || host.ends_with(&format!(".{rp_id}")))
}

/// `*` = any run of characters, `?` = one character; the whole text.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Where the previous password hashes go when `new_hash` replaces
/// `current`: newest first, at most [`PASSWORD_HISTORY_MAX`].
pub fn push_history(history: &[String], current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = current.map(str::to_string).into_iter().collect();
    out.extend(history.iter().cloned());
    out.truncate(PASSWORD_HISTORY_MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webauthn_settings_are_checked() {
        let ok = |key: &str, value: Value| validate(key, &value).unwrap();
        assert_eq!(
            ok(WEBAUTHN_RP_ID_KEY, Value::from(" Regency.Example.com ")).unwrap(),
            "regency.example.com"
        );
        assert!(
            ok(
                WEBAUTHN_RP_ID_KEY,
                Value::from("https://regency.example.com")
            )
            .is_err()
        );
        assert!(ok(WEBAUTHN_RP_ID_KEY, Value::from("regency.example.com:443")).is_err());
        assert_eq!(ok(WEBAUTHN_RP_ID_KEY, Value::from("")).unwrap(), "");
        assert_eq!(
            ok(
                WEBAUTHN_ORIGINS_KEY,
                serde_json::json!(["https://regency.example.com/", "http://localhost:8080"])
            )
            .unwrap(),
            serde_json::json!(["https://regency.example.com", "http://localhost:8080"])
        );
        assert!(
            ok(
                WEBAUTHN_ORIGINS_KEY,
                serde_json::json!(["http://regency.example.com"])
            )
            .is_err()
        );
        assert!(
            ok(
                WEBAUTHN_ORIGINS_KEY,
                serde_json::json!(["https://a.example.com/path"])
            )
            .is_err()
        );
        assert!(origin_in_rp("https://ops.example.com:8443", "example.com"));
        assert!(origin_in_rp("https://example.com", "example.com"));
        assert!(!origin_in_rp("https://badexample.com", "example.com"));
    }

    fn settings(values: Value) -> IdentitySettings {
        let doc: SettingsDoc =
            serde_json::from_value(serde_json::json!({ "values": values })).unwrap();
        IdentitySettings::from_doc(&doc)
    }

    #[test]
    fn defaults_are_safe_and_quiet() {
        let s = IdentitySettings::default();
        assert_eq!(s.lockout_failures, 10);
        assert_eq!(s.password_max_age_days, 0);
        assert!(!s.mfa_required);
        assert!(s.keep_unmapped_groups);
        assert!(!s.password_expired(Some(0), 2_000_000_000));
    }

    #[test]
    fn groups_are_mapped() {
        let s = settings(serde_json::json!({
            "group_mappings": [
                {"from": "cn=ops,ou=groups", "to": ["operators"]},
                {"from": "Regency Admins", "to": ["admins", "operators"]}
            ]
        }));
        let groups = s.map_groups(&[
            "cn=ops,ou=groups".to_string(),
            "Regency Admins".to_string(),
            "staff".to_string(),
        ]);
        assert_eq!(groups, ["admins", "operators", "staff"]);
        let strict = settings(serde_json::json!({
            "group_mappings": [{"from": "x", "to": ["viewers"]}],
            "keep_unmapped_groups": false
        }));
        assert_eq!(strict.map_groups(&["x".into(), "y".into()]), ["viewers"]);
    }

    #[test]
    fn passwords_expire_by_age() {
        let s = settings(serde_json::json!({ "password_max_age_days": 90 }));
        let day = 86_400;
        assert!(!s.password_expired(Some(0), 90 * day));
        assert!(s.password_expired(Some(0), 91 * day));
        assert!(!s.password_expired(None, 1_000 * day));
    }

    #[test]
    fn autosign_globs_host_ids() {
        assert!(glob_match("*.prod.example.com", "web-01.prod.example.com"));
        assert!(!glob_match("*.prod.example.com", "web-01.dev.example.com"));
        assert!(glob_match("web-0?", "web-07"));
        assert!(!glob_match("web-0?", "web-071"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        let s = settings(serde_json::json!({ "autosign_hosts": ["lab-*"] }));
        assert!(s.autosigned("lab-3") && !s.autosigned("prod-1"));
    }

    #[test]
    fn settings_are_checked() {
        assert!(validate("retention_months", &Value::from(3)).is_none());
        assert!(
            validate(LOCKOUT_MINUTES_KEY, &Value::from(0))
                .unwrap()
                .is_err()
        );
        assert!(
            validate(PASSWORD_HISTORY_KEY, &Value::from(30))
                .unwrap()
                .is_err()
        );
        assert!(
            validate(MFA_REQUIRED_KEY, &Value::from(1))
                .unwrap()
                .is_err()
        );
        assert!(
            validate(AUTOSIGN_KEY, &serde_json::json!(["*"]))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            validate(AUTOSIGN_KEY, &serde_json::json!([" lab-* ", ""]))
                .unwrap()
                .unwrap(),
            serde_json::json!(["lab-*"])
        );
        assert!(
            validate(
                GROUP_MAPPINGS_KEY,
                &serde_json::json!([{"from": "x", "to": []}])
            )
            .unwrap()
            .is_err()
        );
    }

    #[test]
    fn read_tokens_only_read() {
        assert!(TokenScope::Read.allows("read") && TokenScope::Read.allows("audit.read"));
        assert!(
            !TokenScope::Read.allows("apply.unattended")
                && TokenScope::Full.allows("apply.unattended")
        );
    }

    #[test]
    fn history_keeps_the_newest() {
        let history: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let next = push_history(&history, Some("now"));
        assert_eq!(next.len(), PASSWORD_HISTORY_MAX);
        assert_eq!(next[0], "now");
        assert_eq!(next[1], "0");
    }
}
