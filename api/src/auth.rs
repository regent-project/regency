//! Authentication (D12): session tokens (issued by Login, signed with the
//! shared key), API tokens of local accounts (`rgt_…`, argon2id hashes in
//! CouchDB), and OIDC tokens of configured providers (JWKS). D39: LDAP
//! directories for users without a local account, sign-in lockout, sign-ins
//! that may only finish setting their account up, token expiry and scope,
//! external groups mapped to regency groups.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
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
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Session => "session",
            Via::ApiToken => "api_token",
            Via::Oidc => "oidc",
            Via::Anonymous => "anonymous",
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
}

/// D37: a password checked, the second factor still to come.
const MFA_AUDIENCE: &str = "regency-mfa";
const MFA_TICKET_SEC: i64 = 300;
/// D37: a TOTP secret shown to its user, not yet confirmed.
const MFA_ENROLL_AUDIENCE: &str = "regency-mfa-enroll";
const MFA_ENROLL_SEC: i64 = 600;
/// D37: wrong second factors allowed per account and replica in
/// [`MFA_WINDOW`].
const MFA_ATTEMPTS: u32 = 5;
const MFA_WINDOW: Duration = Duration::from_secs(300);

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
    /// Token, expiry, what the account must still do (D39).
    Session(String, i64, Option<PendingStep>),
    /// D37: a ticket for `LoginMfa`.
    SecondFactor(String),
}

/// A second factor accepted.
pub struct SecondFactor {
    pub name: String,
    /// The recovery code used (its hash), to be struck off.
    pub recovery_code: Option<String>,
    /// D52: the stored secret and the same secret sealed with the current
    /// key, when it was sealed with an older one.
    pub reseal: Option<(String, String)>,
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
    /// D37: wrong second factors (count, first at) per account.
    mfa_failures: Mutex<HashMap<String, (u32, Instant)>>,
    /// D37: last TOTP step accepted per account (no replay on this replica).
    totp_used: Mutex<HashMap<String, i64>>,
    /// D39
    directories: Vec<Directory>,
    /// D39: wrong passwords (count, first at) per account name.
    login_failures: Mutex<HashMap<String, (u64, Instant)>>,
    /// D39: hour of the last recorded use per (account, token id).
    token_uses: Mutex<HashMap<(String, String), i64>>,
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
            mfa_failures: Mutex::new(HashMap::new()),
            totp_used: Mutex::new(HashMap::new()),
            directories,
            login_failures: Mutex::new(HashMap::new()),
            token_uses: Mutex::new(HashMap::new()),
        }
    }

    /// D39: external groups → regency groups (settings `group_mappings`).
    fn mapped(&self, external: &[String]) -> Vec<String> {
        self.view.identity().map_groups(external)
    }

    /// D39: the account name is locked after too many wrong passwords on
    /// this replica.
    fn locked(&self, username: &str) -> Result<(), Status> {
        let settings = self.view.identity();
        if settings.lockout_failures == 0 {
            return Ok(());
        }
        let window = Duration::from_secs(settings.lockout_minutes * 60);
        let mut failures = self.login_failures.lock().expect("login failures");
        let key = username.to_lowercase();
        match failures.get(&key).copied() {
            Some((_, since)) if since.elapsed() >= window => {
                failures.remove(&key);
                Ok(())
            }
            Some((count, since)) if count >= settings.lockout_failures => {
                let left = window
                    .saturating_sub(since.elapsed())
                    .as_secs()
                    .div_ceil(60);
                Err(Status::resource_exhausted(format!(
                    "too many failed sign-ins: try again in {left} min"
                )))
            }
            _ => Ok(()),
        }
    }

    fn failed(&self, username: &str) {
        let mut failures = self.login_failures.lock().expect("login failures");
        let entry = failures
            .entry(username.to_lowercase())
            .or_insert((0, Instant::now()));
        entry.0 += 1;
    }

    fn local_caller(&self, name: &str, via: Via) -> Result<Caller, Status> {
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
                groups: user.groups.into_iter().collect(),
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
        if self.view.user(username).is_none() && !self.directories.is_empty() {
            return match ldap::sign_in(&self.directories, username, password).await {
                ldap::Outcome::Accepted(user) => {
                    self.login_failures
                        .lock()
                        .expect("login failures")
                        .remove(&username.to_lowercase());
                    let (token, expires_at) = self.directory_session(&user)?;
                    Ok(LoginOutcome::Session(token, expires_at, None))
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
        self.login_failures
            .lock()
            .expect("login failures")
            .remove(&username.to_lowercase());
        if self.view.user(username).is_some_and(|u| u.mfa.is_some()) {
            let now = chrono::Utc::now().timestamp();
            let ticket = self
                .sessions
                .sign(&SessionClaims {
                    sub: username.to_string(),
                    aud: MFA_AUDIENCE.to_string(),
                    exp: now + MFA_TICKET_SEC,
                    iat: now,
                    dir: None,
                    groups: Vec::new(),
                })
                .map_err(|e| Status::internal(e.to_string()))?;
            info!(user = username, "password accepted, second factor required");
            return Ok(LoginOutcome::SecondFactor(ticket));
        }
        let (token, expires_at) = self.session(username)?;
        info!(user = username, "login");
        Ok(LoginOutcome::Session(
            token,
            expires_at,
            self.pending_step(username),
        ))
    }

    /// D39: what a local user signed in with a password must still do.
    pub fn pending_step(&self, username: &str) -> Option<PendingStep> {
        self.view
            .user(username)
            .and_then(|u| u.pending_step(&self.view.identity(), chrono::Utc::now().timestamp()))
    }

    /// D39: a session of a directory user (no local account): its groups
    /// travel in the token.
    fn directory_session(&self, user: &ldap::DirectoryUser) -> Result<(String, i64), Status> {
        let now = chrono::Utc::now().timestamp();
        let exp = now + self.session_ttl;
        let token = self
            .sessions
            .sign(&SessionClaims {
                sub: user.name.clone(),
                aud: SESSION_AUDIENCE.to_string(),
                exp,
                iat: now,
                dir: Some(user.directory.clone()),
                groups: user.groups.clone(),
            })
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok((token, exp))
    }

    /// D37: the account a `Login` ticket was issued to.
    pub fn ticket_account(&self, ticket: &str) -> Result<String, Status> {
        self.sessions
            .verify::<SessionClaims>(ticket, MFA_AUDIENCE)
            .map(|claims| claims.sub)
            .map_err(|_| Status::unauthenticated("sign-in expired, enter your password again"))
    }

    /// D37: check a TOTP code or a recovery code of `name` (an enabled local
    /// user with a second factor), with a per-account attempt limit.
    pub fn check_second_factor(&self, name: &str, code: &str) -> Result<SecondFactor, Status> {
        {
            let mut failures = self.mfa_failures.lock().expect("mfa failures");
            if let Some((count, since)) = failures.get(name).copied() {
                if since.elapsed() >= MFA_WINDOW {
                    failures.remove(name);
                } else if count >= MFA_ATTEMPTS {
                    return Err(Status::resource_exhausted(
                        "too many wrong codes: wait a few minutes",
                    ));
                }
            }
        }
        let refused = |reason: &str| {
            let mut failures = self.mfa_failures.lock().expect("mfa failures");
            let entry = failures
                .entry(name.to_string())
                .or_insert((0, Instant::now()));
            entry.0 += 1;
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
            let secret = self
                .secret_box
                .open(&factor.totp_secret)
                .ok_or_else(|| refused("TOTP secret unreadable (api.mfa_seal_key changed?)"))?;
            let step = mfa::matching_step(&secret, code, chrono::Utc::now().timestamp())
                .ok_or_else(|| refused("wrong TOTP code"))?;
            let mut used = self.totp_used.lock().expect("totp used");
            if used.get(name).is_some_and(|last| step <= *last) {
                drop(used);
                return Err(refused("TOTP code already used"));
            }
            used.insert(name.to_string(), step);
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
        self.mfa_failures.lock().expect("mfa failures").remove(name);
        Ok(SecondFactor {
            name: name.to_string(),
            recovery_code,
            reseal,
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
        self.totp_used
            .lock()
            .expect("totp used")
            .insert(name.to_string(), step);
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
    pub fn session(&self, username: &str) -> Result<(String, i64), Status> {
        self.session_at(username, chrono::Utc::now().timestamp())
    }

    /// A session token issued at `now` (D36: not before the account's
    /// `sessions_after`, or it would be refused at once).
    pub fn session_at(&self, username: &str, now: i64) -> Result<(String, i64), Status> {
        let exp = now + self.session_ttl;
        let token = self
            .sessions
            .sign(&SessionClaims {
                sub: username.to_string(),
                aud: SESSION_AUDIENCE.to_string(),
                exp,
                iat: now,
                dir: None,
                groups: Vec::new(),
            })
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok((token, exp))
    }

    /// Authenticate the `authorization: Bearer …` metadata.
    pub async fn authenticate(
        &self,
        metadata: &tonic::metadata::MetadataMap,
    ) -> Result<Caller, Status> {
        let header = metadata.get("authorization").and_then(|v| v.to_str().ok());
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
            // D39: a directory user; a local account created since wins
            if claims.dir.is_some() {
                if self.view.user(&claims.sub).is_some() {
                    return Err(Status::unauthenticated("session ended, log in again"));
                }
                return Ok(Caller::new(
                    Principal {
                        kind: PrincipalKind::User,
                        name: claims.sub.clone(),
                        groups: self.mapped(&claims.groups),
                        actor: ActorKind::Human,
                    },
                    Via::Session,
                ));
            }
            // D36: sessions issued before a password change or a sign-out
            if self
                .view
                .user(&claims.sub)
                .and_then(|u| u.sessions_after)
                .is_some_and(|after| claims.iat < after)
            {
                return Err(Status::unauthenticated("session ended, log in again"));
            }
            return self.local_caller(&claims.sub, Via::Session);
        }
        self.oidc_token(token).await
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
        Ok(Caller::new(
            Principal {
                kind: PrincipalKind::User,
                name,
                groups: self.mapped(&groups),
                actor: ActorKind::Human,
            },
            Via::Oidc,
        ))
    }
}
