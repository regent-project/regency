//! Authentication (D12): session tokens (issued by Login, signed with the
//! shared key), API tokens of local accounts (`rgt_…`, argon2id hashes in
//! CouchDB), and OIDC tokens of configured providers (JWKS). D39: LDAP
//! directories for users without a local account, sign-in lockout, sign-ins
//! that may only finish setting their account up, token expiry and scope,
//! external groups mapped to regency groups.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use regencylib::authlimits::{AuthEvent, AuthLimits, AuthMessage};
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};
use regencylib::identity::ActorKind;
use regencylib::identity::TokenScope;
use regencylib::model::{AccountKind, PendingStep};
use regencylib::policy::{Principal, PrincipalKind};
use regencylib::security::Level;
use regencylib::tokens::{KeyRing, SESSION_AUDIENCE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tonic::Status;
use tracing::{info, warn};

use crate::config::OidcProvider;
use crate::ldap::{self, Directory};
use crate::mfa::{self, SecretBox};
use crate::view::View;
use crate::webauthn;

pub use regencylib::passwords::{hash as hash_secret, verify as verify_secret};

/// The authenticated caller.
#[derive(Debug, Clone)]
pub struct Caller {
    pub principal: Principal,
    pub bootstrap: bool,
    pub via: Via,
    /// Client address, for the audit log (D37).
    pub address: String,
    /// D39: what an API token may do (`Full` for every other caller).
    pub scope: TokenScope,
    /// D39: a password sign-in that may only finish setting the account up.
    pub pending: Option<PendingStep>,
    /// D39: an API token (account, token id, hour) whose use is to be
    /// recorded (once an hour per replica).
    pub token_use: Option<(String, String, i64)>,
    /// D44: change reference (metadata `regency-ticket`).
    pub ticket: Option<String>,
    /// D60: the session id of a session token.
    pub session: Option<String>,
    /// D60: a session whose use is to be recorded (principal, id, hour).
    pub session_use: Option<(String, String, i64)>,
}

impl Caller {
    pub fn new(principal: Principal, via: Via) -> Self {
        Self {
            principal,
            bootstrap: false,
            via,
            address: String::new(),
            scope: TokenScope::Full,
            pending: None,
            token_use: None,
            ticket: None,
            session: None,
            session_use: None,
        }
    }
}

/// How a caller proved who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Session,
    ApiToken,
    Oidc,
    /// D19 level 0: no credentials, acting as the bootstrap admin.
    Anonymous,
    /// D65: an incoming webhook, acting as the principal who saved it.
    Hook,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Session => "session",
            Via::ApiToken => "api_token",
            Via::Oidc => "oidc",
            Via::Anonymous => "anonymous",
            Via::Hook => "hook",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SessionClaims {
    sub: String,
    aud: String,
    exp: i64,
    iat: i64,
    /// D39: the LDAP directory that checked the password (no local account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    /// D39: its groups in that directory (mapped at each call).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
    /// D60: session id (listed on the Profile, revocable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sid: Option<String>,
    /// D60: the value a cookie session's requests carry in `x-regency-csrf`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    csrf: Option<String>,
}

/// D60: the web client's session cookie.
pub const SESSION_COOKIE: &str = "regency_session";
/// D60: the header a cookie session's requests must carry.
pub const CSRF_HEADER: &str = "x-regency-csrf";

/// A session token just issued.
pub struct NewSession {
    pub token: String,
    pub expires_at: i64,
    pub id: String,
    pub csrf: String,
    pub issued_at: i64,
}

/// D60: sign-in limits counted across api replicas (`regency.auth`).
pub struct SharedLimits {
    limits: Mutex<AuthLimits>,
    origin: String,
    out: tokio::sync::mpsc::UnboundedSender<AuthMessage>,
}

impl SharedLimits {
    pub fn new(origin: String) -> (Arc<Self>, tokio::sync::mpsc::UnboundedReceiver<AuthMessage>) {
        let (out, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Arc::new(Self {
                limits: Mutex::new(AuthLimits::default()),
                origin,
                out,
            }),
            rx,
        )
    }

    /// Counted here at once, then told to the other replicas.
    fn record(&self, event: AuthEvent, lockout_window_ms: i64) {
        let at_ms = chrono::Utc::now().timestamp_millis();
        self.limits
            .lock()
            .expect("limits")
            .apply(at_ms, &event, lockout_window_ms);
        let _ = self.out.send(AuthMessage {
            schema_version: regencylib::authlimits::SCHEMA_VERSION,
            origin: self.origin.clone(),
            at_ms,
            event,
        });
    }

    /// A message from the stream (this replica's own were counted already).
    pub fn received(&self, bytes: &[u8], lockout_window_ms: i64) {
        match AuthMessage::from_bytes(bytes) {
            Ok(message) if message.origin != self.origin => {
                let mut limits = self.limits.lock().expect("limits");
                limits.apply(message.at_ms, &message.event, lockout_window_ms);
                limits.prune(chrono::Utc::now().timestamp_millis(), lockout_window_ms);
            }
            Ok(_) => {}
            Err(e) => warn!(error = %e, "unreadable regency.auth message skipped"),
        }
    }
}

/// D37: a password checked, the second factor still to come.
const MFA_AUDIENCE: &str = "regency-mfa";
const MFA_TICKET_SEC: i64 = 300;
/// D37: a TOTP secret shown to its user, not yet confirmed.
const MFA_ENROLL_AUDIENCE: &str = "regency-mfa-enroll";
const MFA_ENROLL_SEC: i64 = 600;

/// D37/D53: a `Login` ticket; `webauthn` = the security-key challenge
/// state (`SecurityKeyAuthentication`, JSON) when the account has keys.
#[derive(Debug, Serialize, Deserialize)]
struct TicketClaims {
    sub: String,
    aud: String,
    exp: i64,
    iat: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webauthn: Option<String>,
}

/// D53: a security key being registered (`SecurityKeyRegistration`, JSON).
const KEY_ENROLL_AUDIENCE: &str = "regency-key-enroll";

#[derive(Debug, Serialize, Deserialize)]
struct KeyEnrollClaims {
    sub: String,
    aud: String,
    exp: i64,
    iat: i64,
    state: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct EnrollClaims {
    sub: String,
    aud: String,
    exp: i64,
    iat: i64,
    /// The secret, sealed as it will be stored.
    secret: String,
}

/// What a password login gives.
pub enum LoginOutcome {
    /// The session, what the account must still do (D39).
    Session(NewSession, Option<PendingStep>),
    /// D37: a ticket for `LoginMfa`.
    SecondFactor(MfaTicket),
}

pub struct MfaTicket {
    pub ticket: String,
    /// D53: WebAuthn request options (JSON) when the account has keys.
    pub webauthn_options: Option<String>,
    pub totp: bool,
}

/// A second factor accepted.
pub struct SecondFactor {
    pub name: String,
    /// The recovery code used (its hash), to be struck off.
    pub recovery_code: Option<String>,
    /// D52: the stored secret and the same secret sealed with the current
    /// key, when it was sealed with an older one.
    pub reseal: Option<(String, String)>,
    /// D53: the key used (id) and its credential after the sign-in.
    pub key_used: Option<(String, serde_json::Value)>,
}

/// D53: a security key registration in progress.
pub struct KeyEnrollment {
    pub options: String,
    pub token: String,
}

/// D37: a TOTP enrollment in progress.
pub struct Enrollment {
    pub secret: Vec<u8>,
    pub token: String,
}

struct OidcState {
    config: OidcProvider,
    keys: Mutex<Option<(JwkSet, Instant)>>,
}

pub struct Authenticator {
    view: Arc<View>,
    sessions: KeyRing,
    session_ttl: i64,
    bootstrap_admin: String,
    oidc: Vec<OidcState>,
    http: reqwest::Client,
    /// sha256(api token) → (account, verified at): skips argon2 on every call
    verified_tokens: Mutex<HashMap<[u8; 32], (String, Instant)>>,
    /// D19 external level.
    level: Level,
    secret_box: SecretBox,
    /// D37/D39/D60: lockout, wrong second factors, used TOTP steps.
    limits: Arc<SharedLimits>,
    /// D39
    directories: Vec<Directory>,
    /// D39: hour of the last recorded use per (account, token id).
    token_uses: Mutex<HashMap<(String, String), i64>>,
    /// D60: hour of the last recorded use per session id.
    session_uses: Mutex<HashMap<String, i64>>,
}

const TOKEN_CACHE: Duration = Duration::from_secs(300);
const JWKS_TTL: Duration = Duration::from_secs(3600);

impl Authenticator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        view: Arc<View>,
        sessions: KeyRing,
        session_ttl: i64,
        bootstrap_admin: String,
        oidc: Vec<OidcProvider>,
        level: Level,
        secret_box: SecretBox,
        directories: Vec<Directory>,
        limits: Arc<SharedLimits>,
    ) -> Self {
        Self {
            view,
            sessions,
            session_ttl,
            bootstrap_admin,
            oidc: oidc
                .into_iter()
                .map(|config| OidcState {
                    config,
                    keys: Mutex::new(None),
                })
                .collect(),
            http: reqwest::Client::new(),
            verified_tokens: Mutex::new(HashMap::new()),
            level,
            secret_box,
            limits,
            directories,
            token_uses: Mutex::new(HashMap::new()),
            session_uses: Mutex::new(HashMap::new()),
        }
    }

    /// D39's `login_lockout_minutes`, in ms.
    pub fn lockout_window_ms(&self) -> i64 {
        (self.view.identity().lockout_minutes as i64).max(1) * 60_000
    }

    /// D39: external groups → regency groups (settings `group_mappings`).
    fn mapped(&self, external: &[String]) -> Vec<String> {
        self.view.identity().map_groups(external)
    }

    /// An account's own groups, plus (D53) those of its SCIM groups and of
    /// its identity provider's `external` groups, mapped.
    fn account_groups(
        &self,
        user: &regencylib::model::UserDoc,
        external: &[String],
    ) -> Vec<String> {
        let mut external = external.to_vec();
        external.extend(self.view.scim_group_names(user));
        let mut groups: std::collections::BTreeSet<String> = user.groups.iter().cloned().collect();
        groups.extend(self.mapped(&external));
        groups.into_iter().collect()
    }

    /// D53: groups of a principal of an identity provider (OIDC, LDAP);
    /// refused when SCIM deactivated its account.
    fn provider_groups(&self, name: &str, external: &[String]) -> Result<Vec<String>, Status> {
        match self.view.user(name).filter(|u| u.scim_managed()) {
            Some(user) if user.disabled => Err(Status::permission_denied(
                "account disabled by its identity provider",
            )),
            Some(user) => Ok(self.account_groups(&user, external)),
            None => Ok(self.mapped(external)),
        }
    }

    /// D39: the account name is locked after too many wrong passwords (on
    /// any replica, D60).
    fn locked(&self, username: &str) -> Result<(), Status> {
        let settings = self.view.identity();
        let left = self.limits.limits.lock().expect("limits").login_locked(
            username,
            chrono::Utc::now().timestamp_millis(),
            settings.lockout_failures,
            self.lockout_window_ms(),
        );
        match left {
            Some(left) => Err(Status::resource_exhausted(format!(
                "too many failed sign-ins: try again in {left} min"
            ))),
            None => Ok(()),
        }
    }

    fn failed(&self, username: &str) {
        self.limits.record(
            AuthEvent::LoginFailed {
                name: username.to_lowercase(),
            },
            self.lockout_window_ms(),
        );
    }

    fn succeeded(&self, username: &str) {
        self.limits.record(
            AuthEvent::LoginSucceeded {
                name: username.to_lowercase(),
            },
            self.lockout_window_ms(),
        );
    }

    pub(crate) fn local_caller(&self, name: &str, via: Via) -> Result<Caller, Status> {
        let user = self
            .view
            .user(name)
            .ok_or_else(|| Status::unauthenticated("unknown account"))?;
        if user.disabled {
            return Err(Status::permission_denied("account disabled"));
        }
        let kind = match user.account {
            AccountKind::User => PrincipalKind::User,
            AccountKind::ServiceAccount => PrincipalKind::ServiceAccount,
        };
        let pending = if via == Via::Session {
            user.pending_step(&self.view.identity(), chrono::Utc::now().timestamp())
        } else {
            None
        };
        let mut caller = Caller::new(
            Principal {
                kind,
                name: name.to_string(),
                actor: user.actor(),
                groups: self.account_groups(&user, &[]),
            },
            via,
        );
        caller.bootstrap =
            user.bootstrap && kind == PrincipalKind::User && name == self.bootstrap_admin;
        caller.pending = pending;
        Ok(caller)
    }

    /// D19 level 3: passwords only as break-glass for the bootstrap admin.
    pub fn password_login_allowed(&self, username: &str) -> bool {
        self.level < Level::Hardened || username == self.bootstrap_admin
    }

    /// Password login → session token, or a ticket for the second factor.
    pub async fn login(&self, username: &str, password: &str) -> Result<LoginOutcome, Status> {
        if !self.password_login_allowed(username) {
            return Err(Status::permission_denied(
                "password login is disabled at security level 3: use OIDC or an API token",
            ));
        }
        self.locked(username)?;
        // D39: users without a local account may be in a directory
        if self.view.user(username).is_none_or(|u| u.scim_managed()) && !self.directories.is_empty()
        {
            return match ldap::sign_in(&self.directories, username, password).await {
                ldap::Outcome::Accepted(user) => {
                    self.succeeded(username);
                    self.provider_groups(username, &[])?;
                    let session = self.directory_session(&user)?;
                    Ok(LoginOutcome::Session(session, None))
                }
                ldap::Outcome::Refused => {
                    self.failed(username);
                    warn!(user = username, "login refused");
                    Err(Status::unauthenticated("invalid username or password"))
                }
                ldap::Outcome::Unavailable => Err(Status::unavailable(
                    "the directory cannot be reached: try again later",
                )),
            };
        }
        if !self.check_password(username, password).await {
            self.failed(username);
            warn!(user = username, "login refused");
            return Err(Status::unauthenticated("invalid username or password"));
        }
        self.succeeded(username);
        if let Some(factor) = self.view.user(username).and_then(|u| u.mfa) {
            let now = chrono::Utc::now().timestamp();
            let challenge = self.key_challenge(username, &factor.keys);
            let ticket = self
                .sessions
                .sign(&TicketClaims {
                    sub: username.to_string(),
                    aud: MFA_AUDIENCE.to_string(),
                    exp: now + MFA_TICKET_SEC,
                    iat: now,
                    webauthn: challenge.as_ref().map(|(_, state)| state.clone()),
                })
                .map_err(|e| Status::internal(e.to_string()))?;
            info!(user = username, "password accepted, second factor required");
            return Ok(LoginOutcome::SecondFactor(MfaTicket {
                ticket,
                webauthn_options: challenge.map(|(options, _)| options),
                totp: factor.has_totp(),
            }));
        }
        let session = self.session(username)?;
        info!(user = username, "login");
        Ok(LoginOutcome::Session(session, self.pending_step(username)))
    }

    /// D39: what a local user signed in with a password must still do.
    pub fn pending_step(&self, username: &str) -> Option<PendingStep> {
        self.view
            .user(username)
            .and_then(|u| u.pending_step(&self.view.identity(), chrono::Utc::now().timestamp()))
    }

    /// D39: a session of a directory user (no local account): its groups
    /// travel in the token.
    fn directory_session(&self, user: &ldap::DirectoryUser) -> Result<NewSession, Status> {
        self.issue(
            &user.name,
            chrono::Utc::now().timestamp(),
            Some(user.directory.clone()),
            user.groups.clone(),
        )
    }

    /// D53: request options and challenge state for `name`'s keys; `None`
    /// without keys or WebAuthn settings (codes still work).
    fn key_challenge(
        &self,
        name: &str,
        keys: &[regencylib::model::SecurityKeyDoc],
    ) -> Option<(String, String)> {
        let credentials = webauthn::credentials(keys);
        if credentials.is_empty() {
            return None;
        }
        let rp = webauthn::relying_party(&self.view.identity())
            .inspect_err(|e| warn!(user = name, error = %e.message(), "security keys unusable"))
            .ok()?;
        let (options, state) = rp
            .start_securitykey_authentication(&credentials)
            .inspect_err(|e| warn!(user = name, error = %e, "no security key challenge"))
            .ok()?;
        Some((
            serde_json::to_string(&options).ok()?,
            serde_json::to_string(&state).ok()?,
        ))
    }

    /// D37: the account a `Login` ticket was issued to, and its D53
    /// security-key challenge state.
    pub fn ticket_account(&self, ticket: &str) -> Result<(String, Option<String>), Status> {
        self.sessions
            .verify::<TicketClaims>(ticket, MFA_AUDIENCE)
            .map(|claims| (claims.sub, claims.webauthn))
            .map_err(|_| Status::unauthenticated("sign-in expired, enter your password again"))
    }

    fn mfa_attempt_allowed(&self, name: &str) -> Result<(), Status> {
        if self
            .limits
            .limits
            .lock()
            .expect("limits")
            .mfa_locked(name, chrono::Utc::now().timestamp_millis())
        {
            return Err(Status::resource_exhausted(
                "too many wrong codes: wait a few minutes",
            ));
        }
        Ok(())
    }

    /// D53: check the assertion of one of `name`'s security keys against
    /// the ticket's challenge (`state`), answered once only.
    pub fn check_security_key(
        &self,
        name: &str,
        state: Option<&str>,
        assertion: &str,
    ) -> Result<SecondFactor, Status> {
        let window = self.lockout_window_ms();
        self.mfa_attempt_allowed(name)?;
        let refused = |reason: &str| {
            self.limits.record(
                AuthEvent::MfaFailed {
                    name: name.to_string(),
                },
                window,
            );
            warn!(user = name, reason, "security key refused");
            Status::unauthenticated("this security key was not accepted")
        };
        let state = state.ok_or_else(|| refused("no security key challenge in the ticket"))?;
        let challenge = webauthn::fingerprint(state);
        if self
            .limits
            .limits
            .lock()
            .expect("limits")
            .challenge_used(name, &challenge)
        {
            return Err(refused("challenge already answered"));
        }
        let user = self
            .view
            .user(name)
            .filter(|u| u.account == AccountKind::User && !u.disabled)
            .ok_or_else(|| refused("no such account"))?;
        let factor = user.mfa.ok_or_else(|| refused("no second factor"))?;
        let rp =
            webauthn::relying_party(&self.view.identity()).map_err(|e| refused(e.message()))?;
        let state = serde_json::from_str(state).map_err(|_| refused("unreadable challenge"))?;
        let assertion =
            serde_json::from_str(assertion).map_err(|_| refused("unreadable assertion"))?;
        let result = rp
            .finish_securitykey_authentication(&assertion, &state)
            .map_err(|e| refused(&e.to_string()))?;
        self.limits.record(
            AuthEvent::ChallengeUsed {
                name: name.to_string(),
                challenge,
            },
            window,
        );
        let mut key_used = None;
        for mut credential in webauthn::credentials(&factor.keys) {
            if credential.update_credential(&result).is_some() {
                key_used = serde_json::to_value(&credential)
                    .ok()
                    .map(|value| (webauthn::credential_id(&credential), value));
            }
        }
        if key_used.is_none() {
            return Err(refused("the key was removed meanwhile"));
        }
        self.limits.record(
            AuthEvent::MfaSucceeded {
                name: name.to_string(),
            },
            window,
        );
        Ok(SecondFactor {
            name: name.to_string(),
            recovery_code: None,
            reseal: None,
            key_used,
        })
    }

    /// D53: creation options for a new key of `name` (its keys excluded)
    /// and the signed registration state.
    pub fn begin_key_enrollment(
        &self,
        name: &str,
        keys: &[regencylib::model::SecurityKeyDoc],
    ) -> Result<KeyEnrollment, Status> {
        let rp = webauthn::relying_party(&self.view.identity())?;
        let exclude: Vec<_> = webauthn::credentials(keys)
            .iter()
            .map(|key| key.cred_id().clone())
            .collect();
        let (options, state) = rp
            .start_securitykey_registration(
                webauthn::user_handle(name),
                name,
                name,
                (!exclude.is_empty()).then_some(exclude),
                None,
                None,
            )
            .map_err(|e| Status::internal(e.to_string()))?;
        let now = chrono::Utc::now().timestamp();
        let token = self
            .sessions
            .sign(&KeyEnrollClaims {
                sub: name.to_string(),
                aud: KEY_ENROLL_AUDIENCE.to_string(),
                exp: now + MFA_ENROLL_SEC,
                iat: now,
                state: serde_json::to_string(&state)
                    .map_err(|e| Status::internal(e.to_string()))?,
            })
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(KeyEnrollment {
            options: serde_json::to_string(&options)
                .map_err(|e| Status::internal(e.to_string()))?,
            token,
        })
    }

    /// D53: the new key (id, credential) once the browser's answer matches
    /// the registration started for `name`.
    pub fn confirm_key_enrollment(
        &self,
        name: &str,
        token: &str,
        credential: &str,
    ) -> Result<(String, serde_json::Value), Status> {
        let expired = || Status::failed_precondition("registration expired: start again");
        let claims = self
            .sessions
            .verify::<KeyEnrollClaims>(token, KEY_ENROLL_AUDIENCE)
            .ok()
            .filter(|claims| claims.sub == name)
            .ok_or_else(expired)?;
        let state = serde_json::from_str(&claims.state).map_err(|_| expired())?;
        let credential = serde_json::from_str(credential)
            .map_err(|e| Status::invalid_argument(format!("unreadable credential: {e}")))?;
        let rp = webauthn::relying_party(&self.view.identity())?;
        let key = rp
            .finish_securitykey_registration(&credential, &state)
            .map_err(|e| Status::invalid_argument(format!("security key refused: {e}")))?;
        let value = serde_json::to_value(&key).map_err(|e| Status::internal(e.to_string()))?;
        Ok((webauthn::credential_id(&key), value))
    }

    /// D37: check a TOTP code or a recovery code of `name` (an enabled local
    /// user with a second factor), with a per-account attempt limit.
    pub fn check_second_factor(&self, name: &str, code: &str) -> Result<SecondFactor, Status> {
        let window = self.lockout_window_ms();
        self.mfa_attempt_allowed(name)?;
        let refused = |reason: &str| {
            self.limits.record(
                AuthEvent::MfaFailed {
                    name: name.to_string(),
                },
                window,
            );
            warn!(user = name, reason, "second factor refused");
            Status::unauthenticated("wrong code")
        };
        let user = self
            .view
            .user(name)
            .filter(|u| u.account == AccountKind::User && !u.disabled)
            .ok_or_else(|| refused("no such account"))?;
        let factor = user
            .mfa
            .as_ref()
            .ok_or_else(|| refused("no second factor"))?;
        let mut reseal = None;
        let recovery_code = if mfa::looks_like_totp(code) {
            if !factor.has_totp() {
                return Err(refused("no authenticator app"));
            }
            let secret = self
                .secret_box
                .open(&factor.totp_secret)
                .ok_or_else(|| refused("TOTP secret unreadable (api.mfa_seal_key changed?)"))?;
            let step = mfa::matching_step(&secret, code, chrono::Utc::now().timestamp())
                .ok_or_else(|| refused("wrong TOTP code"))?;
            let replayed = self
                .limits
                .limits
                .lock()
                .expect("limits")
                .totp_replayed(name, step);
            if replayed {
                return Err(refused("TOTP code already used"));
            }
            self.limits.record(
                AuthEvent::TotpUsed {
                    name: name.to_string(),
                    step,
                },
                window,
            );
            if self.secret_box.needs_reseal(&factor.totp_secret) {
                reseal = Some((factor.totp_secret.clone(), self.secret_box.seal(&secret)));
            }
            None
        } else {
            let hash = mfa::recovery_hash(code);
            if !factor.recovery_codes.contains(&hash) {
                return Err(refused("unknown recovery code"));
            }
            Some(hash)
        };
        self.limits.record(
            AuthEvent::MfaSucceeded {
                name: name.to_string(),
            },
            window,
        );
        Ok(SecondFactor {
            name: name.to_string(),
            recovery_code,
            reseal,
            key_used: None,
        })
    }

    /// D37: a new TOTP secret for `name`, carried sealed in a short-lived
    /// token until a first code confirms it.
    pub fn begin_enrollment(&self, name: &str) -> Result<Enrollment, Status> {
        let secret = mfa::new_secret();
        let now = chrono::Utc::now().timestamp();
        let token = self
            .sessions
            .sign(&EnrollClaims {
                sub: name.to_string(),
                aud: MFA_ENROLL_AUDIENCE.to_string(),
                exp: now + MFA_ENROLL_SEC,
                iat: now,
                secret: self.secret_box.seal(&secret),
            })
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Enrollment { secret, token })
    }

    /// D37: the sealed secret of an enrollment of `name` once `code` matches
    /// it.
    pub fn confirm_enrollment(
        &self,
        name: &str,
        token: &str,
        code: &str,
    ) -> Result<String, Status> {
        let claims = self
            .sessions
            .verify::<EnrollClaims>(token, MFA_ENROLL_AUDIENCE)
            .ok()
            .filter(|claims| claims.sub == name)
            .ok_or_else(|| Status::failed_precondition("enrollment expired: start again"))?;
        let secret = self
            .secret_box
            .open(&claims.secret)
            .ok_or_else(|| Status::failed_precondition("enrollment expired: start again"))?;
        let step =
            mfa::matching_step(&secret, code, chrono::Utc::now().timestamp()).ok_or_else(|| {
                Status::invalid_argument("wrong code: check the clock of your device")
            })?;
        self.limits.record(
            AuthEvent::TotpUsed {
                name: name.to_string(),
                step,
            },
            self.lockout_window_ms(),
        );
        Ok(claims.secret)
    }

    /// The password of an enabled local user, at the hashing cost whatever
    /// the account (no user enumeration by timing).
    pub async fn check_password(&self, username: &str, password: &str) -> bool {
        let user = self.view.user(username);
        let hash = user
            .as_ref()
            .filter(|u| u.account == AccountKind::User && !u.disabled)
            .and_then(|u| u.password_hash.clone());
        let password = password.to_string();
        // always pay the hashing cost (no user enumeration by timing)
        tokio::task::spawn_blocking(move || match hash {
            Some(hash) => verify_secret(&password, &hash),
            None => {
                let _ = hash_secret(&password);
                false
            }
        })
        .await
        .unwrap_or(false)
    }

    /// A new session token of `username`, issued now.
    pub fn session(&self, username: &str) -> Result<NewSession, Status> {
        self.session_at(username, chrono::Utc::now().timestamp())
    }

    /// A session token issued at `now` (D36: not before the account's
    /// `sessions_after`, or it would be refused at once).
    pub fn session_at(&self, username: &str, now: i64) -> Result<NewSession, Status> {
        self.issue(username, now, None, Vec::new())
    }

    fn issue(
        &self,
        username: &str,
        now: i64,
        dir: Option<String>,
        groups: Vec<String>,
    ) -> Result<NewSession, Status> {
        let exp = now + self.session_ttl;
        let id = random_hex(8);
        let csrf = random_hex(16);
        let token = self
            .sessions
            .sign(&SessionClaims {
                sub: username.to_string(),
                aud: SESSION_AUDIENCE.to_string(),
                exp,
                iat: now,
                dir,
                groups,
                sid: Some(id.clone()),
                csrf: Some(csrf.clone()),
            })
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(NewSession {
            token,
            expires_at: exp,
            id,
            csrf,
            issued_at: now,
        })
    }

    /// Authenticate the `authorization: Bearer …` metadata.
    pub async fn authenticate(
        &self,
        metadata: &tonic::metadata::MetadataMap,
    ) -> Result<Caller, Status> {
        let header = metadata.get("authorization").and_then(|v| v.to_str().ok());
        // D60: the web client's session travels in an HttpOnly cookie, and
        // each of its requests carries the session's CSRF value
        if header.is_none()
            && let Some(token) = session_cookie(metadata)
        {
            let claims = self
                .sessions
                .verify::<SessionClaims>(&token, SESSION_AUDIENCE)
                .map_err(|_| Status::unauthenticated("session ended, log in again"))?;
            let csrf = metadata.get(CSRF_HEADER).and_then(|v| v.to_str().ok());
            if claims.csrf.is_none() || csrf != claims.csrf.as_deref() {
                return Err(Status::unauthenticated(
                    "a session cookie needs its x-regency-csrf header",
                ));
            }
            return self.session_caller(claims);
        }
        // D19 level 0: callers without credentials act as the bootstrap admin
        let Some(header) = header else {
            if self.level == Level::Open {
                let mut caller =
                    Caller::new(Principal::user(&self.bootstrap_admin, &[]), Via::Anonymous);
                caller.bootstrap = true;
                return Ok(caller);
            }
            return Err(Status::unauthenticated("missing authorization metadata"));
        };
        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
            .ok_or_else(|| Status::unauthenticated("expected a Bearer token"))?
            .trim();
        if let Some(rest) = token.strip_prefix("rgt_") {
            return self.api_token(token, rest).await;
        }
        if let Ok(claims) = self
            .sessions
            .verify::<SessionClaims>(token, SESSION_AUDIENCE)
        {
            return self.session_caller(claims);
        }
        self.oidc_token(token).await
    }

    fn session_caller(&self, claims: SessionClaims) -> Result<Caller, Status> {
        let ended = || Status::unauthenticated("session ended, log in again");
        let principal_display = Principal::user(&claims.sub, &[]).display();
        // D60: ended from the Profile's session list, on any replica
        if let Some(sid) = &claims.sid
            && self.view.session_revoked(&principal_display, sid)
        {
            return Err(ended());
        }
        let mut caller = if claims.dir.is_some() {
            // D39: a directory user; a local account created since wins
            // (D53: SCIM accounts are the directory's own)
            if self
                .view
                .user(&claims.sub)
                .is_some_and(|u| !u.scim_managed())
            {
                return Err(ended());
            }
            Caller::new(
                Principal {
                    kind: PrincipalKind::User,
                    name: claims.sub.clone(),
                    groups: self.provider_groups(&claims.sub, &claims.groups)?,
                    actor: ActorKind::Human,
                },
                Via::Session,
            )
        } else {
            // D36: sessions issued before a password change or a sign-out
            if self
                .view
                .user(&claims.sub)
                .and_then(|u| u.sessions_after)
                .is_some_and(|after| claims.iat < after)
            {
                return Err(ended());
            }
            self.local_caller(&claims.sub, Via::Session)?
        };
        if let Some(sid) = claims.sid {
            let now = chrono::Utc::now().timestamp();
            let hour = now - now % 3600;
            let mut uses = self.session_uses.lock().expect("session uses");
            if uses.get(&sid).is_none_or(|last| *last < hour) {
                uses.insert(sid.clone(), hour);
                caller.session_use = Some((principal_display, sid.clone(), hour));
            }
            caller.session = Some(sid);
        }
        Ok(caller)
    }

    /// `rgt_<account>.<token id>.<secret>`
    async fn api_token(&self, token: &str, rest: &str) -> Result<Caller, Status> {
        let mut parts = rest.rsplitn(3, '.');
        let (Some(secret), Some(token_id), Some(account)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(Status::unauthenticated("malformed API token"));
        };
        let user = self
            .view
            .user(account)
            .ok_or_else(|| Status::unauthenticated("invalid API token"))?;
        // a revoked token (removed from its account) fails at once, cached or not
        let stored = user
            .tokens
            .iter()
            .find(|t| t.token_id == token_id)
            .cloned()
            .ok_or_else(|| Status::unauthenticated("invalid API token"))?;
        let now = chrono::Utc::now().timestamp();
        // D39
        if stored.expired(now) {
            return Err(Status::unauthenticated("API token expired"));
        }
        let hash = stored.hash.clone();
        let accepted = |caller: Result<Caller, Status>| {
            caller.map(|mut caller| {
                caller.scope = stored.scope;
                let hour = now - now % 3600;
                let mut uses = self.token_uses.lock().expect("token uses");
                let key = (account.to_string(), token_id.to_string());
                if stored.last_used.is_none_or(|last| last < hour)
                    && uses.get(&key).is_none_or(|last| *last < hour)
                {
                    uses.insert(key, hour);
                    caller.token_use = Some((account.to_string(), token_id.to_string(), hour));
                }
                caller
            })
        };
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if let Some((cached, at)) = self
            .verified_tokens
            .lock()
            .expect("tokens")
            .get(&digest)
            .cloned()
            && at.elapsed() < TOKEN_CACHE
            && cached == account
        {
            return accepted(self.local_caller(account, Via::ApiToken));
        }
        let secret = secret.to_string();
        let ok = tokio::task::spawn_blocking(move || verify_secret(&secret, &hash))
            .await
            .unwrap_or(false);
        if !ok {
            return Err(Status::unauthenticated("invalid API token"));
        }
        self.verified_tokens
            .lock()
            .expect("tokens")
            .insert(digest, (account.to_string(), Instant::now()));
        accepted(self.local_caller(account, Via::ApiToken))
    }

    async fn jwks(&self, provider: &OidcState, refresh: bool) -> Result<JwkSet, Status> {
        if !refresh
            && let Some((keys, at)) = provider.keys.lock().expect("jwks").as_ref()
            && at.elapsed() < JWKS_TTL
        {
            return Ok(keys.clone());
        }
        let fetch = async {
            let discovery: serde_json::Value = self
                .http
                .get(format!(
                    "{}/.well-known/openid-configuration",
                    provider.config.issuer.trim_end_matches('/')
                ))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let uri = discovery["jwks_uri"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            self.http
                .get(uri)
                .send()
                .await?
                .error_for_status()?
                .json::<JwkSet>()
                .await
        };
        let keys = fetch.await.map_err(|e| {
            warn!(issuer = %provider.config.issuer, error = %e, "cannot fetch OIDC keys");
            Status::unavailable("identity provider unreachable")
        })?;
        *provider.keys.lock().expect("jwks") = Some((keys.clone(), Instant::now()));
        Ok(keys)
    }

    async fn oidc_token(&self, token: &str) -> Result<Caller, Status> {
        let invalid = || Status::unauthenticated("invalid token");
        let header = decode_header(token).map_err(|_| invalid())?;
        // issuer from the (not yet verified) payload, to pick the provider
        let payload = token.split('.').nth(1).ok_or_else(invalid)?;
        let claims: serde_json::Value =
            base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, payload)
                .ok()
                .and_then(|raw| serde_json::from_slice(&raw).ok())
                .ok_or_else(invalid)?;
        let issuer = claims["iss"].as_str().ok_or_else(invalid)?;
        let provider = self
            .oidc
            .iter()
            .find(|p| p.config.issuer.trim_end_matches('/') == issuer.trim_end_matches('/'))
            .ok_or_else(invalid)?;
        let kid = header.kid.clone().ok_or_else(invalid)?;
        let mut keys = self.jwks(provider, false).await?;
        if keys.find(&kid).is_none() {
            keys = self.jwks(provider, true).await?;
        }
        let jwk = keys.find(&kid).ok_or_else(invalid)?;
        let key = DecodingKey::from_jwk(jwk).map_err(|_| invalid())?;
        let mut validation = Validation::new(header.alg);
        validation.set_audience(&[&provider.config.audience]);
        validation.set_issuer(&[issuer]);
        let data = decode::<serde_json::Value>(token, &key, &validation).map_err(|e| {
            warn!(issuer, error = %e, "OIDC token refused");
            invalid()
        })?;
        let name = data.claims[&provider.config.username_claim]
            .as_str()
            .or_else(|| data.claims["sub"].as_str())
            .ok_or_else(invalid)?
            .to_string();
        let groups: Vec<String> = data.claims[&provider.config.groups_claim]
            .as_array()
            .map(|g| {
                g.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let groups = self.provider_groups(&name, &groups)?;
        Ok(Caller::new(
            Principal {
                kind: PrincipalKind::User,
                name,
                groups,
                actor: ActorKind::Human,
            },
            Via::Oidc,
        ))
    }
}

/// D60: the session cookie of a request, if any.
pub fn session_cookie(metadata: &tonic::metadata::MetadataMap) -> Option<String> {
    metadata
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_string())
        .filter(|value| !value.is_empty())
}

/// D60: the `set-cookie` value carrying a session (`max_age` 0 clears it).
pub fn session_cookie_header(token: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{}",
        max_age.max(0),
        if secure { "; Secure" } else { "" }
    )
}

fn random_hex(bytes: usize) -> String {
    use rand::Rng;
    let mut buffer = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    buffer.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod cookie_tests {
    use super::*;

    #[test]
    fn the_session_cookie_is_found_among_others_and_set_http_only() {
        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert(
            "cookie",
            "theme=dark; regency_session=abc.def; x=1".parse().unwrap(),
        );
        assert_eq!(session_cookie(&metadata).as_deref(), Some("abc.def"));
        let mut empty = tonic::metadata::MetadataMap::new();
        empty.insert("cookie", "regency_session=".parse().unwrap());
        assert_eq!(session_cookie(&empty), None);
        assert_eq!(
            session_cookie_header("t", 60, true),
            "regency_session=t; Path=/; Max-Age=60; HttpOnly; SameSite=Strict; Secure"
        );
        assert!(!session_cookie_header("", 0, false).contains("Secure"));
    }
}
