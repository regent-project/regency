//! `/etc/regency/runner.toml`.

use std::path::PathBuf;
use std::time::Duration;

use crate::config::CommonConfig;
use crate::security::Level;
use crate::topology::TopologyConfig;
use regent_sdk::engine::EngineSettings;
use regent_sdk::engine::ansible::{AnsibleSettings, GalaxyPolicy};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(flatten)]
    pub common: CommonConfig,
    #[serde(default)]
    pub runner: RunnerSection,
    #[serde(default)]
    pub topology: TopologyConfig,
    /// D33: the Ansible engine, used when `ansible-playbook` is found.
    #[serde(default)]
    pub ansible: AnsibleSection,
}

/// `[ansible]`: regent-sdk's Ansible engine settings on this runner. Galaxy
/// rules come from the external security level (D19, D33).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnsibleSection {
    /// Folder of `ansible-playbook` and `ansible-galaxy` (unset: `PATH`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_dir: Option<String>,
    /// Repository mirrors and prepared revisions (roles, installed
    /// collections) of the Git sources.
    #[serde(default = "default_content_cache")]
    pub content_cache: String,
    /// Prepared revisions kept (least recently used removed first).
    #[serde(default = "default_cache_revisions")]
    pub cache_revisions: usize,
    /// Galaxy servers `requirements.yml` installs from, in order (unset:
    /// galaxy.ansible.com).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub galaxy_servers: Vec<GalaxyServer>,
    /// GPG keyring checking collection signatures, required at external
    /// level 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring: Option<String>,
    /// How long a cancelled run may take to stop between tasks before it is
    /// interrupted.
    #[serde(default = "default_cancel_grace")]
    pub cancel_grace_sec: u64,
    /// Size limit of a task's diff in a report.
    #[serde(default = "default_diff_max_bytes")]
    pub diff_max_bytes: usize,
    /// Ansible Vault password of the Git sources' encrypted files and
    /// strings (D48; D9: a reference only). Handed to `ansible-playbook`
    /// through its environment, never in a task, a log or a report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_password: Option<regent_sdk::secrets::SecretReference>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GalaxyServer {
    /// Letters, digits and `_`.
    pub name: String,
    pub url: String,
    /// API token (D9: a reference only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<regent_sdk::secrets::SecretReference>,
    /// SSO token endpoint (Automation Hub).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
}

fn default_content_cache() -> String {
    "/var/lib/regency/runner/ansible-cache".to_string()
}
fn default_cache_revisions() -> usize {
    32
}
fn default_cancel_grace() -> u64 {
    30
}
fn default_diff_max_bytes() -> usize {
    64 * 1024
}

impl Default for AnsibleSection {
    fn default() -> Self {
        Self {
            program_dir: None,
            content_cache: default_content_cache(),
            cache_revisions: default_cache_revisions(),
            galaxy_servers: Vec::new(),
            keyring: None,
            cancel_grace_sec: default_cancel_grace(),
            diff_max_bytes: default_diff_max_bytes(),
            vault_password: None,
        }
    }
}

impl AnsibleSection {
    /// regent-sdk's settings, with the Galaxy rules of the runner's external
    /// level: `https` servers and pinned versions from 2, signatures at 3.
    pub fn engine_settings(&self, level: Level) -> EngineSettings {
        EngineSettings {
            ansible: AnsibleSettings {
                program_dir: self.program_dir.as_ref().map(PathBuf::from),
                cache_dir: PathBuf::from(&self.content_cache),
                cache_revisions: self.cache_revisions,
                galaxy_servers: self
                    .galaxy_servers
                    .iter()
                    .map(|server| regent_sdk::engine::ansible::GalaxyServer {
                        name: server.name.clone(),
                        url: server.url.clone(),
                        token: server.token.clone(),
                        auth_url: server.auth_url.clone(),
                    })
                    .collect(),
                galaxy_policy: GalaxyPolicy {
                    require_https: level >= Level::Encrypted,
                    require_pinned_versions: level >= Level::Encrypted,
                    verify_signatures: level >= Level::Hardened,
                    keyring: self.keyring.as_ref().map(PathBuf::from),
                },
                cancel_grace: Duration::from_secs(self.cancel_grace_sec),
                diff_max_bytes: self.diff_max_bytes,
                vault_password: self.vault_password.clone(),
            },
        }
    }

    /// D19 checks of an Ansible runner (`ansible-playbook` found).
    pub fn checks(&self, level: Level) -> Vec<Result<(), String>> {
        let mut checks = Vec::new();
        if level >= Level::Hardened && self.keyring.is_none() {
            checks.push(Err(format!(
                "[ansible] keyring is required at external level {} (collection signatures)",
                level.name()
            )));
        }
        if level >= Level::Encrypted {
            for server in &self.galaxy_servers {
                if !server.url.starts_with("https://") {
                    checks.push(Err(format!(
                        "[ansible] galaxy server {}: https required at external level {}",
                        server.name,
                        level.name()
                    )));
                }
            }
        }
        checks
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerSection {
    /// Runner pool served by this process (D4), e.g. a network zone.
    #[serde(default = "default_pool")]
    pub pool: String,
    /// Assessments run concurrently (prefetch of the assess queue).
    #[serde(default = "default_concurrency")]
    pub assess_concurrency: u16,
    /// Prefetch of each owned Apply partition (different hosts run
    /// concurrently; a second Apply for a busy host waits locally).
    #[serde(default = "default_apply_prefetch")]
    pub apply_prefetch: u16,
    /// Apply runs run at once by this runner, all partitions together (each
    /// opens a connection to its host); the others wait their turn, still
    /// pending. Without it, an Apply of thousands of hosts would run up to
    /// `apply_prefetch` × owned partitions at once (1024 by default) and
    /// overwhelm SSH servers, bastions or the runner itself. 0 reads as 1.
    #[serde(default = "default_concurrency")]
    pub apply_concurrency: u16,
    /// D34: REPL commands run at once by this runner (prefetch of the pool's
    /// REPL queue), apart from regular tasks: a REPL session never takes
    /// their slots. 0 reads as 1.
    #[serde(default = "default_concurrency")]
    pub repl_concurrency: u16,
    /// D51: Apply runs of agent-based hosts waiting for their agent at once
    /// (the work happens on the hosts; apart from `apply_concurrency`).
    /// 0 reads as 1.
    #[serde(default = "default_agent_concurrency")]
    pub agent_concurrency: u16,
    /// D51: longest wait for an agent's answers before its task is handed
    /// back (keep it below the task queues' `consumer_timeout`).
    #[serde(default = "default_agent_wait")]
    pub agent_wait_sec: u64,
    /// D7 look-back on `regency.control`: longest task TTL + consumer_timeout.
    #[serde(default = "default_lookback")]
    pub control_lookback_sec: u64,
    /// On SIGTERM: time left to running tasks before they are stopped and
    /// handed back to the queue.
    #[serde(default = "default_grace")]
    pub shutdown_grace_sec: u64,
    /// Shard-ownership round period (D3 machinery for Apply partitions).
    #[serde(default = "default_lock_retry")]
    pub lock_retry_sec: u64,
    /// D24: publish what running tasks do on `regency.live` (live views). The
    /// run's log is kept with its report either way (`run_log_max_bytes`
    /// setting).
    #[serde(default = "default_live")]
    pub live: bool,
    /// D25: the runner's SSH identity, an OpenSSH private key file (public
    /// key in `<file>.pub`), generated (ed25519) at startup when missing. Its
    /// public key is advertised in the instance status; new SSH hosts
    /// reference the file (`files` secret provider). Unset = none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<String>,
}

fn default_pool() -> String {
    "default".to_string()
}
fn default_concurrency() -> u16 {
    16
}
fn default_agent_concurrency() -> u16 {
    256
}
fn default_agent_wait() -> u64 {
    1800
}
fn default_apply_prefetch() -> u16 {
    4
}
fn default_lookback() -> u64 {
    86_400
}
fn default_grace() -> u64 {
    60
}
fn default_lock_retry() -> u64 {
    5
}
fn default_live() -> bool {
    true
}

impl Default for RunnerSection {
    fn default() -> Self {
        Self {
            pool: default_pool(),
            assess_concurrency: default_concurrency(),
            apply_prefetch: default_apply_prefetch(),
            apply_concurrency: default_concurrency(),
            repl_concurrency: default_concurrency(),
            agent_concurrency: default_agent_concurrency(),
            agent_wait_sec: default_agent_wait(),
            control_lookback_sec: default_lookback(),
            shutdown_grace_sec: default_grace(),
            lock_retry_sec: default_lock_retry(),
            live: default_live(),
            ssh_key: None,
        }
    }
}

/// D19 checks of the external level: per task (`security::check_host`), none
/// at startup.
pub fn external_checks(_config: &Config) -> Vec<Result<(), String>> {
    Vec::new()
}
