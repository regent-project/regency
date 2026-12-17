//! D62: the runner's secret providers = those of its local `[secrets]`
//! plus the providers declared centrally for its pool (settings
//! `secret_providers`), rebuilt whenever the declarations change. Tasks
//! take the pool current when they start.

use std::sync::{Arc, RwLock};

use regencylib::config::SecretsConfig;
use regencylib::couch::{Couch, Since};
use regencylib::model::{DB_SETTINGS, SETTINGS_DOC_ID, SettingsDoc};
use regencylib::secretproviders::{DeclaredProvider, ProviderKind, declared, for_pool};
use regent_sdk::secrets::{SecretProvider, SecretProvidersPool};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// The kinds this build of the runner can use (advertised, D25).
pub fn kinds() -> &'static str {
    match (cfg!(feature = "aws"), cfg!(feature = "gcp")) {
        (true, true) => "files,env,aws,gcp",
        (true, false) => "files,env,aws",
        (false, true) => "files,env,gcp",
        (false, false) => "files,env",
    }
}

#[derive(Clone)]
pub struct Providers {
    local: SecretsConfig,
    current: Arc<RwLock<SecretProvidersPool>>,
}

impl Providers {
    pub fn new(local: SecretsConfig, pool: SecretProvidersPool) -> Self {
        Self {
            local,
            current: Arc::new(RwLock::new(pool)),
        }
    }

    /// The pool to run a task with.
    pub fn get(&self) -> SecretProvidersPool {
        match self.current.read() {
            Ok(pool) => pool.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Follow the declarations of `pool` until `cancel`.
    pub fn spawn_follower(&self, couch: Couch, pool: String, cancel: CancellationToken) {
        let (sender, mut receiver) = watch::channel(None::<Vec<DeclaredProvider>>);
        let follow_cancel = cancel.clone();
        tokio::spawn(async move {
            regencylib::couch::follow(
                &couch,
                DB_SETTINGS,
                Since::Start,
                &follow_cancel,
                |change| {
                    if change.id != SETTINGS_DOC_ID {
                        return;
                    }
                    let settings = if change.deleted {
                        SettingsDoc::default()
                    } else {
                        match change.doc.map(serde_json::from_value::<SettingsDoc>) {
                            Some(Ok(settings)) => settings,
                            _ => {
                                warn!("unreadable settings document, secret providers unchanged");
                                return;
                            }
                        }
                    };
                    let mine = for_pool(&declared(&settings), &pool);
                    sender.send_if_modified(|current| {
                        let changed = current.as_ref() != Some(&mine);
                        *current = Some(mine);
                        changed
                    });
                },
                || {},
            )
            .await;
        });
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = receiver.changed() => if changed.is_err() { return },
                }
                let Some(list) = receiver.borrow_and_update().clone() else {
                    continue;
                };
                this.rebuild(&list).await;
            }
        });
    }

    async fn rebuild(&self, list: &[DeclaredProvider]) {
        let mut extra = Vec::new();
        for declared in list {
            if self.local.providers.iter().any(|p| p.name == declared.name) {
                warn!(provider = %declared.name, "a local provider of the same name wins over the declared one");
                continue;
            }
            match build(declared).await {
                Ok(provider) => extra.push(provider),
                Err(error) => {
                    warn!(provider = %declared.name, %error, "declared secret provider not usable")
                }
            }
        }
        let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
        match self.local.pool_with(extra) {
            Ok(pool) => {
                match self.current.write() {
                    Ok(mut current) => *current = pool,
                    Err(poisoned) => *poisoned.into_inner() = pool,
                }
                info!(declared = ?names, "secret providers");
            }
            Err(error) => warn!(%error, "secret providers unchanged"),
        }
    }
}

async fn build(declared: &DeclaredProvider) -> Result<SecretProvider, String> {
    match declared.kind {
        ProviderKind::Files => Ok(SecretProvider::files(&declared.name)),
        ProviderKind::Env => Ok(SecretProvider::env_var(&declared.name)),
        ProviderKind::Aws => aws(declared).await,
        ProviderKind::Gcp => gcp(declared).await,
    }
}

#[cfg(feature = "aws")]
async fn aws(declared: &DeclaredProvider) -> Result<SecretProvider, String> {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !declared.region.is_empty() {
        loader = loader.region(aws_config::Region::new(declared.region.clone()));
    }
    Ok(SecretProvider::aws_secretsmanager(
        &declared.name,
        loader.load().await,
    ))
}

#[cfg(not(feature = "aws"))]
async fn aws(_declared: &DeclaredProvider) -> Result<SecretProvider, String> {
    Err("this runner is built without AWS Secrets Manager (feature aws)".into())
}

#[cfg(feature = "gcp")]
async fn gcp(declared: &DeclaredProvider) -> Result<SecretProvider, String> {
    SecretProvider::gcp_secretmanager(&declared.name)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(not(feature = "gcp"))]
async fn gcp(_declared: &DeclaredProvider) -> Result<SecretProvider, String> {
    Err("this runner is built without Google Cloud Secret Manager (feature gcp)".into())
}
