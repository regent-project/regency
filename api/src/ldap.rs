//! D39: password sign-in against LDAP / Active Directory directories, for
//! users without a local account.

use std::sync::Arc;
use std::time::Duration;

use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, ldap_escape};
use regent_sdk::secrets::SecretProvidersPool;
use tracing::{info, warn};

use crate::config::LdapDirectory;

/// A directory with its service account's password read at start.
pub struct Directory {
    pub config: LdapDirectory,
    bind_password: Option<String>,
    tls: Option<Arc<rustls::ClientConfig>>,
}

/// Who a directory says signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryUser {
    pub directory: String,
    pub name: String,
    pub groups: Vec<String>,
}

pub enum Outcome {
    /// The password matches.
    Accepted(DirectoryUser),
    /// No such user in any directory, or a wrong password.
    Refused,
    /// A directory could not be asked (logged).
    Unavailable,
}

impl Directory {
    pub async fn new(config: LdapDirectory, secrets: &SecretProvidersPool) -> anyhow::Result<Self> {
        let bind_password = match &config.bind_password {
            Some(reference) => Some(
                regencylib::config::resolve_secret(secrets, reference)
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("LDAP directory {}: bind_password: {e}", config.name)
                    })?,
            ),
            None => None,
        };
        let tls = match &config.ca_file {
            Some(path) => {
                let pem = std::fs::read(path)
                    .map_err(|e| anyhow::anyhow!("LDAP directory {}: {path}: {e}", config.name))?;
                let mut roots = rustls::RootCertStore::empty();
                for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                    roots.add(cert?)?;
                }
                Some(Arc::new(
                    rustls::ClientConfig::builder_with_provider(Arc::new(
                        rustls::crypto::aws_lc_rs::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .map_err(|e| anyhow::anyhow!("LDAP directory {}: TLS: {e}", config.name))?
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
                ))
            }
            None => None,
        };
        Ok(Self {
            config,
            bind_password,
            tls,
        })
    }

    fn settings(&self) -> LdapConnSettings {
        let mut settings = LdapConnSettings::new()
            .set_conn_timeout(Duration::from_secs(self.config.timeout_sec.max(1)))
            .set_starttls(self.config.starttls);
        if let Some(tls) = &self.tls {
            settings = settings.set_config(tls.clone());
        }
        settings
    }

    /// `Ok(None)`: no such user or a wrong password.
    async fn check(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<DirectoryUser>, ldap3::LdapError> {
        // an empty password is an anonymous bind, which "succeeds"
        if password.is_empty() || username.is_empty() {
            return Ok(None);
        }
        let timeout = Duration::from_secs(self.config.timeout_sec.max(1));
        let (conn, mut ldap) =
            LdapConnAsync::with_settings(self.settings(), &self.config.url).await?;
        ldap3::drive!(conn);
        ldap.with_timeout(timeout);
        if let Some(dn) = &self.config.bind_dn {
            ldap.simple_bind(dn, self.bind_password.as_deref().unwrap_or_default())
                .await?
                .success()?;
        }
        let filter = self
            .config
            .user_filter
            .replace("{username}", &ldap_escape(username));
        let attributes = vec![self.config.group_attribute.as_str()];
        ldap.with_timeout(timeout);
        let (entries, _) = ldap
            .search(&self.config.user_base, Scope::Subtree, &filter, attributes)
            .await?
            .success()?;
        if entries.len() != 1 {
            let _ = ldap.unbind().await;
            return Ok(None);
        }
        let entry = SearchEntry::construct(entries.into_iter().next().expect("one entry"));
        ldap.with_timeout(timeout);
        let bound = ldap.simple_bind(&entry.dn, password).await?;
        if bound.rc != 0 {
            let _ = ldap.unbind().await;
            return Ok(None);
        }
        let groups = match &self.config.group_base {
            Some(base) => {
                let filter = self
                    .config
                    .group_filter
                    .replace("{dn}", &ldap_escape(entry.dn.as_str()))
                    .replace("{username}", &ldap_escape(username));
                if let Some(dn) = &self.config.bind_dn {
                    ldap.simple_bind(dn, self.bind_password.as_deref().unwrap_or_default())
                        .await?
                        .success()?;
                }
                ldap.with_timeout(timeout);
                let (groups, _) = ldap
                    .search(
                        base,
                        Scope::Subtree,
                        &filter,
                        vec![self.config.group_name_attribute.as_str()],
                    )
                    .await?
                    .success()?;
                groups
                    .into_iter()
                    .filter_map(|g| {
                        SearchEntry::construct(g)
                            .attrs
                            .get(&self.config.group_name_attribute)
                            .and_then(|v| v.first().cloned())
                    })
                    .collect()
            }
            None => entry
                .attrs
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&self.config.group_attribute))
                .map(|(_, values)| values.iter().filter_map(|dn| group_name(dn)).collect())
                .unwrap_or_default(),
        };
        let _ = ldap.unbind().await;
        Ok(Some(DirectoryUser {
            directory: self.config.name.clone(),
            name: username.to_string(),
            groups,
        }))
    }
}

/// `cn=ops,ou=groups,dc=example,dc=com` → `ops` (escapes of RFC 4514
/// honoured: `cn=a\,b,…` → `a,b`).
pub fn group_name(dn: &str) -> Option<String> {
    let mut first = String::new();
    let mut escaped = false;
    for c in dn.chars() {
        match (escaped, c) {
            (false, '\\') => escaped = true,
            (false, ',') => break,
            _ => {
                first.push(c);
                escaped = false;
            }
        }
    }
    let (_, value) = first.split_once('=')?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Ask every directory in order; the first that knows the user decides.
pub async fn sign_in(directories: &[Directory], username: &str, password: &str) -> Outcome {
    let mut unavailable = false;
    for directory in directories {
        match directory.check(username, password).await {
            Ok(Some(user)) => {
                info!(directory = %directory.config.name, user = username, groups = user.groups.len(), "LDAP sign-in");
                return Outcome::Accepted(user);
            }
            Ok(None) => {}
            Err(e) => {
                warn!(directory = %directory.config.name, error = %e, "LDAP directory unavailable");
                unavailable = true;
            }
        }
    }
    if unavailable {
        Outcome::Unavailable
    } else {
        Outcome::Refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_are_named_by_their_first_value() {
        assert_eq!(group_name("cn=ops,ou=groups,dc=x").as_deref(), Some("ops"));
        assert_eq!(
            group_name("CN=Domain Admins,CN=Users,DC=corp").as_deref(),
            Some("Domain Admins")
        );
        assert_eq!(group_name("cn=a\\,b,dc=x").as_deref(), Some("a,b"));
        assert_eq!(group_name("nothing"), None);
    }

    #[test]
    fn usernames_are_escaped_in_filters() {
        let filter = "(uid={username})".replace("{username}", &ldap_escape("*)(uid=*"));
        assert_eq!(filter, "(uid=\\2a\\29\\28uid=\\2a)");
    }
}
