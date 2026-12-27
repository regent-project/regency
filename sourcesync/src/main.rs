//! regency sourcesync (D11): stateless replicas sharing Git sources through
//! shard ownership (`sourcesync.lock.<count>.shard-N`). A shard leader polls
//! each of its Git sources at its interval (or on `source.refresh`), diffs the
//! repository against the catalog and publishes `catalog.upsert` /
//! `catalog.delete` commands (recorder writes them). D50: with the source's
//! `sync` on, also its `schedules/` and `policies/` (`schedule.*`,
//! `policy.*`), followed in their databases to diff them. D58: it also
//! reads its `slurm` / `pbs` / `kubernetes` sources (`collect`) and
//! publishes the labels they give hosts (`catalog.labels`). D66: it reads
//! the scripts runbooks take from a Git source (`links`).

mod collect;
mod git;
mod inventory;
mod links;
mod parse;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use clap::Parser;
use regencylib::amqp::{Handled, Publisher, connect_retrying, consume};
use regencylib::config::resolve_secret;
use regencylib::couch::{Couch, Since, follow};
use regencylib::hashing::bucket;
use regencylib::messages::{CatalogLabels, Command, CommandBody};
use regencylib::model::{
    CatalogBody, CatalogItem, CollectorStatus, DB_CATALOG, DB_ORDERS, DB_POLICIES, DB_SETTINGS,
    DEFAULT_RUNBOOK_FILES_MAX_BYTES, PolicyDoc, SETTINGS_DOC_ID, Schedule, ScriptLink, SettingsDoc,
    SourceDef, SourceHeadDoc, SourceKind, files_bytes, runbook_files_doc_id,
};
use regencylib::services::sourcesync::Config;
use regencylib::shard::{self, ShardSpec, Watchdog};
use regencylib::telemetry::{Health, counter, shutdown_signal};
use regencylib::topology::{self, EX_COMMANDS};
use regent_sdk::secrets::SecretProvidersPool;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, error, info, info_span, warn};

const SERVICE: &str = "sourcesync";
/// Issuer of sourcesync's commands (recorder's D11 ownership rule).
const ISSUER: &str = "service:sourcesync";

#[derive(Parser)]
#[command(
    name = "regency-sourcesync",
    version,
    about = "regency Git source synchronization"
)]
struct Args {
    #[arg(short, long, default_value_t = regencylib::config::default_path(SERVICE))]
    config: String,
    /// Run under the Windows Service Control Manager (D22; set by the MSI's
    /// service registration).
    #[arg(long, hide = true)]
    windows_service: bool,
}

fn main() {
    let args = Args::parse();
    let windows_service = args.windows_service;
    regencylib::process::launch(
        "regency-sourcesync",
        windows_service,
        Box::new(move || {
            tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(async_main(args))
        }),
    );
}

async fn async_main(args: Args) -> i32 {
    let central = regencylib::central::startup::<Config>(
        SERVICE,
        env!("CARGO_PKG_VERSION"),
        &args.config,
        true,
        true,
        |config| &config.common,
        regencylib::services::sourcesync::external_checks,
    )
    .await;
    let (config, instance) = (central.config.clone(), central.instance.clone());
    if let Err(e) = run(config, instance, central).await {
        error!(error = %format!("{e:#}"), "sourcesync stopped");
        return 1;
    }
    regencylib::central::exit_code()
}

/// Catalog copy (`regency_catalog` `_changes`), and whether it is complete:
/// what is missing from a partial copy would be deleted.
#[derive(Default)]
struct Catalog(RwLock<HashMap<String, CatalogItem>>, AtomicBool);

impl Catalog {
    /// D66: the links to a source, and what is stored for them.
    fn links_to(
        &self,
        source_id: &str,
    ) -> (
        BTreeMap<String, links::Links>,
        BTreeMap<String, CatalogItem>,
    ) {
        let items = self.0.read().expect("catalog");
        let stored = items
            .values()
            .filter_map(|item| match &item.body {
                CatalogBody::RunbookFiles(files) if files.source_id == source_id => {
                    Some((files.runbook.clone(), item.clone()))
                }
                _ => None,
            })
            .collect();
        (links::wanted(items.values(), source_id), stored)
    }

    /// Changes when a runbook's link to the source does: it is then read at
    /// once.
    fn links_mark(&self, source_id: &str) -> String {
        let items = self.0.read().expect("catalog");
        let wanted: BTreeMap<String, Vec<ScriptLink>> = links::wanted(items.values(), source_id)
            .into_iter()
            .map(|(runbook, links)| (runbook, links.into_iter().map(|(link, _)| link).collect()))
            .collect();
        serde_json::to_string(&wanted).unwrap_or_default()
    }

    fn git_sources(&self) -> Vec<SourceDef> {
        self.0
            .read()
            .expect("catalog")
            .values()
            .filter_map(|i| match &i.body {
                CatalogBody::Source(s) if s.kind == SourceKind::Git => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// D58: sources read from a workload manager.
    fn collecting_sources(&self) -> Vec<SourceDef> {
        self.0
            .read()
            .expect("catalog")
            .values()
            .filter_map(|i| match &i.body {
                CatalogBody::Source(s) if s.kind.collects() => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// D58: every defined host with the node name it asks for
    /// (`wlm_node`), and a source's stored last read.
    fn hosts_and_read_at(&self, source_id: &str) -> (Vec<(String, Option<String>)>, i64) {
        let items = self.0.read().expect("catalog");
        let mut hosts: std::collections::BTreeMap<String, Option<String>> = Default::default();
        let mut read_at = 0;
        for item in items.values() {
            match &item.body {
                CatalogBody::Hostdef(d) => {
                    let node = d.labels.get(regencylib::wlm::NODE_LABEL).cloned();
                    let entry = hosts.entry(d.host_id.clone()).or_default();
                    if entry.is_none() {
                        *entry = node;
                    }
                }
                CatalogBody::CollectorStatus(s) if s.source_id == source_id => read_at = s.read_at,
                _ => {}
            }
        }
        (hosts.into_iter().collect(), read_at)
    }

    /// Assignments of every other source (D29 ambiguity check).
    fn assignments_except(&self, source_id: &str) -> Vec<regencylib::model::AssignmentDef> {
        self.0
            .read()
            .expect("catalog")
            .values()
            .filter_map(|i| match &i.body {
                CatalogBody::Assignment(d) if d.source_id != source_id => Some(d.clone()),
                _ => None,
            })
            .collect()
    }

    fn items_of(&self, source_id: &str) -> HashMap<String, CatalogItem> {
        self.0
            .read()
            .expect("catalog")
            .iter()
            .filter(|(_, i)| {
                i.source_id() == source_id
                    && !matches!(
                        i.body,
                        CatalogBody::Source(_)
                            | CatalogBody::SourceRevision(_)
                            | CatalogBody::Labels(_)
                            | CatalogBody::CollectorStatus(_)
                            | CatalogBody::RunbookFiles(_)
                    )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// D50: schedules and policies (`regency_schedules`, `regency_policies`),
/// by id.
#[derive(Default)]
struct Owned {
    schedules: RwLock<HashMap<String, Schedule>>,
    policies: RwLock<HashMap<String, PolicyDoc>>,
}

/// One command per schedule / policy changed, added or gone.
#[derive(Default)]
struct OwnedPlan {
    commands: Vec<CommandBody>,
    deletes: Vec<CommandBody>,
}

impl Owned {
    /// What the source's files ask for, against what is stored; problems
    /// go to `errors` (then nothing is deleted, as for catalog items).
    fn plan(
        &self,
        source: &SourceDef,
        schedules: Vec<Schedule>,
        policies: Vec<PolicyDoc>,
        errors: &mut Vec<String>,
    ) -> OwnedPlan {
        let mine = Some(source.source_id.clone());
        let mut plan = OwnedPlan::default();
        let mut schedules = schedules;
        if !source.sync.schedules {
            if !schedules.is_empty() {
                warn!(
                    files = schedules.len(),
                    "schedules/ ignored: not turned on for this source"
                );
            }
            schedules.clear();
        } else if let Some(author) = &source.sync.run_as {
            for schedule in &mut schedules {
                schedule.author = author.clone();
                schedule.author_groups = source.sync.run_as_groups.clone();
            }
        } else {
            errors.push("schedules/: the source has no run_as (save it again)".to_string());
            schedules.clear();
        }
        let mut policies = policies;
        if !source.sync.policies {
            if !policies.is_empty() {
                warn!(
                    files = policies.len(),
                    "policies/ ignored: not turned on for this source"
                );
            }
            policies.clear();
        }
        {
            let stored = self.schedules.read().expect("schedules");
            let mut wanted = HashSet::new();
            for schedule in schedules {
                match stored.get(&schedule.schedule_id) {
                    Some(old) if old.source != mine => errors.push(format!(
                        "schedules/: {} already exists outside this source",
                        schedule.schedule_id
                    )),
                    old => {
                        wanted.insert(schedule.schedule_id.clone());
                        if old.is_none_or(|old| {
                            serde_json::to_value(old).ok() != serde_json::to_value(&schedule).ok()
                        }) {
                            plan.commands.push(CommandBody::ScheduleUpsert(schedule));
                        }
                    }
                }
            }
            for (id, old) in stored.iter() {
                if old.source == mine && !wanted.contains(id) {
                    plan.deletes.push(CommandBody::ScheduleDelete {
                        schedule_id: id.clone(),
                    });
                }
            }
        }
        let stored = self.policies.read().expect("policies");
        let mut wanted = HashSet::new();
        for policy in policies {
            match stored.get(&policy.policy_id) {
                Some(old) if old.source != mine => errors.push(format!(
                    "policies/: {} already exists outside this source",
                    policy.policy_id
                )),
                old => {
                    wanted.insert(policy.policy_id.clone());
                    if old.is_none_or(|old| {
                        serde_json::to_value(old).ok() != serde_json::to_value(&policy).ok()
                    }) {
                        plan.commands.push(CommandBody::PolicyUpsert(policy));
                    }
                }
            }
        }
        for (id, old) in stored.iter() {
            if old.source == mine && !wanted.contains(id) {
                plan.deletes.push(CommandBody::PolicyDelete {
                    policy_id: id.clone(),
                });
            }
        }
        plan
    }
}

struct Syncer {
    couch: Couch,
    catalog: Arc<Catalog>,
    owned: Arc<Owned>,
    /// D19 external level: minimum security of Git sources.
    git_level: regencylib::security::Level,
    secrets: SecretProvidersPool,
    workdir: PathBuf,
    default_branch: String,
    syncs: prometheus::IntCounterVec,
}

impl Syncer {
    async fn send(
        &self,
        publisher: &Publisher,
        command_id: String,
        body: CommandBody,
    ) -> Result<(), String> {
        let command = Command::new(command_id, ISSUER, body);
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())
    }

    /// D66: the setting, read at each synchronization.
    async fn files_max_bytes(&self) -> u64 {
        match self
            .couch
            .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
            .await
        {
            Ok(Some(stored)) => stored.doc.runbook_files_max_bytes(),
            Ok(None) => DEFAULT_RUNBOOK_FILES_MAX_BYTES,
            Err(e) => {
                warn!(error = %e, "settings not read, default runbook_files_max_bytes used");
                DEFAULT_RUNBOOK_FILES_MAX_BYTES
            }
        }
    }

    /// Write what was read for each runbook linked to the source, and drop
    /// what no link asks for any more. Returns how many links failed.
    async fn write_links(
        &self,
        publisher: &Publisher,
        source_id: &str,
        reads: BTreeMap<String, Vec<(ScriptLink, links::Read)>>,
        stored: &BTreeMap<String, CatalogItem>,
        max_bytes: u64,
    ) -> Result<usize, String> {
        let mut failed = 0;
        for runbook in stored
            .keys()
            .filter(|runbook| !reads.contains_key(*runbook))
        {
            let doc_id = runbook_files_doc_id(source_id, runbook);
            self.send(
                publisher,
                format!("sync:{source_id}:{doc_id}:delete"),
                CommandBody::CatalogDelete {
                    doc_id,
                    source_id: source_id.to_string(),
                },
            )
            .await?;
        }
        for (runbook, reads) in reads {
            let before = stored.get(&runbook).and_then(|item| match &item.body {
                CatalogBody::RunbookFiles(files) => Some(files),
                _ => None,
            });
            let files = links::merge(before, source_id, &runbook, reads, max_bytes);
            for script in &files.scripts {
                if let Some(problem) = &script.error {
                    failed += 1;
                    warn!(runbook = %runbook, entrypoint = %script.link.entrypoint, problem, "linked script not read");
                }
            }
            if before == Some(&files) {
                continue;
            }
            let item = files.into_item();
            self.send(
                publisher,
                format!("sync:{source_id}:{}:{}", item.doc_id(), item.revision),
                CommandBody::CatalogUpsert(item),
            )
            .await?;
        }
        Ok(failed)
    }

    /// The source could not be read: links never read say so (the others
    /// keep their files).
    async fn links_unread(&self, publisher: &Publisher, source_id: &str) {
        let (wanted, stored) = self.catalog.links_to(source_id);
        for (runbook, links) in wanted {
            if stored.contains_key(&runbook) {
                continue;
            }
            let why =
                format!("source {source_id} could not be synchronized (see sourcesync's log)");
            let reads = links
                .into_iter()
                .map(|(link, _)| (link, Err(why.clone())))
                .collect();
            let item = links::merge(None, source_id, &runbook, reads, 0).into_item();
            let id = format!("sync:{source_id}:{}:unread", item.doc_id());
            if let Err(e) = self
                .send(publisher, id, CommandBody::CatalogUpsert(item))
                .await
            {
                warn!(error = %e, "linked script's error not published");
            }
        }
    }

    /// The outcome of a synchronization, shown on the Sources page.
    async fn publish_status(
        &self,
        publisher: &Publisher,
        source_id: &str,
        outcome: &Result<Vec<String>, String>,
    ) {
        let now = Utc::now().timestamp();
        let status = CollectorStatus {
            source_id: source_id.to_string(),
            read_at: match outcome {
                Ok(_) => now,
                Err(_) => self.catalog.hosts_and_read_at(source_id).1,
            },
            error: match outcome {
                Ok(problems) => problems_text(problems),
                Err(e) => Some(e.clone()),
            },
            ..CollectorStatus::default()
        };
        let command = CommandBody::CatalogLabels(CatalogLabels {
            status,
            changed: Vec::new(),
            removed: Vec::new(),
        });
        let id = format!("status:{source_id}:{now}");
        if let Err(e) = self.send(publisher, id, command).await {
            warn!(source_id = %source_id, error = %e, "synchronization status not published");
        }
    }

    /// The files' problems; an error when nothing could be read.
    async fn sync(&self, publisher: &Publisher, source: &SourceDef) -> Result<Vec<String>, String> {
        let repo = source.repo.clone().ok_or("git source without repo")?;
        regencylib::security::check_git_url(self.git_level, &repo)?;
        let branch = source
            .branch
            .clone()
            .unwrap_or_else(|| self.default_branch.clone());
        let path = source.path.clone().unwrap_or_default();
        let token = match &source.credentials {
            Some(reference) => Some(
                resolve_secret(&self.secrets, reference)
                    .await
                    .map_err(|e| e.to_string())?,
            ),
            None => None,
        };
        let dir = self.workdir.join(&source.source_id);
        let started = Instant::now();
        let (fetch_repo, fetch_branch) = (repo.clone(), branch.clone());
        let inventory = source.ansible_inventory.clone();
        let max_bytes = self.files_max_bytes().await;
        let (wanted_links, stored_links) = self.catalog.links_to(&source.source_id);
        let scripts: Vec<_> = wanted_links
            .values()
            .flatten()
            .map(|(_, script)| script.clone())
            .collect();
        let git::Fetched {
            sha,
            files,
            links: reads,
        } = tokio::task::spawn_blocking(move || {
            git::fetch(
                &fetch_repo,
                &fetch_branch,
                &path,
                inventory.as_deref(),
                &dir,
                token,
                &scripts,
                max_bytes,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        let (mut items, mut errors) = parse::parse(
            &source.source_id,
            &sha,
            &files,
            source.ansible_inventory.as_deref(),
        );
        let (schedules, policies, owned_errors) = parse::parse_owned(&source.source_id, &files);
        errors.extend(owned_errors);
        let owned_plan = self.owned.plan(source, schedules, policies, &mut errors);
        // D29: an assignment with the priority and name of another source's
        // cannot be ordered against it: refused until one of them changes
        let others = self.catalog.assignments_except(&source.source_id);
        items.retain(|item| {
            let CatalogBody::Assignment(def) = &item.body else {
                return true;
            };
            match regencylib::model::ambiguous_assignment(def, &others) {
                Some(other) => {
                    errors.push(format!(
                        "assignments/{}: {}",
                        def.name,
                        regencylib::model::ambiguity_message(def, other)
                    ));
                    false
                }
                None => true,
            }
        });
        items.retain(|item| {
            let CatalogBody::Runbook(def) = &item.body else {
                return true;
            };
            let size: u64 = def
                .runbook
                .scripts()
                .map(|script| files_bytes(&script.files))
                .sum();
            if size > max_bytes {
                errors.push(format!(
                    "runbooks/{}: its files are {size} bytes, more than runbook_files_max_bytes ({max_bytes})",
                    def.name()
                ));
            }
            size <= max_bytes
        });
        let mut reads = reads.into_iter();
        let reads = wanted_links
            .into_iter()
            .map(|(runbook, links)| {
                let links = links.into_iter().map(|(link, _)| link);
                (runbook, links.zip(reads.by_ref()).collect())
            })
            .collect();
        let links_failed = self
            .write_links(
                publisher,
                &source.source_id,
                reads,
                &stored_links,
                max_bytes,
            )
            .await?;
        for problem in &errors {
            warn!(sha = %sha, problem, "file skipped");
        }
        let existing = self.catalog.items_of(&source.source_id);
        let mut upserts = 0;
        let mut wanted = HashSet::new();
        for item in items {
            let doc_id = item.doc_id();
            wanted.insert(doc_id.clone());
            let changed = existing.get(&doc_id).is_none_or(|old| {
                serde_json::to_value(&old.body).ok() != serde_json::to_value(&item.body).ok()
            });
            if !changed {
                continue;
            }
            let command = Command::new(
                format!("sync:{}:{sha}:{doc_id}", source.source_id),
                ISSUER,
                CommandBody::CatalogUpsert(item),
            );
            publisher
                .publish_json(
                    EX_COMMANDS,
                    command.routing_key(),
                    &command.to_bytes().map_err(|e| e.to_string())?,
                )
                .await
                .map_err(|e| e.to_string())?;
            upserts += 1;
        }
        // a broken file never deletes what it used to define
        let mut deletes = 0;
        if errors.is_empty() {
            for doc_id in existing.keys().filter(|id| !wanted.contains(*id)) {
                let command = Command::new(
                    format!("sync:{}:{sha}:{doc_id}:delete", source.source_id),
                    ISSUER,
                    CommandBody::CatalogDelete {
                        doc_id: doc_id.clone(),
                        source_id: source.source_id.clone(),
                    },
                );
                publisher
                    .publish_json(
                        EX_COMMANDS,
                        command.routing_key(),
                        &command.to_bytes().map_err(|e| e.to_string())?,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                deletes += 1;
            }
        }
        let OwnedPlan {
            commands: owned_upserts,
            deletes: owned_deletes,
        } = owned_plan;
        let owned_deletes = if errors.is_empty() {
            owned_deletes
        } else {
            Vec::new()
        };
        let owned_changes = owned_upserts.len() + owned_deletes.len();
        for body in owned_upserts.into_iter().chain(owned_deletes) {
            let command = Command::new(
                format!(
                    "sync:{}:{sha}:{}:{}",
                    source.source_id,
                    body.kind(),
                    body.target()
                ),
                ISSUER,
                body,
            );
            publisher
                .publish_json(
                    EX_COMMANDS,
                    command.routing_key(),
                    &command.to_bytes().map_err(|e| e.to_string())?,
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        // D28: the head agent-based hosts on this repository are compared with
        let command = Command::new(
            format!(
                "synced:{}:{sha}:{}",
                source.source_id,
                Utc::now().timestamp()
            ),
            ISSUER,
            CommandBody::CatalogSourceSynced(SourceHeadDoc {
                source_id: source.source_id.clone(),
                repo,
                branch,
                revision: sha.clone(),
                at: Utc::now(),
            }),
        );
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())?;
        self.syncs
            .with_label_values(&[if errors.is_empty() && links_failed == 0 {
                "ok"
            } else {
                "partial"
            }])
            .inc();
        info!(
            sha = %sha,
            files = files.len(),
            upserts,
            deletes,
            owned_changes,
            file_errors = errors.len(),
            links_failed,
            duration_ms = started.elapsed().as_millis() as u64,
            "source synchronized"
        );
        Ok(errors)
    }
}

/// The first problems of a synchronization, the others counted.
fn problems_text(problems: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    if problems.is_empty() {
        return None;
    }
    let mut text = problems[..problems.len().min(SHOWN)].join("; ");
    if problems.len() > SHOWN {
        text.push_str(&format!("; and {} more", problems.len() - SHOWN));
    }
    Some(text)
}

async fn run(
    config: Config,
    instance: String,
    central: regencylib::central::Resolved<Config>,
) -> anyhow::Result<()> {
    let secrets = config.common.secrets.pool()?;
    let health = Health::new();
    health.spawn(config.common.health.clone());
    central.spawn(&health);
    health.register("rabbitmq");
    health.register("catalog");
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            cancel.cancel();
        });
    }
    let couch = Couch::from_config(&config.common.couchdb, &secrets).await?;
    let catalog = Arc::new(Catalog::default());
    {
        let (couch, catalog, health, cancel) = (
            couch.clone(),
            catalog.clone(),
            health.clone(),
            cancel.clone(),
        );
        tokio::spawn(async move {
            follow(
                &couch,
                DB_CATALOG,
                Since::Start,
                &cancel,
                |change| {
                    let mut items = catalog.0.write().expect("catalog");
                    items.remove(&change.id);
                    if !change.deleted
                        && !change.id.starts_with("_design/")
                        && let Some(item) = change
                            .doc
                            .and_then(|d| serde_json::from_value::<CatalogItem>(d).ok())
                    {
                        items.insert(change.id, item);
                    }
                },
                || {
                    catalog.1.store(true, Ordering::Release);
                    health.ready("catalog")
                },
            )
            .await;
        });
    }
    let owned = Arc::new(Owned::default());
    for (db, prefix, check) in [
        (DB_ORDERS, "schedule:", "schedules"),
        (DB_POLICIES, "policy:", "policies"),
    ] {
        health.register(check);
        let (couch, owned, health, cancel) =
            (couch.clone(), owned.clone(), health.clone(), cancel.clone());
        tokio::spawn(async move {
            follow(
                &couch,
                db,
                Since::Start,
                &cancel,
                |change| {
                    let Some(id) = change.id.strip_prefix(prefix).map(String::from) else {
                        return;
                    };
                    let doc = change.doc.filter(|_| !change.deleted);
                    if db == DB_ORDERS {
                        let mut schedules = owned.schedules.write().expect("schedules");
                        schedules.remove(&id);
                        if let Some(schedule) = doc.and_then(|d| serde_json::from_value(d).ok()) {
                            schedules.insert(id, schedule);
                        }
                    } else {
                        let mut policies = owned.policies.write().expect("policies");
                        policies.remove(&id);
                        if let Some(policy) = doc.and_then(|d| serde_json::from_value(d).ok()) {
                            policies.insert(id, policy);
                        }
                    }
                },
                || health.ready(check),
            )
            .await;
        });
    }
    let syncer = Arc::new(Syncer {
        couch: couch.clone(),
        catalog: catalog.clone(),
        owned,
        git_level: config.common.security.external,
        secrets: secrets.clone(),
        workdir: PathBuf::from(&config.sourcesync.workdir),
        default_branch: config.sourcesync.default_branch.clone(),
        syncs: counter(
            &health,
            "regency_sourcesync_syncs_total",
            "Source synchronizations, by result",
            &["result"],
        ),
    });
    let collectors = Arc::new(collect::Collectors::new(
        secrets.clone(),
        config.common.security.external,
    ));
    let refresh: Arc<Mutex<HashSet<String>>> = Arc::default();
    let spec = ShardSpec {
        lock_prefix: "sourcesync.lock".to_string(),
        item: "shard".to_string(),
        members_queue: "sourcesync.members".to_string(),
        count: config.sourcesync.shards,
        retry: Duration::from_secs(config.sourcesync.lock_retry_sec),
        watchdog_timeout: Duration::from_secs(600),
    };

    let name = format!("{SERVICE}/{instance}");
    while let Some(connection) =
        connect_retrying(&config.common.rabbitmq, &secrets, &name, &cancel).await
    {
        let setup = async {
            let channel = connection.create_channel().await?;
            let queue = topology::declare_refresh_queue(&channel).await?;
            Ok::<_, regencylib::amqp::AmqpError>((Publisher::new(&connection).await?, queue))
        };
        let (publisher, refresh_queue) = match setup.await {
            Ok(ok) => ok,
            Err(e) => {
                warn!(error = %e, "RabbitMQ setup failed");
                regencylib::amqp::close(&connection, 200, "retry").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        health.ready("rabbitmq");
        let session = cancel.child_token();
        let watchdog = Watchdog::new();
        let (owned_tx, owned_rx) = watch::channel(BTreeSet::new());
        let ownership = shard::run(&spec, &connection, &watchdog, &owned_tx, &session);
        let refreshes = {
            let refresh = refresh.clone();
            let tag = format!("{name}/refresh");
            let (connection, refresh_queue, session) = (&connection, &refresh_queue, &session);
            async move {
                consume(connection, refresh_queue, &tag, 16, session, |delivery| {
                    let refresh = refresh.clone();
                    async move {
                        if let Ok(Command {
                            body: CommandBody::SourceRefresh { source_id },
                            ..
                        }) = Command::from_bytes(&delivery.data)
                        {
                            info!(source_id = %source_id, "refresh requested");
                            refresh.lock().expect("refresh").insert(source_id);
                        }
                        Handled::Ack
                    }
                })
                .await
            }
        };
        let polling = async {
            let mut next: HashMap<String, Instant> = HashMap::new();
            let mut linked: HashMap<String, String> = HashMap::new();
            loop {
                watchdog.tick();
                if !catalog.1.load(Ordering::Acquire) {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(500)) => continue,
                    }
                }
                let owned = owned_rx.borrow().clone();
                for source in catalog.git_sources() {
                    if !owned.contains(&bucket(&source.source_id, spec.count)) {
                        next.remove(&source.source_id);
                        continue;
                    }
                    let forced = refresh.lock().expect("refresh").remove(&source.source_id);
                    // an edited source is read at once
                    let mark = format!(
                        "{}{}",
                        catalog.links_mark(&source.source_id),
                        serde_json::to_string(&source).unwrap_or_default()
                    );
                    let relinked = linked.get(&source.source_id) != Some(&mark);
                    if !forced
                        && !relinked
                        && next
                            .get(&source.source_id)
                            .is_some_and(|at| Instant::now() < *at)
                    {
                        continue;
                    }
                    linked.insert(source.source_id.clone(), mark);
                    let span = info_span!("sync", source_id = %source.source_id, repo = source.repo.as_deref().unwrap_or(""));
                    let outcome = syncer.sync(&publisher, &source).instrument(span).await;
                    syncer
                        .publish_status(&publisher, &source.source_id, &outcome)
                        .await;
                    if let Err(e) = outcome {
                        warn!(source_id = %source.source_id, error = %e, "synchronization failed");
                        syncer.syncs.with_label_values(&["failed"]).inc();
                        syncer.links_unread(&publisher, &source.source_id).await;
                    }
                    watchdog.tick();
                    next.insert(
                        source.source_id.clone(),
                        Instant::now() + Duration::from_secs(source.poll_interval_sec.max(10)),
                    );
                }
                // D58: workload managers, at their own interval
                for source in catalog.collecting_sources() {
                    if !owned.contains(&bucket(&source.source_id, spec.count)) {
                        if next.remove(&source.source_id).is_some() {
                            collectors.forget(&source.source_id);
                        }
                        continue;
                    }
                    let forced = refresh.lock().expect("refresh").remove(&source.source_id);
                    if !forced
                        && next
                            .get(&source.source_id)
                            .is_some_and(|at| Instant::now() < *at)
                    {
                        continue;
                    }
                    let (hosts, read_at) = catalog.hosts_and_read_at(&source.source_id);
                    let span =
                        info_span!("collect", source_id = %source.source_id, kind = ?source.kind);
                    match collectors
                        .collect(&publisher, &source, &hosts, read_at)
                        .instrument(span)
                        .await
                    {
                        Ok(()) => syncer.syncs.with_label_values(&["collected"]).inc(),
                        Err(e) => {
                            warn!(source_id = %source.source_id, error = %e, "workload manager not read");
                            syncer.syncs.with_label_values(&["failed"]).inc();
                        }
                    }
                    watchdog.tick();
                    let every = source.collector.as_ref().map_or(
                        regencylib::model::Collector::DEFAULT_POLL_SEC,
                        regencylib::model::Collector::poll_sec,
                    );
                    next.insert(
                        source.source_id.clone(),
                        Instant::now() + Duration::from_secs(every),
                    );
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }
        };
        tokio::select! {
            result = ownership => if let Err(e) = result { warn!(error = %e, "shard ownership ended") },
            result = refreshes => if let Err(e) = result { warn!(error = %e, "refresh consumer ended") },
            _ = polling => {}
            _ = publisher.closed() => {}
        }
        session.cancel();
        owned_tx.send_replace(BTreeSet::new());
        health.not_ready("rabbitmq", "disconnected");
        regencylib::amqp::close(&connection, 200, "bye").await;
        if cancel.is_cancelled() {
            break;
        }
        warn!("RabbitMQ connection lost, reconnecting");
    }
    info!("sourcesync stopped");
    Ok(())
}
