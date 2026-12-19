//! `/etc/regency/api.toml`.

use crate::config::CommonConfig;
use regent_sdk::secrets::SecretReference;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::security::{Level, Violations};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(flatten)]
    pub common: CommonConfig,
    pub api: ApiSection,
    /// OIDC providers (D12).
    #[serde(default)]
    pub oidc: Vec<OidcProvider>,
    /// D39: LDAP / Active Directory directories checking the passwords of
    /// users without a local account, in order.
    #[serde(default)]
    pub ldap: Vec<LdapDirectory>,
}

/// D39: sign-in against an LDAP directory: search the user with the
/// service account, bind as the user with its password, read its groups.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LdapDirectory {
    /// Shown in logs and the audit log.
    pub name: String,
    /// `ldaps://host:636` or `ldap://host:389` (with `starttls` from
    /// security level 2).
    pub url: String,
    #[serde(default)]
    pub starttls: bool,
    /// CA of the directory's certificate (PEM); absent = the system's.
    #[serde(default)]
    pub ca_file: Option<String>,
    /// Account searching the users; absent = anonymous search.
    #[serde(default)]
    pub bind_dn: Option<String>,
    #[serde(default)]
    pub bind_password: Option<SecretReference>,
    pub user_base: String,
    /// `{username}` is replaced (escaped); Active Directory:
    /// `(sAMAccountName={username})`.
    #[serde(default = "default_user_filter")]
    pub user_filter: String,
    /// Attribute of the user listing its groups' DNs (`memberOf`); a group
    /// is named by the first value of its DN (`cn=ops,…` → `ops`).
    #[serde(default = "default_group_attribute")]
    pub group_attribute: String,
    /// Or search groups under this base with `group_filter` (`{dn}` = the
    /// user's DN, `{username}`), named by `group_name_attribute`.
    #[serde(default)]
    pub group_base: Option<String>,
    #[serde(default = "default_group_filter")]
    pub group_filter: String,
    #[serde(default = "default_group_name_attribute")]
    pub group_name_attribute: String,
    #[serde(default = "default_ldap_timeout")]
    pub timeout_sec: u64,
}

fn default_user_filter() -> String {
    "(uid={username})".to_string()
}
fn default_group_attribute() -> String {
    "memberOf".to_string()
}
fn default_group_filter() -> String {
    "(member={dn})".to_string()
}
fn default_group_name_attribute() -> String {
    "cn".to_string()
}
fn default_ldap_timeout() -> u64 {
    10
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApiSection {
    #[serde(default = "default_listen")]
    pub listen: String,
    /// TLS (PEM files); without them, plain HTTP/2 (behind a TLS ingress).
    #[serde(default)]
    pub tls_cert: Option<String>,
    #[serde(default)]
    pub tls_key: Option<SecretReference>,
    /// TLS is terminated by a proxy in front of api (satisfies the TLS
    /// requirement of security level 2+, D19).
    #[serde(default)]
    pub tls_offloaded: bool,
    /// Serve plain HTTP even though `tls_cert` / `tls_key` are set: the
    /// explicit opt-out of the all-in-one's HTTPS
    /// (`REGENCY_API_PLAIN_HTTP=true`).
    #[serde(default)]
    pub plain_http: bool,
    /// Signing key of session tokens, shared by every replica (>= 32 bytes).
    pub session_key: SecretReference,
    #[serde(default = "default_session_ttl")]
    pub session_ttl_sec: i64,
    /// D52: key sealing the second factors' TOTP secrets (>= 32 bytes),
    /// shared by every replica, independent of `session_key`.
    pub mfa_seal_key: SecretReference,
    /// D52: id recorded with every secret `mfa_seal_key` seals.
    #[serde(default = "default_mfa_seal_key_id")]
    pub mfa_seal_key_id: String,
    /// D52: earlier sealing keys by id: they still open what they sealed,
    /// sealed again with the current key at the user's next code.
    #[serde(default)]
    pub mfa_seal_previous_keys: BTreeMap<String, SecretReference>,
    /// Bootstrap admin (D12): always authorized, created at first start.
    #[serde(default = "default_admin")]
    pub bootstrap_admin: String,
    /// Its initial password; without it, no bootstrap admin is created.
    #[serde(default)]
    pub bootstrap_password: Option<SecretReference>,
    /// HMAC key of enrollment tokens, shared with the agent gateway (D13).
    #[serde(default)]
    pub enrollment_key: Option<SecretReference>,
    /// Origins allowed to call gRPC-Web from a browser (`*` = any).
    #[serde(default = "default_origins")]
    pub cors_origins: Vec<String>,
    /// Directory of the web client's static files (`frontend/dist`), served
    /// on the same port as the API; absent = API only.
    #[serde(default)]
    pub frontend_dir: Option<String>,
    /// How long RPCs wait for RabbitMQ before answering UNAVAILABLE.
    #[serde(default = "default_publish_wait")]
    pub publish_wait_sec: u64,
    /// D24: on start, read `regency.live` back this far (live views of jobs
    /// already running).
    #[serde(default = "default_live_lookback")]
    pub live_lookback_sec: u64,
    /// D24: live updates kept in memory per job (older ones are dropped).
    #[serde(default = "default_live_job_entries")]
    pub live_job_entries: usize,
    /// D60: on start, read `regency.auth` back this far (sign-in failures
    /// and used codes seen by the other replicas); keep it at least
    /// `login_lockout_minutes`.
    #[serde(default = "default_auth_lookback")]
    pub auth_lookback_sec: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OidcProvider {
    pub issuer: String,
    /// Expected `aud`.
    pub audience: String,
    #[serde(default = "default_username_claim")]
    pub username_claim: String,
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
}

impl ApiSection {
    /// Whether api terminates TLS itself.
    pub fn serves_tls(&self) -> bool {
        self.tls_cert.is_some() && self.tls_key.is_some() && !self.plain_http
    }
}

fn default_listen() -> String {
    "0.0.0.0:8080".to_string()
}
/// D39: a working day (was 12 h).
fn default_session_ttl() -> i64 {
    8 * 3600
}
fn default_mfa_seal_key_id() -> String {
    "k1".to_string()
}
fn default_admin() -> String {
    "admin".to_string()
}
fn default_origins() -> Vec<String> {
    vec!["*".to_string()]
}
fn default_publish_wait() -> u64 {
    5
}
fn default_live_lookback() -> u64 {
    600
}
fn default_live_job_entries() -> usize {
    5000
}
fn default_auth_lookback() -> u64 {
    86_400
}
fn default_username_claim() -> String {
    "preferred_username".to_string()
}
fn default_groups_claim() -> String {
    "groups".to_string()
}

/// D19 checks of the external level.
pub fn external_checks(config: &Config) -> Vec<Result<(), String>> {
    vec![check_external(config)]
}

fn check_external(config: &Config) -> Result<(), String> {
    let level = config.common.security.external;
    let section = &config.api;
    let mut v = Violations::default();
    if level >= Level::Encrypted {
        v.require(
            section.serves_tls() || section.tls_offloaded,
            "TLS is required: api.tls_cert + api.tls_key (without api.plain_http), or api.tls_offloaded = true behind a TLS proxy",
        );
        for provider in &config.oidc {
            v.require(
                provider.issuer.starts_with("https://"),
                format!("OIDC issuer {} must be https://", provider.issuer),
            );
        }
        for directory in &config.ldap {
            v.require(
                directory.url.starts_with("ldaps://") || directory.starttls,
                format!(
                    "LDAP directory {} must use ldaps:// or starttls = true",
                    directory.name
                ),
            );
        }
    }
    if level >= Level::Authenticated {
        for directory in &config.ldap {
            v.require(
                directory.bind_dn.is_none() || directory.bind_password.is_some(),
                format!(
                    "LDAP directory {}: bind_dn needs bind_password",
                    directory.name
                ),
            );
        }
    }
    if level >= Level::Hardened {
        v.require(
            config.ldap.is_empty(),
            "LDAP sign-in is a password sign-in, refused at level 3: use OIDC",
        );
        v.require(
            section.session_ttl_sec <= 3600,
            "api.session_ttl_sec must be <= 3600",
        );
    }
    v.into_result("external", level)
}
