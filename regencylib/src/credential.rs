//! D61: named credentials. A host definition may name a credential
//! (`credential:{source_id}:{name}`, a secret reference with its kind and
//! login) instead of carrying its own authentication: when the catalog's
//! host definitions are read ([`crate::wlm::hostdefs`]), the credential's
//! current reference replaces the builder's, so a rotated reference reaches
//! every host using it. Only references are stored and sent (D9).

use std::collections::BTreeMap;

use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::hosts::privilege::LoginKeyRef;
use regent_sdk::hosts::transports::Connection;
use regent_sdk::hosts::transports::ssh2::Ssh2AuthReference;
use regent_sdk::hosts::transports::sshoq::SshoqAuthReference;

use crate::model::{CredentialDef, CredentialKind, HostDef};

/// `builder`'s authentication taken from `credential` (its host key, URL
/// path and TLS settings kept).
pub fn apply(builder: &mut ManagedHostBuilder, credential: &CredentialDef) -> Result<(), String> {
    let secret = credential.secret.clone();
    let key = || LoginKeyRef::from(credential.username.clone(), secret.clone());
    match (&mut builder.connection, credential.kind) {
        (Some(Connection::Ssh2(auth)), CredentialKind::SshKey) => {
            auth.auth_method = Ssh2AuthReference::Key(key());
        }
        (Some(Connection::Ssh2(auth)), CredentialKind::Password) => {
            auth.auth_method = Ssh2AuthReference::UsernamePassword(secret);
        }
        (Some(Connection::Sshoq(auth)), CredentialKind::SshKey) => {
            auth.auth_method = SshoqAuthReference::Key(key());
        }
        (Some(Connection::Sshoq(auth)), CredentialKind::Password) => {
            auth.auth_method = SshoqAuthReference::UsernamePassword(secret);
        }
        (Some(Connection::Sshoq(auth)), CredentialKind::Token) => {
            auth.auth_method = SshoqAuthReference::BearerToken(secret);
        }
        (Some(Connection::Ssh2(_)), CredentialKind::Token) => {
            return Err(format!(
                "credential {}: a bearer token is for SSHOQ hosts",
                credential.reference()
            ));
        }
        (Some(Connection::Localhost(_)) | None, _) => {
            return Err(format!(
                "credential {}: for SSH and SSHOQ hosts only",
                credential.reference()
            ));
        }
    }
    Ok(())
}

/// The credentials of the catalog by reference (`{source_id}/{name}`).
pub fn by_reference<'a>(
    credentials: impl IntoIterator<Item = &'a CredentialDef>,
) -> BTreeMap<String, &'a CredentialDef> {
    credentials
        .into_iter()
        .map(|c| (c.reference(), c))
        .collect()
}

/// Every definition naming a credential gets its authentication. A
/// credential missing or not fitting the connection leaves the definition
/// as stored (the copy saved with it), logged.
pub fn resolve(defs: &mut [HostDef], credentials: &BTreeMap<String, &CredentialDef>) {
    for def in defs {
        let Some(reference) = def.credential.as_deref() else {
            continue;
        };
        let outcome = match credentials.get(reference) {
            Some(credential) => apply(&mut def.builder, credential),
            None => Err(format!("credential {reference} does not exist")),
        };
        if let Err(error) = outcome {
            tracing::warn!(host_id = %def.host_id, %error, "host definition kept its stored authentication");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regent_sdk::hosts::transports::ssh2::{Ssh2Auth, Ssh2HostKey};
    use regent_sdk::hosts::transports::sshoq::SshoqAuth;
    use regent_sdk::secrets::SecretReference;

    fn credential(kind: CredentialKind, username: &str) -> CredentialDef {
        CredentialDef {
            source_id: "ui".into(),
            name: "ops".into(),
            kind,
            username: username.into(),
            secret: SecretReference::from("/etc/regency/keys/ops", Some("files".into())),
            description: String::new(),
        }
    }

    fn ssh() -> ManagedHostBuilder {
        let auth = Ssh2Auth::key("old", SecretReference::from("/old", None))
            .with_host_key(Ssh2HostKey::Fingerprints(vec!["SHA256:x".into()]));
        ManagedHostBuilder::new("h", "h:22", Some(Connection::Ssh2(auth)))
    }

    fn json(builder: &ManagedHostBuilder) -> serde_json::Value {
        serde_json::to_value(builder).unwrap()
    }

    #[test]
    fn a_credential_replaces_the_authentication_only() {
        let mut builder = ssh();
        apply(&mut builder, &credential(CredentialKind::SshKey, "ops")).unwrap();
        let stored = &json(&builder)["Connection"]["Ssh2"];
        assert_eq!(
            stored["AuthMethod"],
            serde_json::json!({ "Key": { "Username": "ops",
                "Key": { "SecRef": "/etc/regency/keys/ops", "Provider": "files" } } })
        );
        assert_eq!(
            stored["HostKey"]["Fingerprints"],
            serde_json::json!(["SHA256:x"])
        );

        let mut builder = ssh();
        apply(&mut builder, &credential(CredentialKind::Password, "")).unwrap();
        assert!(json(&builder)["Connection"]["Ssh2"]["AuthMethod"]["UsernamePassword"].is_object());
        assert!(apply(&mut ssh(), &credential(CredentialKind::Token, "")).is_err());

        let sshoq = SshoqAuth::key("old", SecretReference::from("/old", None)).with_path("/p");
        let mut builder = ManagedHostBuilder::new("h", "h:443", Some(Connection::Sshoq(sshoq)));
        apply(&mut builder, &credential(CredentialKind::Token, "")).unwrap();
        let sshoq = &json(&builder)["Connection"]["Sshoq"];
        assert!(sshoq["AuthMethod"]["BearerToken"].is_object());
        assert_eq!(sshoq["Path"], "/p");
    }

    #[test]
    fn definitions_follow_their_credential() {
        let def = |credential: Option<&str>| HostDef {
            source_id: "ui".into(),
            host_id: "h".into(),
            builder: ssh(),
            labels: BTreeMap::new(),
            pool: None,
            engine: regent_sdk::engine::EngineKind::Embedded,
            groups: Vec::new(),
            collected_sources: Vec::new(),
            credential: credential.map(str::to_string),
        };
        let ops = credential(CredentialKind::SshKey, "ops");
        let credentials = by_reference([&ops]);
        let mut defs = vec![def(Some("ui/ops")), def(None), def(Some("ui/gone"))];
        resolve(&mut defs, &credentials);
        let user = |d: &HostDef| {
            json(&d.builder)["Connection"]["Ssh2"]["AuthMethod"]["Key"]["Username"].clone()
        };
        assert_eq!(user(&defs[0]), "ops");
        assert_eq!(user(&defs[1]), "old");
        assert_eq!(
            user(&defs[2]),
            "old",
            "a missing credential keeps the stored copy"
        );
    }

    #[test]
    fn credentials_are_checked() {
        assert!(credential(CredentialKind::SshKey, "ops").validate().is_ok());
        assert!(credential(CredentialKind::SshKey, "").validate().is_err());
        assert!(
            credential(CredentialKind::Password, "ops")
                .validate()
                .is_err()
        );
        let mut blank = credential(CredentialKind::Token, "");
        blank.secret = SecretReference::from(" ", None);
        assert!(blank.validate().is_err());
    }
}
