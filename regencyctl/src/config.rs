//! `regencyctl` configuration: admin credentials (never given to services)
//! and the passwords of each service account.

use std::collections::BTreeMap;

use regencylib::config::{CouchDbConfig, LogConfig, RabbitMqConfig, SecretsConfig};
use regencylib::topology::TopologyConfig;
use regent_sdk::secrets::SecretReference;
use serde::Deserialize;

/// The keys of [`Config`]: the `REGENCY_*` variables setting anything else are
/// not regencyctl's (`regencylib::config::load_own`).
pub const TOP_LEVEL: [&str; 10] = [
    "rabbitmq",
    "rabbitmq_management_url",
    "couchdb",
    "secrets",
    "log",
    "topology",
    "pools",
    "accounts",
    "bootstrap",
    "security",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// RabbitMQ admin connection (AMQP, for the topology).
    #[serde(default)]
    pub rabbitmq: RabbitMqConfig,
    /// RabbitMQ management API, e.g. `http://localhost:15672`.
    #[serde(default = "default_management")]
    pub rabbitmq_management_url: String,
    /// CouchDB admin connection.
    #[serde(default)]
    pub couchdb: CouchDbConfig,
    #[serde(default)]
    pub secrets: SecretsConfig,
    #[serde(default)]
    pub log: LogConfig,
    #[serde(default)]
    pub topology: TopologyConfig,
    /// Runner pools whose task queues are declared up front.
    #[serde(default = "default_pools")]
    pub pools: Vec<String>,
    /// Service accounts: `[accounts.<service>]`; `agent_gateway` (TOML
    /// style) and `agent-gateway` (the service's name) are the same account.
    #[serde(default, deserialize_with = "service_keys")]
    pub accounts: BTreeMap<String, Account>,
    #[serde(default)]
    pub bootstrap: Option<Bootstrap>,
    /// D19: `internal` applies to regencyctl's admin links (AMQP, management
    /// API, CouchDB); `external` is unused.
    #[serde(default)]
    pub security: regencylib::security::SecurityConfig,
}

fn service_keys<'de, D>(deserializer: D) -> Result<BTreeMap<String, Account>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let accounts = BTreeMap::<String, Account>::deserialize(deserializer)?;
    let mut normalized = BTreeMap::new();
    for (service, account) in accounts {
        let name = service.replace('_', "-");
        if normalized.insert(name.clone(), account).is_some() {
            return Err(serde::de::Error::custom(format!(
                "[accounts.{name}] is given twice"
            )));
        }
    }
    Ok(normalized)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// RabbitMQ user (default `regency-<service>`).
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub rabbitmq_password: Option<SecretReference>,
    #[serde(default)]
    pub couchdb_password: Option<SecretReference>,
}

/// D12 bootstrap admin.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    #[serde(default = "default_admin")]
    pub name: String,
    pub password: SecretReference,
}

fn default_management() -> String {
    "http://localhost:15672".to_string()
}
fn default_pools() -> Vec<String> {
    vec!["default".to_string()]
}
fn default_admin() -> String {
    "admin".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_lists_every_key() {
        let refusal = regencylib::config::load_from_str::<Config>("nope = 1", "test", [])
            .unwrap_err()
            .to_string();
        let expected: Vec<&str> = refusal
            .split_once("expected one of ")
            .unwrap()
            .1
            .split('`')
            .skip(1)
            .step_by(2)
            .collect();
        assert_eq!(expected, TOP_LEVEL);
    }

    #[test]
    fn shipped_configs_name_known_accounts() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        for file in [
            "deploy/docker/aio/regency/regencyctl.toml",
            "packaging/config/regencyctl.toml",
            "packaging/windows/regencyctl.toml",
            "dev/regencyctl.toml",
        ] {
            let text = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
            let config: Config =
                regencylib::config::load_from_str(&text, file, Vec::<(String, String)>::new())
                    .unwrap_or_else(|e| panic!("{file}: {e}"));
            assert!(config.accounts.contains_key("agent-gateway"), "{file}");
            for service in config.accounts.keys() {
                assert!(
                    crate::permissions::for_service(service).is_some()
                        || crate::permissions::couch_role(service).is_some(),
                    "{file}: [accounts.{service}]"
                );
            }
        }
    }
}
