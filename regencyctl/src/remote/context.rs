//! D42: contexts (`config.yaml`, shareable) and their credentials
//! (`credentials.yaml`, 0600), like kubeconfig; environment variables for
//! CI, flags over both.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub current: String,
    #[serde(default)]
    pub contexts: Vec<Context>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub name: String,
    /// api's gRPC address (not gRPC-Web), `https://…` or `http://…`.
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Required for `http://` other than localhost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plaintext: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub contexts: BTreeMap<String, Credential>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub token: String,
    /// `session` (from a login) or `api_token`.
    pub kind: String,
    /// Unix seconds; 0 = not known (API tokens: api decides).
    #[serde(default)]
    pub expires_at: i64,
}

/// `REGENCY_CONFIG`, else `~/.config/regency/config.yaml`
/// (`%APPDATA%\regency\config.yaml` on Windows).
pub fn config_path() -> PathBuf {
    if let Ok(path) = std::env::var("REGENCY_CONFIG")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    config_dir().join("config.yaml")
}

fn config_dir() -> PathBuf {
    if cfg!(windows)
        && let Ok(appdata) = std::env::var("APPDATA")
    {
        return PathBuf::from(appdata).join("regency");
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("regency");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("regency")
}

/// Next to the config file.
pub fn credentials_path(config: &Path) -> PathBuf {
    config.with_file_name("credentials.yaml")
}

pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(path),
    }
}

fn read_yaml<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> anyhow::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(T::default()),
        Ok(text) => {
            yaml_serde::from_str(&text).with_context(|| format!("reading {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn write_file(path: &Path, text: &str, private: bool) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        read_yaml(path)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_file(path, &yaml_serde::to_string(self)?, false)
    }

    pub fn get(&self, name: &str) -> Option<&Context> {
        self.contexts.iter().find(|c| c.name == name)
    }

    /// Add or replace a context by name.
    pub fn upsert(&mut self, context: Context) {
        match self.contexts.iter_mut().find(|c| c.name == context.name) {
            Some(existing) => *existing = context,
            None => self.contexts.push(context),
        }
    }
}

impl Credentials {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        read_yaml(path)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_file(path, &yaml_serde::to_string(self)?, true)
    }
}

/// What a command connects with, after flags, environment and files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub context: Context,
    pub token: Option<String>,
}

/// Flags (highest), then `REGENCY_*` variables, then the files.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub context: Option<String>,
    pub server: Option<String>,
    pub token_file: Option<String>,
}

pub fn resolve(
    overrides: &Overrides,
    env: &dyn Fn(&str) -> Option<String>,
    config: &Config,
    credentials: &Credentials,
) -> anyhow::Result<Resolved> {
    let name = overrides
        .context
        .clone()
        .or_else(|| env("REGENCY_CONTEXT"))
        .unwrap_or_else(|| config.current.clone());
    let mut context = config.get(&name).cloned().unwrap_or_else(|| Context {
        name: name.clone(),
        ..Context::default()
    });
    if let Some(server) = overrides.server.clone().or_else(|| env("REGENCY_SERVER")) {
        context.server = server;
    }
    if let Some(ca) = env("REGENCY_CA_FILE") {
        context.ca_file = Some(ca);
    }
    if context.server.is_empty() {
        if name.is_empty() {
            bail!("no context: run `regencyctl login <server>` or set REGENCY_SERVER");
        }
        bail!("no context named {name}: see `regencyctl context list`");
    }
    let token_file = overrides
        .token_file
        .clone()
        .or_else(|| env("REGENCY_TOKEN_FILE"));
    let token = if let Some(file) = token_file {
        Some(
            std::fs::read_to_string(expand_home(&file))
                .with_context(|| format!("reading the token file {file}"))?
                .trim()
                .to_string(),
        )
    } else if let Some(token) = env("REGENCY_TOKEN") {
        Some(token)
    } else {
        credentials
            .contexts
            .get(&context.name)
            .map(|c| c.token.clone())
    };
    Ok(Resolved { context, token })
}

/// D19's spirit for a client carrying credentials: clear text only when
/// asked, or on the same machine.
pub fn check_plaintext(context: &Context) -> anyhow::Result<()> {
    let Some(rest) = context.server.strip_prefix("http://") else {
        if context.server.starts_with("https://") {
            return Ok(());
        }
        bail!(
            "server {}: give https://… (or http://… with plaintext)",
            context.server
        );
    };
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    if context.plaintext || matches!(host, "localhost" | "127.0.0.1") || rest.starts_with("[::1]") {
        return Ok(());
    }
    bail!(
        "{} is not encrypted: credentials would travel in clear text. Use https://, or log in with --plaintext to accept it",
        context.server
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            current: "prod".into(),
            contexts: vec![
                Context {
                    name: "prod".into(),
                    server: "https://regency.example.com".into(),
                    ..Context::default()
                },
                Context {
                    name: "lab".into(),
                    server: "http://lab.example.com:8080".into(),
                    plaintext: true,
                    ..Context::default()
                },
            ],
        }
    }

    fn credentials() -> Credentials {
        Credentials {
            contexts: BTreeMap::from([(
                "prod".to_string(),
                Credential {
                    token: "stored".into(),
                    kind: "session".into(),
                    expires_at: 0,
                },
            )]),
        }
    }

    #[test]
    fn flags_win_over_environment_which_wins_over_files() {
        let none = |_: &str| None;
        let resolved = resolve(&Overrides::default(), &none, &config(), &credentials()).unwrap();
        assert_eq!(resolved.context.name, "prod");
        assert_eq!(resolved.token.as_deref(), Some("stored"));

        let env = |key: &str| match key {
            "REGENCY_CONTEXT" => Some("lab".to_string()),
            "REGENCY_TOKEN" => Some("from-env".to_string()),
            _ => None,
        };
        let resolved = resolve(&Overrides::default(), &env, &config(), &credentials()).unwrap();
        assert_eq!(resolved.context.server, "http://lab.example.com:8080");
        assert_eq!(resolved.token.as_deref(), Some("from-env"));

        let flags = Overrides {
            context: Some("prod".into()),
            server: Some("https://other:8443".into()),
            token_file: None,
        };
        let resolved = resolve(&flags, &env, &config(), &credentials()).unwrap();
        assert_eq!(resolved.context.server, "https://other:8443");

        let ci = |key: &str| (key == "REGENCY_SERVER").then(|| "https://ci".to_string());
        let resolved = resolve(
            &Overrides::default(),
            &ci,
            &Config::default(),
            &Credentials::default(),
        )
        .unwrap();
        assert_eq!(
            (resolved.context.server.as_str(), resolved.token),
            ("https://ci", None)
        );
        assert!(
            resolve(
                &Overrides::default(),
                &none,
                &Config::default(),
                &Credentials::default()
            )
            .is_err()
        );
    }

    #[test]
    fn clear_text_needs_consent_unless_local() {
        let context = |server: &str, plaintext| Context {
            name: "x".into(),
            server: server.into(),
            plaintext,
            ..Context::default()
        };
        assert!(check_plaintext(&context("https://a", false)).is_ok());
        assert!(check_plaintext(&context("http://localhost:8080", false)).is_ok());
        assert!(check_plaintext(&context("http://127.0.0.1:8080", false)).is_ok());
        assert!(check_plaintext(&context("http://10.0.0.1:8080", false)).is_err());
        assert!(check_plaintext(&context("http://10.0.0.1:8080", true)).is_ok());
        assert!(check_plaintext(&context("regency:8080", true)).is_err());
    }
}
