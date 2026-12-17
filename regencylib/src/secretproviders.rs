//! D62: secret providers declared centrally (Secrets page), in the
//! settings document (`secret_providers`), for the runners: each runner
//! adds those of its pool to the providers of its local `[secrets]`
//! (which stays local, D21: a service needs it to reach CouchDB) and
//! follows changes. Only names, kinds and non-secret settings are stored:
//! a cloud provider's own credentials come from the runner's environment
//! (instance role, workload identity, `AWS_*` / `GOOGLE_APPLICATION_CREDENTIALS`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::SettingsDoc;

/// The settings key.
pub const SETTING: &str = "secret_providers";

/// What a provider reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// A file on the runner; the reference is its path.
    Files,
    /// An environment variable of the runner; the reference is its name.
    Env,
    /// AWS Secrets Manager; the reference is the secret's ARN or name.
    Aws,
    /// Google Cloud Secret Manager; the reference is the secret version's
    /// resource name (`projects/…/secrets/…/versions/latest`).
    Gcp,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Files => "files",
            ProviderKind::Env => "env",
            ProviderKind::Aws => "aws",
            ProviderKind::Gcp => "gcp",
        }
    }
}

/// One declared provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredProvider {
    /// What secret references name (`Provider`).
    pub name: String,
    pub kind: ProviderKind,
    /// The runner pools that get it; empty = every pool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<String>,
    /// AWS only: the region (empty = the runner's environment).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl DeclaredProvider {
    pub fn serves(&self, pool: &str) -> bool {
        self.pools.is_empty() || self.pools.iter().any(|p| p == pool)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Check the setting's value as `settings.set` receives it; the value to
/// store (trimmed).
pub fn validate(value: &Value) -> Result<Value, String> {
    let mut list: Vec<DeclaredProvider> = serde_json::from_value(value.clone()).map_err(|e| {
        format!("{SETTING} is a list of {{\"name\", \"kind\": files|env|aws|gcp, …}}: {e}")
    })?;
    let mut seen = std::collections::BTreeSet::new();
    for provider in &mut list {
        provider.name = provider.name.trim().to_string();
        provider.region = provider.region.trim().to_string();
        provider.description = provider.description.trim().to_string();
        provider.pools = provider
            .pools
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if !valid_name(&provider.name) {
            return Err(format!(
                "secret provider {:?}: a name of letters, digits, '-', '_' or '.'",
                provider.name
            ));
        }
        if !seen.insert(provider.name.clone()) {
            return Err(format!(
                "secret provider {} is declared twice",
                provider.name
            ));
        }
        if provider.kind != ProviderKind::Aws && !provider.region.is_empty() {
            return Err(format!(
                "secret provider {}: a region is for AWS providers",
                provider.name
            ));
        }
    }
    serde_json::to_value(&list).map_err(|e| e.to_string())
}

/// The declared providers (an unreadable value: none).
pub fn declared(settings: &SettingsDoc) -> Vec<DeclaredProvider> {
    settings
        .values
        .get(SETTING)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Those a runner of `pool` adds to its own.
pub fn for_pool(list: &[DeclaredProvider], pool: &str) -> Vec<DeclaredProvider> {
    list.iter().filter(|p| p.serves(pool)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn declarations_are_checked_and_trimmed() {
        let value = validate(&json!([
            { "name": " vault-dmz ", "kind": "aws", "region": "eu-west-3", "pools": ["dmz", " "] },
            { "name": "gcp", "kind": "gcp" },
        ]))
        .unwrap();
        let list: Vec<DeclaredProvider> = serde_json::from_value(value).unwrap();
        assert_eq!(list[0].name, "vault-dmz");
        assert_eq!(list[0].pools, ["dmz"]);
        assert!(list[0].serves("dmz") && !list[0].serves("default"));
        assert!(list[1].serves("anything"));
        assert_eq!(for_pool(&list, "default").len(), 1);
        assert!(validate(&json!([{ "name": "a b", "kind": "env" }])).is_err());
        assert!(validate(&json!([{ "name": "a", "kind": "vault" }])).is_err());
        assert!(validate(&json!([{ "name": "a", "kind": "env", "region": "x" }])).is_err());
        assert!(
            validate(&json!([{ "name": "a", "kind": "env" }, { "name": "a", "kind": "files" }]))
                .is_err()
        );
    }
}
