//! Commands applied by recorder, the only CouchDB writer (D10). api has
//! already authorized them (Cedar, D12); here only the structural rules are
//! enforced: D9 (no inline secrets), D11 (items owned by their source), D12
//! (the bootstrap admin cannot be deleted), schema validity.

use chrono::Utc;
use regencylib::collab::{
    ApprovalDoc, CommentDoc, approval_doc_id, comment_doc_id, subscription_doc_id, view_doc_id,
};
use regencylib::couch::{Couch, CouchError};
use regencylib::messages::{Command, CommandBody};
use regencylib::model::{
    AccountKind, CatalogBody, CatalogItem, DB_CATALOG, DB_COLLAB, DB_CONFIG, DB_ORDERS,
    DB_POLICIES, DB_SETTINGS, DB_STATE, DB_USERS, HostDoc, HostPause, JOBS_PREFIX, MfaChange,
    OUTCOMES_PREFIX, PolicyDoc, SETTINGS_DOC_ID, Schedule, SessionDoc, SettingsDoc, SourceHeadDoc,
    SourceKind, SourceRevision, Stored, UserDoc, host_doc_id, pause_doc_id, policy_doc_id,
    profile_doc_id, schedule_doc_id, scim_group_doc_id, session_doc_id, source_head_doc_id,
    user_doc_id,
};
use regencylib::policy::{Authorizer, Principal};
use regencylib::validate::reject_inline_secrets;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tracing::info;

/// Issuer name of sourcesync (D11: the only writer of Git items).
pub const SOURCESYNC: &str = "service:sourcesync";

#[derive(Debug)]
pub enum CommandError {
    /// Valid message, refused by a rule: logged, acked, never retried.
    Refused(String),
    Couch(CouchError),
}

impl From<CouchError> for CommandError {
    fn from(e: CouchError) -> Self {
        CommandError::Couch(e)
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandError::Refused(reason) => write!(f, "refused: {reason}"),
            CommandError::Couch(e) => write!(f, "{e}"),
        }
    }
}

fn refuse<T>(reason: impl Into<String>) -> Result<T, CommandError> {
    Err(CommandError::Refused(reason.into()))
}

/// Write `doc` unless the stored one is identical (so re-applying a command
/// does not create a revision; for schedules a new `_rev` would mean new task
/// keys, D3).
async fn put_if_changed<T: Serialize + DeserializeOwned>(
    couch: &Couch,
    db: &str,
    id: &str,
    doc: &T,
) -> Result<bool, CouchError> {
    let current = couch.get::<Value>(db, id).await?;
    let wanted = serde_json::to_value(doc)?;
    let rev = match current {
        Some(stored) => {
            if stored.doc == wanted {
                return Ok(false);
            }
            stored.rev
        }
        None => None,
    };
    let mut stored = Stored::new(id, wanted);
    stored.rev = rev;
    couch.put(db, &stored).await?;
    Ok(true)
}

/// Read-modify-write of one document (retried on conflict by the caller).
async fn modify<T, F>(
    couch: &Couch,
    db: &str,
    id: &str,
    default: T,
    change: F,
) -> Result<(), CouchError>
where
    T: Serialize + DeserializeOwned + PartialEq + Clone,
    F: FnOnce(&mut T),
{
    let current = couch.get::<T>(db, id).await?;
    let (rev, before) = match current {
        Some(stored) => (stored.rev, stored.doc),
        None => (None, default),
    };
    let mut after = before.clone();
    change(&mut after);
    if after == before && rev.is_some() {
        return Ok(());
    }
    let mut stored = Stored::new(id, after);
    stored.rev = rev;
    couch.put(db, &stored).await.map(|_| ())
}

async fn delete_doc(couch: &Couch, db: &str, id: &str) -> Result<bool, CouchError> {
    match couch.get::<Value>(db, id).await? {
        Some(stored) => {
            for rev in &stored.conflicts {
                couch.delete(db, id, rev).await?;
            }
            couch
                .delete(db, id, stored.rev.as_deref().unwrap_or_default())
                .await?;
            Ok(true)
        }
        None => Ok(false),
    }
}

async fn source_kind(couch: &Couch, source_id: &str) -> Result<Option<SourceKind>, CouchError> {
    Ok(couch
        .get::<CatalogItem>(DB_CATALOG, &format!("source:{source_id}"))
        .await?
        .and_then(|stored| match stored.doc.body {
            CatalogBody::Source(source) => Some(source.kind),
            _ => None,
        }))
}

/// D58: a workload-manager source's read: changed and removed `labels:`
/// docs in one `_bulk_docs` (identical ones skipped), then its status.
async fn write_collected_labels(
    couch: &Couch,
    issuer: &str,
    labels: &regencylib::messages::CatalogLabels,
) -> Result<(), CommandError> {
    let regencylib::messages::CatalogLabels {
        status,
        changed,
        removed,
    } = labels;
    let source_id = &status.source_id;
    if issuer != SOURCESYNC {
        return refuse("collected labels come from sourcesync only (D58)");
    }
    match source_kind(couch, source_id).await? {
        Some(kind) if kind.collects() => {}
        // a Git source has a status too, never labels
        Some(SourceKind::Git) if changed.is_empty() && removed.is_empty() => {}
        Some(_) => return refuse(format!("source {source_id} does not collect labels")),
        None => return refuse(format!("unknown source {source_id}")),
    }
    let prefix = format!("labels:{source_id}:");
    let stored: std::collections::HashMap<String, Stored<Value>> = couch
        .all_docs_prefix::<Value>(DB_CATALOG, &prefix)
        .await?
        .into_iter()
        .map(|doc| (doc.id.clone(), doc))
        .collect();
    let mut docs = Vec::new();
    for host in changed {
        if host.source_id != *source_id {
            return refuse("collected labels of another source");
        }
        let item = CatalogItem {
            body: CatalogBody::Labels(host.clone()),
            revision: host.observed_at.to_string(),
        };
        item.validate().or_else(refuse)?;
        let id = item.doc_id();
        let mut wanted = serde_json::to_value(&item).map_err(CouchError::from)?;
        let current = stored.get(&id);
        if current.is_some_and(|c| c.doc == wanted) {
            continue;
        }
        if let Some(object) = wanted.as_object_mut() {
            object.insert("_id".to_string(), json!(id));
            if let Some(rev) = current.and_then(|c| c.rev.clone()) {
                object.insert("_rev".to_string(), json!(rev));
            }
        }
        docs.push(wanted);
    }
    for host_id in removed {
        let id = regencylib::model::collected_labels_doc_id(source_id, host_id);
        if let Some(rev) = stored.get(&id).and_then(|c| c.rev.clone()) {
            docs.push(json!({ "_id": id, "_rev": rev, "_deleted": true }));
        }
    }
    let written = docs.len();
    if written > 0 {
        let failed = couch
            .bulk_docs(DB_CATALOG, docs)
            .await?
            .into_iter()
            .filter(|r| r.error.is_some())
            .count();
        if failed > 0 {
            tracing::warn!(source_id = %source_id, failed, "collected labels not all written (the next full read rewrites them)");
        }
        info!(source_id = %source_id, written, "collected labels written");
    }
    let item = CatalogItem {
        body: CatalogBody::CollectorStatus(status.clone()),
        revision: status.read_at.to_string(),
    };
    put_if_changed(couch, DB_CATALOG, &item.doc_id(), &item).await?;
    Ok(())
}

/// D11 ownership of an item of `source_id` written by `issuer`.
async fn check_owner(
    couch: &Couch,
    source_id: &str,
    issuer: &str,
    is_source_doc: bool,
) -> Result<(), CommandError> {
    let from_sourcesync = issuer == SOURCESYNC;
    if is_source_doc {
        if from_sourcesync {
            return refuse("sources are defined by administrators, not by sourcesync");
        }
        return Ok(());
    }
    match source_kind(couch, source_id).await? {
        None => refuse(format!("unknown source {source_id}")),
        Some(SourceKind::Git) if !from_sourcesync => refuse(format!(
            "source {source_id} is a Git source: its items are edited in Git only (D11)"
        )),
        Some(SourceKind::Api | SourceKind::Frontend) if from_sourcesync => {
            refuse(format!("source {source_id} is not a Git source"))
        }
        Some(_) => Ok(()),
    }
}

/// D50: the Git source owning a stored schedule / policy (`Some(None)`:
/// stored, owned by nobody; `None`: not stored).
/// The Git source owning the stored schedule or policy, unless that source
/// was deleted: anyone allowed to may then edit or delete it.
async fn stored_owner<T: serde::de::DeserializeOwned>(
    couch: &Couch,
    db: &str,
    doc_id: &str,
    owner: impl Fn(&T) -> Option<String>,
) -> Result<Option<Option<String>>, CommandError> {
    let Some(stored) = couch.get::<T>(db, doc_id).await? else {
        return Ok(None);
    };
    Ok(Some(match owner(&stored.doc) {
        Some(source_id) if source_kind(couch, &source_id).await?.is_some() => Some(source_id),
        _ => None,
    }))
}

/// A sync still under way when its source is deleted leaves nothing behind.
async fn known_source(couch: &Couch, source_id: Option<&str>) -> Result<(), CommandError> {
    if let Some(source_id) = source_id
        && source_kind(couch, source_id).await?.is_none()
    {
        return refuse(format!("unknown source {source_id}"));
    }
    Ok(())
}

/// Ids of the `prefix` documents owned by `source_id`.
async fn owned_docs<T: DeserializeOwned>(
    couch: &Couch,
    db: &str,
    prefix: &str,
    source_id: &str,
    owner: impl Fn(&T) -> Option<&str>,
) -> Result<Vec<String>, CouchError> {
    Ok(couch
        .all_docs_prefix::<T>(db, prefix)
        .await?
        .into_iter()
        .filter(|stored| owner(&stored.doc) == Some(source_id))
        .map(|stored| stored.id)
        .collect())
}

/// D50, like D11 for catalog items: Git-owned schedules and policies are
/// written by sourcesync only, and sourcesync writes nothing else.
fn git_owned(
    issuer: &str,
    new_owner: Option<&str>,
    stored: Option<&Option<String>>,
) -> Result<(), CommandError> {
    let from_sourcesync = issuer == SOURCESYNC;
    let stored_owner = stored.and_then(Option::as_deref);
    if from_sourcesync && (new_owner.is_none() || stored.is_some_and(Option::is_none)) {
        return refuse("sourcesync only writes schedules and policies of Git sources");
    }
    if !from_sourcesync && (new_owner.is_some() || stored_owner.is_some()) {
        return refuse(format!(
            "defined by Git source {}: edited there only",
            stored_owner.or(new_owner).unwrap_or_default()
        ));
    }
    Ok(())
}

/// D63: forget remediation failure counts (all, one assignment's, or one
/// attribute's), as of `reset.at`: an Apply started after it still wins.
async fn reset_remediations(
    couch: &Couch,
    issuer: &str,
    reset: &regencylib::messages::ResetRemediations,
) -> Result<(), CommandError> {
    let id = host_doc_id(&reset.host_id);
    let Some(stored) = couch.get::<HostDoc>(DB_STATE, &id).await? else {
        info!(host_id = %reset.host_id, "no remediation count to reset: unknown host");
        return Ok(());
    };
    let mut doc = HostDoc::empty(&reset.host_id, reset.at);
    for (assignment, counts) in stored.doc.remediations {
        if reset
            .assignment
            .as_ref()
            .is_some_and(|only| only != &assignment)
        {
            continue;
        }
        let mut history = counts.history;
        match &reset.attribute {
            Some(attribute) => history.reset(attribute),
            None => history = Default::default(),
        }
        doc.remediations.insert(
            assignment,
            regencylib::model::Remediations {
                history,
                started_at: reset.at,
                reset_by: Some(issuer.to_string()),
            },
        );
    }
    couch
        .merge_upsert(DB_STATE, &id, &doc, HostDoc::merge)
        .await?;
    info!(host_id = %reset.host_id, target = %reset.target(), "remediation counts reset");
    Ok(())
}

pub async fn apply(couch: &Couch, command: &Command) -> Result<(), CommandError> {
    let issuer = command.issued_by.as_str();
    match &command.body {
        CommandBody::ScheduleUpsert(schedule) => {
            schedule.validate().or_else(refuse)?;
            let stored = stored_owner::<Schedule>(
                couch,
                DB_ORDERS,
                &schedule_doc_id(&schedule.schedule_id),
                |s| s.source.clone(),
            )
            .await?;
            git_owned(issuer, schedule.source.as_deref(), stored.as_ref())?;
            known_source(couch, schedule.source.as_deref()).await?;
            if put_if_changed(
                couch,
                DB_ORDERS,
                &schedule_doc_id(&schedule.schedule_id),
                schedule,
            )
            .await?
            {
                info!(schedule_id = %schedule.schedule_id, "schedule written");
            }
        }
        CommandBody::ScheduleDelete { schedule_id } => {
            let stored =
                stored_owner::<Schedule>(couch, DB_ORDERS, &schedule_doc_id(schedule_id), |s| {
                    s.source.clone()
                })
                .await?;
            git_owned(issuer, stored.clone().flatten().as_deref(), stored.as_ref())?;
            if delete_doc(couch, DB_ORDERS, &schedule_doc_id(schedule_id)).await? {
                info!(schedule_id = %schedule_id, "schedule deleted");
            }
        }
        CommandBody::HookUpsert(hook) => {
            hook.validate().or_else(refuse)?;
            let id = regencylib::hooks::hook_doc_id(&hook.hook_id);
            modify(couch, DB_ORDERS, &id, hook.clone(), |stored| {
                let stats = std::mem::take(&mut stored.stats);
                *stored = hook.clone();
                stored.stats = stats;
            })
            .await?;
            info!(hook_id = %hook.hook_id, runbook = %hook.runbook, "webhook written");
        }
        CommandBody::HookDelete { hook_id } => {
            if delete_doc(couch, DB_ORDERS, &regencylib::hooks::hook_doc_id(hook_id)).await? {
                info!(hook_id = %hook_id, "webhook deleted");
            }
        }
        CommandBody::HookCalled {
            hook_id,
            at,
            accepted,
            ignored,
            ignored_by,
        } => {
            let id = regencylib::hooks::hook_doc_id(hook_id);
            let Some(stored) = couch
                .get::<regencylib::hooks::HookDef>(DB_ORDERS, &id)
                .await?
            else {
                return Ok(());
            };
            let (at, accepted, ignored) = (*at, *accepted, *ignored);
            modify(couch, DB_ORDERS, &id, stored.doc, |hook| {
                hook.stats.last_call = hook.stats.last_call.max(Some(at));
                hook.stats.accepted += accepted;
                hook.stats.ignored += ignored;
                hook.stats.ignored_by.add(ignored_by);
            })
            .await?;
        }
        CommandBody::SettingsSet { key, value } => {
            if key == "retention_months" && value.as_i64().is_none_or(|months| months < 1) {
                return refuse("retention_months must be an integer >= 1");
            }
            // D44
            if key == regencylib::model::AUDIT_RETENTION_MONTHS_KEY
                && value.as_i64().is_none_or(|months| months < 1)
            {
                return refuse("audit_retention_months must be an integer >= 1");
            }
            // D49
            if key == regencylib::evidence::HISTORY_MONTHS_KEY
                && value.as_i64().is_none_or(|months| months < 1)
            {
                return refuse("compliance_history_months must be an integer >= 1");
            }
            if key == regencylib::model::REQUIRE_TICKET_KEY && !value.is_boolean() {
                return refuse("require_ticket must be true or false");
            }
            if key == regencylib::model::RUN_LOG_MAX_BYTES_KEY && value.as_u64().is_none() {
                return refuse("run_log_max_bytes must be an integer >= 0 (0 = no log kept)");
            }
            let (key, value) = (key.clone(), value.clone());
            modify(
                couch,
                DB_SETTINGS,
                SETTINGS_DOC_ID,
                SettingsDoc::with_defaults(),
                |settings: &mut SettingsDoc| {
                    settings.values.insert(key, value);
                },
            )
            .await?;
            info!(setting = %command_key(command), "setting changed");
        }
        CommandBody::HostDelete { host_id } => delete_host(couch, host_id).await?,
        CommandBody::HostPause(pause) => {
            if pause.host_id.is_empty() || pause.reason.trim().is_empty() {
                return refuse("a pause needs a host and a reason");
            }
            if pause.reason.chars().count() > HostPause::MAX_REASON {
                return refuse(format!(
                    "a pause reason is at most {} characters",
                    HostPause::MAX_REASON
                ));
            }
            if put_if_changed(couch, DB_ORDERS, &pause_doc_id(&pause.host_id), pause).await? {
                info!(host_id = %pause.host_id, until = ?pause.until, "host paused");
            }
        }
        CommandBody::HostResetRemediations(reset) => {
            reset_remediations(couch, issuer, reset).await?
        }
        CommandBody::HostResume { host_id } => {
            if delete_doc(couch, DB_ORDERS, &pause_doc_id(host_id)).await? {
                info!(host_id = %host_id, "host resumed");
            }
        }
        CommandBody::HostCertPending {
            host_id,
            fingerprint,
            auto_approve,
        } => {
            let mut doc = HostDoc::empty(host_id, Utc::now());
            if *auto_approve {
                doc.certs.pinned = Some((fingerprint.clone(), Utc::now()));
            } else {
                doc.certs.pending.insert(fingerprint.clone());
            }
            couch
                .merge_upsert(DB_STATE, &host_doc_id(host_id), &doc, HostDoc::merge)
                .await?;
            info!(host_id = %host_id, fingerprint = %fingerprint, auto_approve, "client certificate recorded");
        }
        CommandBody::HostAgentChannel(channel) => {
            if issuer != "service:agent-gateway" {
                return refuse("an agent channel is announced by the agent gateway only");
            }
            let mut doc = HostDoc::empty(&channel.host_id, Utc::now());
            doc.channel = Some(channel.clone());
            couch
                .merge_upsert(
                    DB_STATE,
                    &host_doc_id(&channel.host_id),
                    &doc,
                    HostDoc::merge,
                )
                .await?;
            info!(host_id = %channel.host_id, accepts_tasks = channel.accepts_tasks, accepts_raw = channel.accepts_raw, "agent channel recorded");
        }
        CommandBody::HostApproveCert {
            host_id,
            fingerprint,
        } => {
            let mut doc = HostDoc::empty(host_id, Utc::now());
            doc.certs.pinned = Some((fingerprint.clone(), Utc::now()));
            couch
                .merge_upsert(DB_STATE, &host_doc_id(host_id), &doc, HostDoc::merge)
                .await?;
            info!(host_id = %host_id, fingerprint = %fingerprint, "client certificate pinned");
        }
        CommandBody::CatalogUpsert(item) => {
            reject_inline_secrets(item).or_else(refuse)?;
            // names, label keys (D26), references
            item.validate().or_else(refuse)?;
            if matches!(item.body, CatalogBody::SourceRevision(_)) {
                return refuse("a source's revision is set by its synchronization only");
            }
            let is_source = matches!(item.body, CatalogBody::Source(_));
            check_owner(couch, item.source_id(), issuer, is_source).await?;
            let id = item.doc_id();
            let mut item = item.clone();
            // D66: a runbook's revision is that of what it runs: editing its
            // documentation outdates no host
            if let CatalogBody::Runbook(def) = &item.body
                && let Some(stored) = couch.get::<CatalogItem>(DB_CATALOG, &id).await?
                && let CatalogBody::Runbook(before) = &stored.doc.body
                && def.runs_the_same(before)
            {
                item.revision = stored.doc.revision;
            }
            if put_if_changed(couch, DB_CATALOG, &id, &item).await? {
                info!(doc_id = %id, source_id = item.source_id(), revision = %item.revision, "catalog item written");
            }
        }
        CommandBody::CatalogDelete { doc_id, source_id } => {
            let Some(stored) = couch.get::<CatalogItem>(DB_CATALOG, doc_id).await? else {
                return Ok(());
            };
            if stored.doc.source_id() != source_id {
                return refuse(format!("{doc_id} does not belong to source {source_id}"));
            }
            if matches!(stored.doc.body, CatalogBody::SourceRevision(_)) {
                return refuse("a source's revision goes with its source only");
            }
            let is_source = matches!(stored.doc.body, CatalogBody::Source(_));
            check_owner(couch, source_id, issuer, is_source).await?;
            if is_source {
                // the source's items go with it (host existence stays, D8)
                let rows = couch
                    .view::<Value, Value>(
                        DB_CATALOG,
                        "regency",
                        "by_source",
                        &[("key", json!(source_id))],
                    )
                    .await?;
                for row in rows {
                    if let Some(id) = row.id
                        && id != *doc_id
                    {
                        delete_doc(couch, DB_CATALOG, &id).await?;
                    }
                }
                // D50: and so do its schedules and policies
                let schedules =
                    owned_docs::<Schedule>(couch, DB_ORDERS, "schedule:", source_id, |s| {
                        s.source.as_deref()
                    })
                    .await?;
                let policies =
                    owned_docs::<PolicyDoc>(couch, DB_POLICIES, "policy:", source_id, |p| {
                        p.source.as_deref()
                    })
                    .await?;
                for (db, id) in schedules
                    .iter()
                    .map(|id| (DB_ORDERS, id))
                    .chain(policies.iter().map(|id| (DB_POLICIES, id)))
                {
                    delete_doc(couch, db, id).await?;
                    info!(doc_id = %id, source_id = %source_id, "deleted with its source");
                }
            }
            delete_doc(couch, DB_CATALOG, doc_id).await?;
            info!(doc_id = %doc_id, source_id = %source_id, "catalog item deleted");
        }
        CommandBody::CatalogSourceSynced(head) => {
            couch
                .merge_upsert(
                    DB_STATE,
                    &source_head_doc_id(&head.source_id),
                    head,
                    SourceHeadDoc::merge,
                )
                .await?;
            // D33: the commit Ansible tasks take the roles at, in the catalog
            // scheduler and api follow (written only when it changes)
            // (the merged head: a late, older sync never moves it back)
            let source = format!("source:{}", head.source_id);
            let newest = couch
                .get::<SourceHeadDoc>(DB_STATE, &source_head_doc_id(&head.source_id))
                .await?;
            if let Some(newest) = newest
                && couch
                    .get::<CatalogItem>(DB_CATALOG, &source)
                    .await?
                    .is_some()
            {
                let item = CatalogItem {
                    body: CatalogBody::SourceRevision(SourceRevision {
                        source_id: newest.doc.source_id.clone(),
                    }),
                    revision: newest.doc.revision.clone(),
                };
                if put_if_changed(couch, DB_CATALOG, &item.doc_id(), &item).await? {
                    info!(source_id = %item.source_id(), revision = %item.revision, "source revision written");
                }
            }
        }
        CommandBody::CatalogLabels(labels) => {
            write_collected_labels(couch, issuer, labels).await?;
        }
        CommandBody::SourceRefresh { .. } | CommandBody::Run(_) => {
            // not routed here (D10); harmless if it ever is
        }
        CommandBody::UserUpsert(user) => {
            if user.name.is_empty() || user.name.contains(':') {
                return refuse("invalid user name");
            }
            let id = user_doc_id(&user.name);
            let existing = couch.get::<UserDoc>(DB_USERS, &id).await?;
            let mut user = user.clone();
            // bootstrap: only set at creation, never removed (D12)
            user.bootstrap = match &existing {
                Some(stored) => stored.doc.bootstrap,
                None => user.bootstrap && issuer.starts_with("service:"),
            };
            // D37: the second factor changes through user.mfa only
            user.mfa = existing.as_ref().and_then(|stored| stored.doc.mfa.clone());
            // D53: SCIM never takes over an account it did not create, and
            // only SCIM (or a deletion) unlinks one
            let stored_scim = existing.as_ref().and_then(|stored| stored.doc.scim.clone());
            match (&stored_scim, &user.scim) {
                (None, Some(_)) if existing.is_some() => {
                    return refuse("an account of that name exists outside SCIM");
                }
                (Some(stored), None) => user.scim = Some(stored.clone()),
                _ => {}
            }
            let rev = existing.as_ref().and_then(|stored| stored.rev.clone());
            let before = existing.as_ref().map(|stored| stored.doc.clone());
            // D39: password age and history follow the stored hash
            match existing.map(|stored| stored.doc) {
                Some(stored) => {
                    // tokens change through user.token_add / token_revoke only
                    user.tokens = stored.tokens;
                    if stored.password_hash != user.password_hash {
                        user.password_history = regencylib::identity::push_history(
                            &stored.password_history,
                            stored.password_hash.as_deref(),
                        );
                        user.password_changed_at = user
                            .password_hash
                            .as_ref()
                            .map(|_| command.issued_at.timestamp());
                    } else {
                        user.password_history = stored.password_history;
                        user.password_changed_at = stored.password_changed_at;
                    }
                }
                None => {
                    user.password_history = Vec::new();
                    user.password_changed_at = user
                        .password_hash
                        .as_ref()
                        .map(|_| command.issued_at.timestamp());
                }
            }
            if before.as_ref() != Some(&user) {
                // at the revision read: a token added meanwhile is a conflict
                let mut stored = Stored::new(&id, user);
                stored.rev = rev;
                couch.put(DB_USERS, &stored).await?;
                let user = &stored.doc;
                info!(user = %user.name, disabled = user.disabled, "account written");
            }
        }
        CommandBody::UserTokenAdd { name, token } => {
            let id = user_doc_id(name);
            let Some(stored) = couch.get::<UserDoc>(DB_USERS, &id).await? else {
                return refuse("no such account");
            };
            modify(couch, DB_USERS, &id, stored.doc, |user| {
                if user.tokens.iter().all(|t| t.token_id != token.token_id) {
                    user.tokens.push(token.clone());
                }
            })
            .await?;
            info!(user = %name, token_id = %token.token_id, "API token added");
        }
        CommandBody::UserTokenRevoke { name, token_id } => {
            let id = user_doc_id(name);
            let Some(stored) = couch.get::<UserDoc>(DB_USERS, &id).await? else {
                return Ok(());
            };
            modify(couch, DB_USERS, &id, stored.doc, |user| {
                user.tokens.retain(|t| t.token_id != *token_id);
            })
            .await?;
            info!(user = %name, token_id = %token_id, "API token revoked");
        }
        CommandBody::UserScimGroup(group) => {
            if group.id.is_empty() || group.id.contains(':') || group.display_name.trim().is_empty()
            {
                return refuse("invalid SCIM group");
            }
            let id = scim_group_doc_id(&group.id);
            if put_if_changed(couch, DB_USERS, &id, group).await? {
                info!(group = %group.display_name, members = group.members.len(), "SCIM group written");
            }
        }
        CommandBody::UserScimGroupDelete { id } => {
            if delete_doc(couch, DB_USERS, &scim_group_doc_id(id)).await? {
                info!(group_id = %id, "SCIM group deleted");
            }
        }
        CommandBody::UserDelete { name } => {
            if let Some(stored) = couch.get::<UserDoc>(DB_USERS, &user_doc_id(name)).await? {
                if stored.doc.bootstrap {
                    return refuse("the bootstrap admin can be disabled, not deleted");
                }
                delete_doc(couch, DB_USERS, &user_doc_id(name)).await?;
                info!(user = %name, "account deleted");
            }
            let profile = profile_doc_id(&Principal::user(name, &[]).display());
            if delete_doc(couch, DB_USERS, &profile).await? {
                info!(user = %name, "profile deleted");
            }
        }
        CommandBody::UserCredentials {
            name,
            password_hash,
            sessions_after,
        } => {
            // D36: self-service only
            if issuer != Principal::user(name, &[]).display() {
                return refuse("only the account itself changes its credentials");
            }
            let Some(stored) = couch.get::<UserDoc>(DB_USERS, &user_doc_id(name)).await? else {
                return refuse("no such account");
            };
            let mut user = stored.doc;
            if user.account != AccountKind::User {
                return refuse("service accounts have no password");
            }
            if let Some(hash) = password_hash
                && user.password_hash.as_ref() != Some(hash)
            {
                // D39
                user.password_history = regencylib::identity::push_history(
                    &user.password_history,
                    user.password_hash.as_deref(),
                );
                user.password_hash = Some(hash.clone());
                user.password_changed_at = Some(command.issued_at.timestamp());
                user.must_change_password = false;
            }
            user.sessions_after = Some(user.sessions_after.unwrap_or(0).max(*sessions_after));
            if put_if_changed(couch, DB_USERS, &user_doc_id(name), &user).await? {
                info!(
                    user = %name,
                    password_changed = password_hash.is_some(),
                    "credentials written"
                );
            }
        }
        CommandBody::UserMfa { name, change } => {
            // D37: enrolment and recovery are the account's own; a reset
            // (Disable) may come from an admin, authorized by api
            let own = issuer == Principal::user(name, &[]).display();
            if !own && *change != MfaChange::Disable {
                return refuse("only the account itself enrols a second factor");
            }
            let Some(stored) = couch.get::<UserDoc>(DB_USERS, &user_doc_id(name)).await? else {
                return refuse("no such account");
            };
            let mut user = stored.doc;
            if user.account != AccountKind::User {
                return refuse("service accounts have no second factor");
            }
            user.mfa = change
                .apply(user.mfa.as_ref())
                .map_err(CommandError::Refused)?;
            if put_if_changed(couch, DB_USERS, &user_doc_id(name), &user).await? {
                info!(user = %name, enabled = user.mfa.is_some(), "second factor written");
            }
        }
        CommandBody::UserTokenUsed { name, token_id, at } => {
            // D39: recorded by api with the token's own account as issuer
            if Principal::parse(issuer).is_none_or(|p| p.name != *name) {
                return refuse("a token's use is recorded under its own account");
            }
            let Some(stored) = couch.get::<UserDoc>(DB_USERS, &user_doc_id(name)).await? else {
                return Ok(());
            };
            modify(couch, DB_USERS, &user_doc_id(name), stored.doc, |user| {
                if let Some(token) = user.tokens.iter_mut().find(|t| t.token_id == *token_id) {
                    token.last_used = token.last_used.max(Some(*at));
                }
            })
            .await?;
        }
        CommandBody::AuditRecord(_) => {
            return refuse("audit events are written by the writer");
        }
        CommandBody::UserSession(session) => {
            if issuer != session.principal {
                return refuse("a session is recorded under its own principal");
            }
            let id = session_doc_id(&session.principal, &session.id);
            // a revocation recorded before the session itself is kept
            let mut session = session.clone();
            if let Some(stored) = couch.get::<SessionDoc>(DB_USERS, &id).await? {
                session.revoked_at = stored.doc.revoked_at.or(session.revoked_at);
                session.last_used = stored.doc.last_used.max(session.last_used);
            }
            if put_if_changed(couch, DB_USERS, &id, &session).await? {
                info!(principal = %session.principal, session_id = %session.id, "session recorded");
            }
        }
        CommandBody::UserSessionUsed {
            principal,
            session_id,
            at,
        } => {
            if issuer != principal {
                return refuse("a session's use is recorded under its own principal");
            }
            let id = session_doc_id(principal, session_id);
            let Some(stored) = couch.get::<SessionDoc>(DB_USERS, &id).await? else {
                return Ok(());
            };
            let mut session = stored.doc;
            if session.last_used.is_some_and(|last| last >= *at) {
                return Ok(());
            }
            session.last_used = Some(*at);
            put_if_changed(couch, DB_USERS, &id, &session).await?;
        }
        CommandBody::RolloutControl {
            rollout_id,
            created_at,
            action,
        } => {
            // D59: authorized by api
            let record = regencylib::rollout::ControlRecord {
                action: *action,
                by: issuer.to_string(),
                at: command.issued_at,
                waves: 0,
            };
            let month = regencylib::model::month_of(*created_at);
            let refused = std::sync::Mutex::new(None);
            crate::writer::update_rollout(couch, &month, rollout_id, |stored| {
                let Some(mut doc) = stored else {
                    *refused.lock().expect("refused") = Some("no such rollout".to_string());
                    return Ok(None);
                };
                let record = regencylib::rollout::ControlRecord {
                    waves: doc.waves.len(),
                    ..record.clone()
                };
                match doc.control(record) {
                    Ok(()) => Ok(Some(doc)),
                    Err(reason) => {
                        *refused.lock().expect("refused") = Some(reason);
                        Ok(None)
                    }
                }
            })
            .await?;
            if let Some(reason) = refused.into_inner().expect("refused") {
                return refuse(&reason);
            }
            info!(rollout_id = %rollout_id, action = action.as_str(), "rollout control applied");
        }
        CommandBody::UserSessionRevoke {
            principal,
            session_id,
        } => {
            if issuer != principal {
                return refuse("only its owner ends a session");
            }
            let id = session_doc_id(principal, session_id);
            let now = command.issued_at.timestamp();
            let session = match couch.get::<SessionDoc>(DB_USERS, &id).await? {
                Some(stored) if stored.doc.revoked_at.is_some() => return Ok(()),
                Some(stored) => SessionDoc {
                    revoked_at: Some(now),
                    ..stored.doc
                },
                // the session's own record may still be on its way
                None => SessionDoc {
                    principal: principal.clone(),
                    id: session_id.clone(),
                    created_at: now,
                    expires_at: now + regencylib::model::SESSION_FORGOTTEN_AFTER_SEC,
                    address: String::new(),
                    agent: String::new(),
                    last_used: None,
                    revoked_at: Some(now),
                },
            };
            if put_if_changed(couch, DB_USERS, &id, &session).await? {
                info!(principal = %principal, session_id = %session_id, "session ended");
            }
        }
        CommandBody::UserProfile(profile) => {
            if issuer != profile.principal {
                return refuse("only the principal itself changes its profile");
            }
            profile
                .preferences
                .validate()
                .map_err(CommandError::Refused)?;
            let id = profile_doc_id(&profile.principal);
            if put_if_changed(couch, DB_USERS, &id, profile).await? {
                info!(principal = %profile.principal, "profile written");
            }
        }
        CommandBody::CommentUpsert(comment) => {
            comment.validate().or_else(refuse)?;
            if comment.author != issuer {
                return refuse("a comment is written by its author");
            }
            let id = comment_doc_id(&comment.comment_id);
            let mut comment = comment.clone();
            if let Some(stored) = couch.get::<CommentDoc>(DB_COLLAB, &id).await? {
                // D38: edits by the author only, on the same target
                if stored.doc.author != issuer || stored.doc.target != comment.target {
                    return refuse("only its author edits a comment");
                }
                comment.at = stored.doc.at;
                comment.edited_at = comment.edited_at.or(Some(command.issued_at));
            }
            if put_if_changed(couch, DB_COLLAB, &id, &comment).await? {
                info!(comment_id = %comment.comment_id, target = %comment.target, "comment written");
            }
        }
        CommandBody::CommentDelete { comment_id } => {
            // author or moderator: authorized by api
            if delete_doc(couch, DB_COLLAB, &comment_doc_id(comment_id)).await? {
                info!(comment_id = %comment_id, "comment deleted");
            }
        }
        CommandBody::ViewUpsert(view) => {
            view.validate().or_else(refuse)?;
            let id = view_doc_id(&view.view_id);
            if let Some(stored) = couch
                .get::<regencylib::collab::SavedView>(DB_COLLAB, &id)
                .await?
                && stored.doc.owner != view.owner
            {
                // a shared view edited by another sharer keeps its owner
                let mut view = view.clone();
                view.owner = stored.doc.owner;
                put_if_changed(couch, DB_COLLAB, &id, &view).await?;
                info!(view_id = %view.view_id, "view written");
                return Ok(());
            }
            if put_if_changed(couch, DB_COLLAB, &id, view).await? {
                info!(view_id = %view.view_id, "view written");
            }
        }
        CommandBody::ViewDelete { view_id } => {
            if delete_doc(couch, DB_COLLAB, &view_doc_id(view_id)).await? {
                info!(view_id = %view_id, "view deleted");
            }
        }
        CommandBody::SubscriptionUpsert(subscription) => {
            subscription.validate().or_else(refuse)?;
            let id = subscription_doc_id(&subscription.subscription_id);
            if put_if_changed(couch, DB_COLLAB, &id, subscription).await? {
                info!(subscription_id = %subscription.subscription_id, "subscription written");
            }
        }
        CommandBody::SubscriptionDelete { subscription_id } => {
            if delete_doc(couch, DB_COLLAB, &subscription_doc_id(subscription_id)).await? {
                info!(subscription_id = %subscription_id, "subscription deleted");
            }
        }
        CommandBody::SubscriptionTest { subscription_id } => {
            // D39: api checked notification.manage
            let test = regencylib::collab::SubscriptionTest {
                kind: "subscription_test".to_string(),
                subscription_id: subscription_id.clone(),
                requested_by: issuer.to_string(),
                at: command.issued_at,
                command_id: command.command_id.clone(),
            };
            let id = regencylib::collab::subscription_test_doc_id(subscription_id);
            if put_if_changed(couch, DB_COLLAB, &id, &test).await? {
                info!(subscription_id = %subscription_id, "test message requested");
            }
        }
        CommandBody::ApprovalRequest(approval) => {
            if approval.requested_by != issuer {
                return refuse("an approval is requested by its requester");
            }
            let id = approval_doc_id(&approval.approval_id);
            // created once: a redelivery finds it there (possibly decided)
            if couch.get::<Value>(DB_COLLAB, &id).await?.is_none() {
                couch
                    .put(DB_COLLAB, &Stored::new(id.clone(), approval.as_ref()))
                    .await?;
                info!(approval_id = %approval.approval_id, "approval requested");
            }
        }
        CommandBody::ApprovalDecide {
            approval_id,
            decision,
        } => {
            if decision.by != issuer {
                return refuse("a decision is made by its issuer");
            }
            let id = approval_doc_id(approval_id);
            let Some(stored) = couch.get::<ApprovalDoc>(DB_COLLAB, &id).await? else {
                return refuse("no such approval request");
            };
            let (rev, mut doc) = (stored.rev, stored.doc);
            if doc.decision.as_ref() == Some(decision) {
                return Ok(());
            }
            doc.decide(decision.clone())
                .map_err(CommandError::Refused)?;
            let mut stored = Stored::new(id, doc);
            stored.rev = rev;
            couch.put(DB_COLLAB, &stored).await?;
            info!(approval_id = %approval_id, status = decision.status.as_str(), "approval decided");
        }
        CommandBody::PolicyUpsert(policy) => {
            Authorizer::validate_policy(&policy.policy_id, &policy.text)
                .map_err(|e| CommandError::Refused(e.to_string()))?;
            let stored = stored_owner::<PolicyDoc>(
                couch,
                DB_POLICIES,
                &policy_doc_id(&policy.policy_id),
                |p| p.source.clone(),
            )
            .await?;
            git_owned(issuer, policy.source.as_deref(), stored.as_ref())?;
            known_source(couch, policy.source.as_deref()).await?;
            if put_if_changed(
                couch,
                DB_POLICIES,
                &policy_doc_id(&policy.policy_id),
                policy,
            )
            .await?
            {
                info!(policy_id = %policy.policy_id, "policy written");
            }
        }
        CommandBody::PolicyDelete { policy_id } => {
            let stored =
                stored_owner::<PolicyDoc>(couch, DB_POLICIES, &policy_doc_id(policy_id), |p| {
                    p.source.clone()
                })
                .await?;
            git_owned(issuer, stored.clone().flatten().as_deref(), stored.as_ref())?;
            if delete_doc(couch, DB_POLICIES, &policy_doc_id(policy_id)).await? {
                info!(policy_id = %policy_id, "policy deleted");
            }
        }
        CommandBody::ConfigSet {
            service,
            pool,
            settings,
        } => {
            // D21 structural rules (api validated the content)
            if !regencylib::central::SERVICES.contains(&service.as_str()) {
                return refuse(format!("unknown service {service}"));
            }
            if pool.is_some() && service != "runner" {
                return refuse("only runner configurations have a pool");
            }
            let table = regencylib::central::json_to_table(settings).or_else(refuse)?;
            let local_only = regencylib::central::bootstrap_keys_in(&table);
            if !local_only.is_empty() {
                return refuse(format!(
                    "local-only keys cannot be set centrally: {}",
                    local_only.join(", ")
                ));
            }
            let id = regencylib::central::config_doc_id(service, pool.as_deref());
            if settings.is_empty() {
                if delete_doc(couch, DB_CONFIG, &id).await? {
                    info!(doc_id = %id, "central configuration removed");
                }
            } else {
                let doc = regencylib::central::ServiceConfigDoc {
                    kind: regencylib::central::CONFIG_DOC_TYPE.to_string(),
                    service: service.clone(),
                    pool: pool.clone(),
                    settings: settings.clone(),
                    updated_by: issuer.to_string(),
                    updated_at: Some(command.issued_at),
                };
                if put_if_changed(couch, DB_CONFIG, &id, &doc).await? {
                    info!(doc_id = %id, "central configuration written");
                }
            }
        }
    }
    Ok(())
}

fn command_key(command: &Command) -> String {
    match &command.body {
        CommandBody::SettingsSet { key, .. } => key.clone(),
        _ => String::new(),
    }
}

/// D8 manual host deletion: host doc (and its pin) + its jobs and reports in
/// every retained database.
async fn delete_host(couch: &Couch, host_id: &str) -> Result<(), CouchError> {
    let mut removed = 0usize;
    for db in couch.all_dbs().await? {
        if !(db.starts_with(JOBS_PREFIX) || db.starts_with(OUTCOMES_PREFIX)) {
            continue;
        }
        loop {
            let rows = couch
                .view::<Value, Value>(
                    &db,
                    "regency",
                    "by_host",
                    &[
                        ("startkey", json!([host_id])),
                        ("endkey", json!([host_id, {}])),
                        ("include_docs", json!(true)),
                        ("limit", json!(500)),
                    ],
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            let deletions: Vec<Value> = rows
                .iter()
                .filter_map(|row| row.doc.as_ref())
                .map(|doc| json!({ "_id": doc["_id"], "_rev": doc["_rev"], "_deleted": true }))
                .collect();
            removed += deletions.len();
            couch.bulk_docs(&db, deletions).await?;
        }
    }
    delete_doc(couch, DB_STATE, &host_doc_id(host_id)).await?;
    delete_doc(couch, DB_ORDERS, &pause_doc_id(host_id)).await?;
    info!(host_id, removed, "host deleted");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_schedules_and_policies_are_sourcesyncs_only() {
        let git = Some("git".to_string());
        // sourcesync: new or its own, never a user's
        assert!(git_owned(SOURCESYNC, Some("git"), None).is_ok());
        assert!(git_owned(SOURCESYNC, Some("git"), Some(&git)).is_ok());
        assert!(git_owned(SOURCESYNC, Some("git"), Some(&None)).is_err());
        assert!(git_owned(SOURCESYNC, None, None).is_err());
        // users: theirs only
        assert!(git_owned("User::\"alice\"", None, Some(&None)).is_ok());
        assert!(git_owned("User::\"alice\"", None, None).is_ok());
        assert!(git_owned("User::\"alice\"", None, Some(&git)).is_err());
        assert!(git_owned("User::\"alice\"", Some("git"), None).is_err());
    }
}
