//! D53: WebAuthn security keys and passkeys as second factors of local
//! users, next to TOTP. The relying party comes from the settings
//! (`webauthn_rp_id`, `webauthn_origins`); ceremony states travel signed in
//! short-lived tokens, so any replica finishes what another one started.

use regencylib::identity::{IdentitySettings, origin_in_rp};
use regencylib::model::SecurityKeyDoc;
use sha2::{Digest, Sha256};
use tonic::Status;
use webauthn_rs::prelude::{SecurityKey, Url, Uuid, Webauthn, WebauthnBuilder};

pub fn relying_party(identity: &IdentitySettings) -> Result<Webauthn, Status> {
    let rp_id = identity.webauthn_rp_id.as_str();
    if rp_id.is_empty() {
        return Err(Status::failed_precondition(
            "security keys are not set up: an admin sets the WebAuthn domain and origins in Settings",
        ));
    }
    let origins: Vec<Url> = identity
        .webauthn_origins
        .iter()
        .filter(|origin| origin_in_rp(origin, rp_id))
        .filter_map(|origin| Url::parse(origin).ok())
        .collect();
    let (first, others) = origins.split_first().ok_or_else(|| {
        Status::failed_precondition(format!(
            "no web client origin within {rp_id}: an admin sets the WebAuthn origins in Settings"
        ))
    })?;
    let mut builder = WebauthnBuilder::new(rp_id, first)
        .map_err(|e| Status::failed_precondition(format!("WebAuthn settings: {e}")))?
        .rp_name("regency");
    for origin in others {
        builder = builder.append_allowed_origin(origin);
    }
    builder
        .build()
        .map_err(|e| Status::failed_precondition(format!("WebAuthn settings: {e}")))
}

pub fn available(identity: &IdentitySettings) -> bool {
    relying_party(identity).is_ok()
}

/// The WebAuthn user handle of an account: stable, reveals nothing.
pub fn user_handle(name: &str) -> Uuid {
    let digest = Sha256::digest(format!("regency-user:{name}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

pub fn credentials(keys: &[SecurityKeyDoc]) -> Vec<SecurityKey> {
    keys.iter()
        .filter_map(|key| serde_json::from_value(key.credential.clone()).ok())
        .collect()
}

pub fn credential_id(key: &SecurityKey) -> String {
    serde_json::to_value(key.cred_id())
        .ok()
        .and_then(|id| id.as_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn fingerprint(state: &str) -> String {
    hex::encode(Sha256::digest(state.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use regencylib::model::SettingsDoc;

    fn settings(rp_id: &str, origins: &[&str]) -> IdentitySettings {
        let mut doc = SettingsDoc::default();
        doc.values.insert(
            regencylib::identity::WEBAUTHN_RP_ID_KEY.to_string(),
            rp_id.into(),
        );
        doc.values.insert(
            regencylib::identity::WEBAUTHN_ORIGINS_KEY.to_string(),
            origins.to_vec().into(),
        );
        IdentitySettings::from_doc(&doc)
    }

    #[test]
    fn the_relying_party_needs_a_domain_and_an_origin_within_it() {
        assert!(relying_party(&settings("", &["https://regency.example.com"])).is_err());
        assert!(relying_party(&settings("example.com", &["https://other.org"])).is_err());
        let rp = relying_party(&settings(
            "example.com",
            &["https://regency.example.com", "https://other.org"],
        ))
        .unwrap();
        assert_eq!(rp.get_allowed_origins().len(), 1);
        let (options, _state) = rp
            .start_securitykey_registration(
                user_handle("alice"),
                "alice",
                "alice",
                None,
                None,
                None,
            )
            .unwrap();
        let options = serde_json::to_value(options).unwrap();
        assert_eq!(options["publicKey"]["rp"]["id"], "example.com");
    }

    #[test]
    fn user_handles_are_stable_and_distinct() {
        assert_eq!(user_handle("alice"), user_handle("alice"));
        assert_ne!(user_handle("alice"), user_handle("bob"));
    }
}
