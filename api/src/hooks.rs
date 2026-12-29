//! D65: incoming webhooks. `ListHooks` / `UpsertHook` / `DeleteHook`
//! (Cedar `hook.manage`), and `POST /hooks/v1/{id}`: monitoring posts its
//! alerts with the hook's bearer token, and each firing alert's host gets
//! one runbook run per cooldown window, made as the principal who saved
//! the hook (RunNow's checks: `runbook.run`, D47 approvals, freeze, pause).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::Utc;
use regencylib::hooks::{
    CALLS_PER_MINUTE, HookDef, HookFormat, HookStats, HookValue, IgnoreReason, IgnoredBy,
    hook_doc_id,
};
use regencylib::labels::LabelSelector;
use regencylib::messages::{CommandBody, run_key};
use regencylib::model::DB_ORDERS;
use regencylib::policy::{HOOK_MANAGE, Principal, Resource};
use regencylib::selector::{DefaultPools, HostSelector, resolve_with_agents};
use serde_json::json;
use sha2::{Digest, Sha256};
use tonic::{Request, Status};
use tracing::{Instrument, info, warn};

use crate::api::Pipe;
use crate::api::{Api, internal, rpc_span};
use crate::auth::{Caller, Via};
use regencylib::proto;

/// Calls of each hook in the last minute, on this replica.
static CALLS: LazyLock<Mutex<HashMap<String, VecDeque<Instant>>>> = LazyLock::new(Default::default);
/// Command ids run by this replica, so a repeated alert is not run again
/// before its job is visible.
static RUN: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
const RUN_KEPT: Duration = Duration::from_secs(86_400);

pub fn router(api: Arc<Api>) -> Router {
    Router::new()
        .route("/{hook_id}", post(call))
        .with_state(api)
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn new_token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

fn hook_to(hook: &HookDef) -> proto::Hook {
    let mut message = proto::Hook::new();
    message.set_hook_id(hook.hook_id.as_str());
    message.set_runbook(hook.runbook.as_str());
    if !hook.inputs.is_empty() {
        message.set_inputs_json(serde_json::to_string(&hook.inputs).unwrap_or_default());
    }
    message.set_format(match hook.format {
        HookFormat::Alertmanager => "alertmanager",
        HookFormat::Generic => "generic",
    });
    message.set_host_from(hook.host_from.as_str());
    message.set_label_selector(hook.selector.to_string());
    message.set_cooldown_sec(hook.cooldown_sec);
    message.set_enabled(hook.enabled);
    message.set_description(hook.description.as_str());
    message.set_run_as(hook.run_as.as_str());
    message.set_last_call(
        hook.stats
            .last_call
            .map(|at| at.timestamp_millis())
            .unwrap_or_default(),
    );
    message.set_accepted(hook.stats.accepted);
    message.set_ignored(hook.stats.ignored);
    for (reason, ignored) in &hook.stats.ignored_by.0 {
        let mut alerts = proto::IgnoredAlerts::new();
        alerts.set_reason(reason.as_str());
        alerts.set_count(ignored.count);
        alerts.set_last_at(
            ignored
                .last
                .map(|at| at.timestamp_millis())
                .unwrap_or_default(),
        );
        for host in &ignored.hosts {
            alerts.hosts_mut().push(host.as_str());
        }
        alerts.set_detail(ignored.detail.as_str());
        message.ignored_by_mut().push(alerts);
    }
    message
}

/// Allowed now: at most [`CALLS_PER_MINUTE`] per hook on this replica.
fn within_rate(hook_id: &str) -> bool {
    let now = Instant::now();
    let mut calls = CALLS.lock().expect("calls");
    let recent = calls.entry(hook_id.to_string()).or_default();
    while recent
        .front()
        .is_some_and(|at| now.duration_since(*at) > Duration::from_secs(60))
    {
        recent.pop_front();
    }
    if recent.len() >= CALLS_PER_MINUTE {
        return false;
    }
    recent.push_back(now);
    true
}

/// First time this replica runs `command_id` (within a day).
fn first_run(command_id: &str) -> bool {
    let now = Instant::now();
    let mut run = RUN.lock().expect("runs");
    run.retain(|_, at| now.duration_since(*at) < RUN_KEPT);
    run.insert(command_id.to_string(), now).is_none()
}

impl Api {
    pub(crate) async fn h_list_hooks(
        &self,
        request: Request<proto::ListHooksRequest>,
    ) -> Result<tonic::Response<proto::ListHooksResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, HOOK_MANAGE, &Resource::Settings)?;
            let hooks = self
                .view
                .couch
                .all_docs_prefix::<HookDef>(DB_ORDERS, "hook:")
                .await
                .map_err(internal)?;
            let mut response = proto::ListHooksResponse::new();
            for stored in hooks {
                response.hooks_mut().push(hook_to(&stored.doc));
            }
            Ok(tonic::Response::new(response))
        }
        .instrument(rpc_span("ListHooks"))
        .await
        .pipe(|r| self.done("ListHooks", started, r))
    }

    pub(crate) async fn h_upsert_hook(
        &self,
        request: Request<proto::UpsertHookRequest>,
    ) -> Result<tonic::Response<proto::UpsertHookResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, HOOK_MANAGE, &Resource::Settings)?;
            let message = request.get_ref();
            let wanted = message.hook();
            let hook_id = wanted.hook_id().to_string();
            let stored = self
                .view
                .couch
                .get::<HookDef>(DB_ORDERS, &hook_doc_id(&hook_id))
                .await
                .map_err(internal)?;
            let selector_text = wanted.label_selector().to_string();
            if selector_text.trim().is_empty() {
                return Err(Status::invalid_argument(
                    "label_selector is required ({} for any host)",
                ));
            }
            let selector = LabelSelector::parse(selector_text.trim())
                .map_err(|e| Status::invalid_argument(format!("label_selector: {e}")))?;
            let inputs_json = wanted.inputs_json().to_string();
            let inputs: BTreeMap<String, HookValue> = if inputs_json.trim().is_empty() {
                BTreeMap::new()
            } else {
                serde_json::from_str(&inputs_json)
                    .map_err(|e| Status::invalid_argument(format!("inputs_json: {e}")))?
            };
            let runbook = wanted.runbook().to_string();
            let declared = self
                .view
                .assignments()
                .runbooks()
                .get(&runbook)
                .map_err(Status::failed_precondition)?
                .inputs
                .clone();
            if let Some(unknown) = inputs.keys().find(|name| !declared.contains_key(*name)) {
                return Err(Status::invalid_argument(format!(
                    "runbook {runbook} declares no input {unknown}"
                )));
            }
            let token = match &stored {
                Some(_) if !message.rotate_token() => None,
                _ => Some(new_token()),
            };
            let host_from = wanted.host_from().to_string();
            let format = match wanted.format().to_string().as_str() {
                "" | "alertmanager" => HookFormat::Alertmanager,
                "generic" => HookFormat::Generic,
                other => {
                    return Err(Status::invalid_argument(format!(
                        "format {other}: alertmanager or generic"
                    )));
                }
            };
            let hook = HookDef {
                hook_id,
                runbook,
                inputs,
                format,
                host_from: if host_from.trim().is_empty() {
                    match format {
                        HookFormat::Alertmanager => regencylib::hooks::DEFAULT_HOST_FROM.into(),
                        HookFormat::Generic => "/host".into(),
                    }
                } else {
                    host_from.trim().to_string()
                },
                selector,
                cooldown_sec: match wanted.cooldown_sec() {
                    0 => regencylib::hooks::DEFAULT_COOLDOWN_SEC,
                    seconds => seconds,
                },
                run_as: caller.principal.display(),
                run_as_groups: caller.principal.groups.clone(),
                enabled: wanted.enabled(),
                description: wanted.description().to_string(),
                token_hash: match (&token, &stored) {
                    (Some(token), _) => token_hash(token),
                    (None, Some(stored)) => stored.doc.token_hash.clone(),
                    (None, None) => unreachable!("a new hook gets a token"),
                },
                stats: HookStats::default(),
            };
            hook.validate().map_err(Status::invalid_argument)?;
            let accepted = self
                .publish_command(
                    &caller,
                    &message.command_id().to_string(),
                    CommandBody::HookUpsert(hook),
                )
                .await?
                .into_inner();
            let mut response = proto::UpsertHookResponse::new();
            response.set_accepted(accepted);
            if let Some(token) = token {
                response.set_token(token);
            }
            Ok(tonic::Response::new(response))
        }
        .instrument(rpc_span("UpsertHook"))
        .await
        .pipe(|r| self.done("UpsertHook", started, r))
    }

    pub(crate) async fn h_delete_hook(
        &self,
        request: Request<proto::DeleteHookRequest>,
    ) -> Result<tonic::Response<proto::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, HOOK_MANAGE, &Resource::Settings)?;
            let message = request.get_ref();
            let hook_id = message.hook_id().to_string();
            crate::api::require(&hook_id, "hook_id")?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::HookDelete { hook_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteHook"))
        .await
        .pipe(|r| self.done("DeleteHook", started, r))
    }

    /// Who a hook's runs are made as, as that principal is now (a local
    /// account's current groups; disabled refused).
    fn hook_caller(&self, hook: &HookDef) -> Result<Caller, Status> {
        let principal = Principal::parse(&hook.run_as)
            .ok_or_else(|| Status::permission_denied("unreadable run_as"))?;
        let mut caller = if self.view.user(&principal.name).is_some() {
            self.auth.local_caller(&principal.name, Via::Hook)?
        } else {
            let mut principal = principal;
            principal.groups = hook.run_as_groups.clone();
            Caller::new(principal, Via::Hook)
        };
        caller.pending = None;
        caller.ticket = Some(format!("hook:{}", hook.hook_id));
        Ok(caller)
    }
}

fn answer(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Keeps what a call did on its hook.
async fn count_call(api: &Api, hook: &HookDef, accepted: u64, ignored_by: IgnoredBy) {
    api.publish_quietly(
        &hook.run_as,
        format!("hook-called:{}:{}", hook.hook_id, rand::random::<u64>()),
        CommandBody::HookCalled {
            hook_id: hook.hook_id.clone(),
            at: Utc::now(),
            accepted,
            ignored: ignored_by.count(),
            ignored_by,
        },
    )
    .await;
}

/// A call with the right token that could not be read or run at all.
async fn count_refused(api: &Api, hook: &HookDef, reason: IgnoreReason, detail: &str) {
    let mut ignored = IgnoredBy::default();
    ignored.push(reason, Utc::now(), "", detail);
    count_call(api, hook, 0, ignored).await;
}

async fn call(
    State(api): State<Arc<Api>>,
    Path(hook_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !within_rate(&hook_id) {
        return answer(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "too many calls" }),
        );
    }
    let hook = match api
        .view
        .couch
        .get::<HookDef>(DB_ORDERS, &hook_doc_id(&hook_id))
        .await
    {
        Ok(Some(stored)) if stored.doc.enabled => stored.doc,
        Ok(_) => return answer(StatusCode::NOT_FOUND, json!({ "error": "no such hook" })),
        Err(e) => {
            warn!(hook_id = %hook_id, error = %e, "webhook not read");
            return answer(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": "retry later" }),
            );
        }
    };
    if bearer(&headers).is_none_or(|token| token_hash(token) != hook.token_hash) {
        return answer(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    }
    let payload: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(e) => {
            let problem = format!("not JSON: {e}");
            count_refused(&api, &hook, IgnoreReason::NotUnderstood, &problem).await;
            return answer(StatusCode::BAD_REQUEST, json!({ "error": problem }));
        }
    };
    let calls = match hook.alerts(&payload) {
        Ok(calls) => calls,
        Err(e) => {
            count_refused(&api, &hook, IgnoreReason::NotUnderstood, &e).await;
            return answer(StatusCode::BAD_REQUEST, json!({ "error": e }));
        }
    };
    let mut caller = match api.hook_caller(&hook) {
        Ok(caller) => caller,
        Err(status) => {
            warn!(hook_id = %hook_id, run_as = %hook.run_as, reason = status.message(), "webhook refused");
            count_refused(
                &api,
                &hook,
                IgnoreReason::PrincipalRefused,
                status.message(),
            )
            .await;
            return answer(
                StatusCode::FORBIDDEN,
                json!({ "error": "the hook's principal may not run it" }),
            );
        }
    };
    caller.address = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("webhook")
        .to_string();
    let now = Utc::now();
    let mut ignored = IgnoredBy::default();
    for _ in 0..calls.resolved {
        ignored.push(IgnoreReason::Resolved, now, "", "");
    }
    for _ in 0..calls.without_host {
        ignored.push(IgnoreReason::NoHost, now, "", "");
    }
    let (hostdefs, assignment_defs) = api.view.hostdefs();
    let agents = api.view.agents();
    let bounded: BTreeSet<String> = resolve_with_agents(
        &HostSelector {
            selector: Some(hook.selector.clone()),
            ..HostSelector::default()
        },
        &hostdefs,
        &agents,
        &assignment_defs,
        &DefaultPools::default(),
        None,
    )
    .targets
    .into_iter()
    .map(|target| target.host_id)
    .collect();
    let window = hook.window(Utc::now());
    let (mut accepted, mut deduplicated, mut pending) = (0u64, 0u64, 0u64);
    for alert in calls.by_host() {
        if !bounded.contains(&alert.host) {
            let known = agents.contains_key(&alert.host)
                || hostdefs.iter().any(|def| def.host_id == alert.host);
            let reason = if known {
                IgnoreReason::OutsideHosts
            } else {
                IgnoreReason::UnknownHost
            };
            info!(hook_id = %hook_id, host_id = %alert.host, reason = reason.as_str(), "webhook alert ignored");
            ignored.push(reason, now, &alert.host, "");
            continue;
        }
        let command_id = hook.command_id(&alert.host, window);
        let job_id = run_key(&command_id, &alert.host, None);
        let known = matches!(api.find_job(&job_id).await, Ok(Some(_)));
        if known || !first_run(&command_id) {
            deduplicated += 1;
            continue;
        }
        let mut request = proto::RunNowRequest::new();
        request.set_command_id(command_id.as_str());
        let mut selector = proto::HostSelector::new();
        selector.hosts_mut().push(alert.host.as_str());
        request.set_selector(selector);
        request.set_mode(proto::Mode::Apply);
        let mut run = proto::RunbookRun::new();
        run.set_name(hook.runbook.as_str());
        if !alert.inputs.is_empty() {
            run.set_inputs_json(serde_json::to_string(&alert.inputs).unwrap_or_default());
        }
        request.set_runbook(run);
        request.set_reason(format!("webhook {hook_id}"));
        match api.run_now_as(&caller, &request).await {
            Ok(answer) if answer.get_ref().pending_approval() => pending += 1,
            Ok(_) => accepted += 1,
            Err(status) => {
                RUN.lock().expect("runs").remove(&command_id);
                warn!(hook_id = %hook_id, host_id = %alert.host, reason = status.message(), "webhook run refused");
                ignored.push(IgnoreReason::RunRefused, now, &alert.host, status.message());
            }
        }
    }
    let (ignored, ignored_by) = (ignored.count(), ignored);
    count_call(&api, &hook, accepted + pending, ignored_by).await;
    info!(hook_id = %hook_id, accepted, pending, deduplicated, ignored, "webhook called");
    answer(
        StatusCode::ACCEPTED,
        json!({
            "accepted": accepted,
            "pending_approval": pending,
            "deduplicated": deduplicated,
            "ignored": ignored,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_tokens_are_read_and_hashed() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer abc ".parse().unwrap());
        assert_eq!(bearer(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(bearer(&headers), None);
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert_eq!(token_hash(&token).len(), 64);
        assert_ne!(token_hash(&token), token);
    }

    #[test]
    fn calls_are_limited_per_hook() {
        let id = format!("limit-{}", rand::random::<u32>());
        for _ in 0..CALLS_PER_MINUTE {
            assert!(within_rate(&id));
        }
        assert!(!within_rate(&id));
        assert!(within_rate(&format!("{id}-other")));
    }
}
