//! CouchDB databases (D8): design documents, `_security` and roles, shared by
//! recorder (monthly databases) and `regencyctl init` (everything else).
//!
//! Roles (CouchDB users get them in `_users`):
//!
//! | Role | Gets |
//! |---|---|
//! | `regency_recorder` | admin of every regency database (only writer, D8); creating and dropping monthly databases needs CouchDB **server admin** (a CouchDB limitation) |
//! | `regency_api` | reads settings, users, policies, catalog, state, jobs, reports, audit (D37) |
//! | `regency_scheduler` | reads schedules, policies, catalog, state (agent channels, D51) |
//! | `regency_agent_gateway` | reads settings (deny list), state (pins, agents' labels), catalog and schedules (pauses): agents' desired states (D51) |
//! | `regency_sourcesync` | reads catalog, schedules, policies, settings |
//! | `regency_runner` | reads config, settings (run log limit, D24) |
//! | `regency_notifier` | reads collab (subscriptions), schedules (pauses, D45), state, catalog, settings, jobs (D38) |
//!
//! Every service role also reads `regency_config` (D21).

use serde_json::{Value, json};

use crate::couch::{Couch, CouchError};
use crate::model::{
    AUDIT_PREFIX, COMPLIANCE_PREFIX, DB_CATALOG, DB_COLLAB, DB_CONFIG, DB_ORDERS, DB_POLICIES,
    DB_SETTINGS, DB_STATE, DB_USERS, JOBS_PREFIX, OUTCOMES_PREFIX,
};

pub const ROLE_RECORDER: &str = "regency_recorder";
pub const ROLE_API: &str = "regency_api";
pub const ROLE_SCHEDULER: &str = "regency_scheduler";
pub const ROLE_AGENT_GATEWAY: &str = "regency_agent_gateway";
pub const ROLE_SOURCESYNC: &str = "regency_sourcesync";
pub const ROLE_RUNNER: &str = "regency_runner";
pub const ROLE_NOTIFIER: &str = "regency_notifier";

/// Reader roles of a database (D8 table).
pub fn reader_roles(db: &str) -> Vec<&'static str> {
    match db {
        // scheduler: D59 rollouts wait during a change freeze; sourcesync:
        // D66 size limit of runbooks' files
        DB_SETTINGS => vec![
            ROLE_API,
            ROLE_AGENT_GATEWAY,
            ROLE_RUNNER,
            ROLE_NOTIFIER,
            ROLE_SCHEDULER,
            ROLE_SOURCESYNC,
        ],
        // agent gateway: host pauses sent to agents (D51)
        DB_ORDERS => vec![
            ROLE_SCHEDULER,
            ROLE_API,
            ROLE_NOTIFIER,
            ROLE_SOURCESYNC,
            ROLE_AGENT_GATEWAY,
        ],
        DB_USERS => vec![ROLE_API],
        DB_POLICIES => vec![ROLE_API, ROLE_SCHEDULER, ROLE_SOURCESYNC],
        // agent gateway: agents' desired states (D23, D51)
        DB_CATALOG => vec![
            ROLE_SCHEDULER,
            ROLE_API,
            ROLE_SOURCESYNC,
            ROLE_NOTIFIER,
            ROLE_AGENT_GATEWAY,
        ],
        // scheduler: agent-based hosts and their channel (D51)
        DB_STATE => vec![ROLE_API, ROLE_AGENT_GATEWAY, ROLE_NOTIFIER, ROLE_SCHEDULER],
        DB_COLLAB => vec![ROLE_API, ROLE_NOTIFIER],
        DB_CONFIG => vec![
            ROLE_API,
            ROLE_SCHEDULER,
            ROLE_AGENT_GATEWAY,
            ROLE_SOURCESYNC,
            ROLE_RUNNER,
            ROLE_NOTIFIER,
        ],
        // scheduler: D50 on-change schedules look for their jobs
        db if db.starts_with(JOBS_PREFIX) => vec![ROLE_API, ROLE_NOTIFIER, ROLE_SCHEDULER],
        db if db.starts_with(OUTCOMES_PREFIX)
            || db.starts_with(AUDIT_PREFIX)
            || db.starts_with(COMPLIANCE_PREFIX) =>
        {
            vec![ROLE_API]
        }
        _ => vec![],
    }
}

/// `_security` of a database. Members can read; in CouchDB they could also
/// write documents, so readers' accounts must only be used by the services
/// that read (a `validate_doc_update` in [`design`] refuses non-recorder
/// writes as well).
pub fn security(db: &str) -> Value {
    json!({
        "admins": { "names": [], "roles": [ROLE_RECORDER] },
        "members": { "names": [], "roles": reader_roles(db) },
    })
}

const ONLY_RECORDER: &str = r#"function (newDoc, oldDoc, userCtx) {
  if (userCtx.roles.indexOf('_admin') === -1 && userCtx.roles.indexOf('regency_recorder') === -1) {
    throw({ forbidden: 'only regency recorder writes here' });
  }
}"#;

/// Design document (`_design/regency`) of a database.
pub fn design(db: &str) -> Value {
    let mut views = serde_json::Map::new();
    if db.starts_with(JOBS_PREFIX) {
        views.insert(
            "by_host".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job') emit([doc.host_id, doc.created_at], null); }" }),
        );
        views.insert(
            "by_origin".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job') emit([doc.origin, doc.created_at], null); }" }),
        );
        // newest first with descending=true: snapshots capped by a limit
        // keep the latest jobs
        views.insert(
            "by_created".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job') emit(doc.created_at, null); }" }),
        );
        views.insert(
            "by_state".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job') emit([doc.state, doc.created_at], null); }" }),
        );
        views.insert(
            "by_runbook".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job' && doc.runbook) emit([doc.runbook, doc.created_at], null); }" }),
        );
        // D34: REPL commands, apart from regular jobs
        views.insert(
            "repl_by_host".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job' && doc.repl) emit([doc.host_id, doc.created_at], null); }" }),
        );
        views.insert(
            "repl_by_session".into(),
            json!({ "map": "function (doc) { if (doc.type === 'job' && doc.repl) emit([doc.repl.session_id, doc.created_at], null); }" }),
        );
        // one row per (session, principal) with group=true: count, first and
        // last command (Unix ms)
        views.insert(
            "repl_sessions".into(),
            json!({
                "map": "function (doc) { if (doc.type === 'job' && doc.repl) emit([doc.repl.session_id, doc.repl.principal], Date.parse(doc.created_at)); }",
                "reduce": "_stats",
            }),
        );
    } else if db.starts_with(OUTCOMES_PREFIX) {
        views.insert(
            "by_host".into(),
            json!({ "map": "function (doc) { if (doc.type === 'report') emit([doc.host_id, doc.finished_at], null); }" }),
        );
        views.insert(
            "by_origin".into(),
            json!({ "map": "function (doc) { if (doc.type === 'report') emit([doc.origin, doc.finished_at], null); }" }),
        );
        // D34
        views.insert(
            "repl_by_host".into(),
            json!({ "map": "function (doc) { if (doc.type === 'report' && doc.repl) emit([doc.host_id, doc.finished_at], null); }" }),
        );
        views.insert(
            "repl_by_session".into(),
            json!({ "map": "function (doc) { if (doc.type === 'report' && doc.repl) emit([doc.repl.session_id, doc.finished_at], null); }" }),
        );
        // D41: raw REPL reports with kept output, for the fleet-wide search
        views.insert(
            "repl_raw".into(),
            json!({ "map": "function (doc) { if (doc.type === 'report' && doc.repl && doc.raw && doc.raw.kept_bytes > 0) emit(doc.finished_at, null); }" }),
        );
    } else if db.starts_with(COMPLIANCE_PREFIX) {
        // D49: trends of a host or of an assignment
        views.insert(
            "by_host".into(),
            json!({ "map": "function (doc) { if (doc.type === 'compliance_day') emit([doc.host_id, doc.day], null); }" }),
        );
        views.insert(
            "by_assignment".into(),
            json!({ "map": "function (doc) { if (doc.type === 'compliance_day') emit([doc.assignment, doc.day], null); }" }),
        );
    } else if db == DB_STATE {
        views.insert(
            "by_month".into(),
            json!({ "map": "function (doc) { if (doc.type === 'host') { if (doc.last_assess) emit(doc.last_assess.month, null); if (doc.last_apply && (!doc.last_assess || doc.last_apply.month !== doc.last_assess.month)) emit(doc.last_apply.month, null); } }" }),
        );
        // D30: also the months of the states per assignment (a new name, as
        // views are never changed in place, D20)
        views.insert(
            "by_month_v2".into(),
            json!({ "map": "function (doc) { if (doc.type === 'host') { var m = {}; if (doc.last_assess) m[doc.last_assess.month] = 1; if (doc.last_apply) m[doc.last_apply.month] = 1; if (doc.assignments) { for (var a in doc.assignments) { var o = doc.assignments[a].report; if (o) m[o.month] = 1; } } for (var k in m) emit(k, null); } }" }),
        );
    } else if db == DB_CATALOG {
        views.insert(
            "by_source".into(),
            json!({ "map": "function (doc) { if (doc.source_id) emit(doc.source_id, doc.revision); }" }),
        );
    }
    json!({
        "language": "javascript",
        "views": views,
        "validate_doc_update": ONLY_RECORDER,
    })
}

/// Create (if needed) a database with its design document and `_security`.
/// Idempotent; returns whether the database was created.
pub async fn ensure(couch: &Couch, db: &str) -> Result<bool, CouchError> {
    let created = couch.create_db(db).await?;
    couch.put_security(db, &security(db)).await?;
    couch.put_design(db, "regency", design(db)).await?;
    Ok(created)
}

/// The databases that are never rotated.
pub const STATIC: [&str; 8] = [
    DB_COLLAB,
    DB_CONFIG,
    DB_SETTINGS,
    DB_ORDERS,
    DB_USERS,
    DB_POLICIES,
    DB_CATALOG,
    DB_STATE,
];
