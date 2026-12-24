//! D38: collaborative teamwork RPCs: activity stream, comments, saved
//! views, notification subscriptions, Apply approvals during a change
//! freeze and the concurrent Apply warning.

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use chrono::Utc;
use regencylib::collab::{
    APPROVAL_TTL_HOURS, ApprovalDecision, ApprovalDoc, ApprovalStatus, CHANGE_FREEZE_KEY,
    ChangeFreeze, CommentDoc, CommentTarget, Delivery, EventKind, SavedView, SubscriptionDoc,
    ViewScope, check_id,
};
use regencylib::messages::{Command, CommandBody, RunCommand};
use regencylib::model::{AuditOutcome, DB_SETTINGS, SETTINGS_DOC_ID, SettingsDoc};
use regencylib::policy::Resource;
use regencylib::proto as api;
use regencylib::selector::{DefaultPools, resolve_with_agents};
use regencylib::topology::EX_COMMANDS;
use regent_sdk::task::Mode;
use tokio::sync::{broadcast, mpsc};
use tonic::{Request, Response, Status};
use tracing::{Instrument, info};

use crate::activity::Entry as ActivityEntry;

/// D47: how an Apply's caller may run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyPath {
    /// `apply.unattended` on every host
    Unattended,
    /// `apply.request` (on the hosts `apply.unattended` does not cover)
    Request,
}

/// D47: what [`Api::gate_apply`] decided.
pub(crate) enum Gate {
    /// Publish the run; the audit log notes this.
    Run(String),
    Answered(Response<api::Accepted>),
}
use crate::api::{Api, EventStream, Pipe, internal, require, rpc_span, until_shutdown};
use crate::audit::Entry;
use crate::auth::Caller;
use crate::convert::{mode_to, ms, runbook_version_to};

/// The activity stream is sent in batches at most this often.
const ACTIVITY_FLUSH: Duration = Duration::from_millis(500);

fn activity_message(entry: &ActivityEntry) -> api::ActivityEntry {
    let mut message = api::ActivityEntry::new();
    let event = &entry.event;
    message.set_id(event.id.as_str());
    message.set_at(ms(event.at));
    message.set_principal(event.principal.as_str());
    message.set_action(event.action.as_str());
    message.set_target(event.target.as_str());
    message.set_detail(event.detail.as_str());
    message.set_command_id(event.command_id.as_str());
    if let Some(mode) = entry.mode {
        message.set_mode(mode_to(mode));
    }
    for (state, count) in &entry.jobs {
        message.jobs_mut().insert(state.as_str(), *count);
    }
    message.set_in_progress(entry.in_progress);
    message
}

fn activity_event(entry: &ActivityEntry) -> api::ActivityEvent {
    let mut event = api::ActivityEvent::new();
    event.set_upsert(activity_message(entry));
    event
}

fn view_message(view: &SavedView, principal: &str) -> api::SavedView {
    let mut message = api::SavedView::new();
    message.set_view_id(view.view_id.as_str());
    message.set_name(view.name.as_str());
    message.set_page(view.page.as_str());
    message.set_query(view.query.as_str());
    message.set_scope(view.scope.as_string());
    message.set_owner(view.owner.as_str());
    message.set_updated_at(ms(view.updated_at));
    message.set_mine(view.owner == principal);
    message
}

fn subscription_message(doc: &SubscriptionDoc) -> api::Subscription {
    let mut message = api::Subscription::new();
    message.set_subscription_id(doc.subscription_id.as_str());
    message.set_name(doc.name.as_str());
    message.set_updated_by(doc.updated_by.as_str());
    for event in &doc.events {
        message.events_mut().push(event.as_str());
    }
    message.set_selector(doc.selector.clone().unwrap_or_default());
    for assignment in &doc.assignments {
        message.assignments_mut().push(assignment.as_str());
    }
    for attribute in &doc.attributes {
        message.attributes_mut().push(attribute.as_str());
    }
    for address in &doc.delivery.email {
        message.email_mut().push(address.as_str());
    }
    for channel in &doc.delivery.channels {
        message.channels_mut().push(channel.as_str());
    }
    message.set_enabled(doc.enabled);
    message.set_updated_at(ms(doc.updated_at));
    message
}

fn freeze_message(freeze: Option<&ChangeFreeze>) -> api::ChangeFreeze {
    let mut message = api::ChangeFreeze::new();
    if let Some(freeze) = freeze {
        message.set_active(freeze.active_at(Utc::now()));
        message.set_reason(freeze.reason.as_str());
        message.set_until(freeze.until.unwrap_or(0));
        message.set_by(freeze.by.as_str());
        message.set_since(freeze.since);
    }
    message
}

/// "concurrent apply: web-01 (User::"bob"), …" (the web client asks the
/// user to confirm on this prefix).
pub const CONCURRENT_PREFIX: &str = "concurrent apply: ";

impl Api {
    /// The change freeze in force, if any.
    pub(crate) async fn change_freeze(&self) -> Result<Option<ChangeFreeze>, Status> {
        let settings = self
            .view
            .couch
            .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
            .await
            .map_err(internal)?
            .map(|s| s.doc)
            .unwrap_or_default();
        Ok(ChangeFreeze::from_value(
            settings.values.get(CHANGE_FREEZE_KEY),
        ))
    }

    /// Publish a command as `issued_by` (an approved run keeps its
    /// requester), without an audit entry.
    async fn publish_as(
        &self,
        issued_by: &str,
        command_id: &str,
        body: CommandBody,
        ticket: Option<String>,
    ) -> Result<(), Status> {
        let command = Command::new(command_id, issued_by, body).with_ticket(ticket);
        let publisher = self
            .publisher
            .wait(self.publish_wait)
            .await
            .ok_or_else(|| Status::unavailable("RabbitMQ unavailable, retry"))?;
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().map_err(internal)?,
            )
            .await
            .map_err(|e| Status::unavailable(format!("command not accepted, retry: {e}")))?;
        info!(
            command_id,
            kind = command.routing_key(),
            issued_by,
            "command accepted"
        );
        Ok(())
    }

    /// D38 / D47: whether an Apply runs at once (`Gate::Run`, with what the
    /// audit log adds) or is answered here (an approval request), or refused
    /// (concurrent Apply not confirmed).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn gate_apply(
        &self,
        caller: &Caller,
        command_id: &str,
        run: &RunCommand,
        hosts: &[String],
        path: ApplyPath,
        confirmed: bool,
        reason: &str,
    ) -> Result<Gate, Status> {
        if run.mode != Mode::Apply {
            return Ok(Gate::Run(String::new()));
        }
        // a retried request whose approval was already asked
        if self.view.collab.approval(command_id).is_some() {
            let mut accepted = api::Accepted::new();
            accepted.set_command_id(command_id);
            accepted.set_pending_approval(true);
            return Ok(Gate::Answered(Response::new(accepted)));
        }
        if !confirmed {
            let concurrent = self
                .activity
                .concurrent_applies(hosts, &caller.principal.display());
            if !concurrent.is_empty() {
                let mut parts: Vec<String> = concurrent
                    .iter()
                    .take(10)
                    .map(|c| format!("{} ({})", c.host_id, c.by))
                    .collect();
                if concurrent.len() > 10 {
                    parts.push(format!("and {} more", concurrent.len() - 10));
                }
                return Err(Status::failed_precondition(format!(
                    "{CONCURRENT_PREFIX}{}",
                    parts.join(", ")
                )));
            }
        }
        let freeze = self
            .change_freeze()
            .await?
            .filter(|f| f.active_at(Utc::now()));
        let reason: String = reason.trim().chars().take(1000).collect();
        let noted = |note: &str| match (note.is_empty(), reason.is_empty()) {
            (_, true) => note.to_string(),
            (true, false) => format!("comment: {reason}"),
            (false, false) => format!("{note}; comment: {reason}"),
        };
        let note = match (path, &freeze) {
            (ApplyPath::Unattended, None) => return Ok(Gate::Run(noted(""))),
            // the bootstrap admin is never exempt from a freeze
            (ApplyPath::Unattended, Some(_))
                if !caller.bootstrap
                    && self.may(
                        caller,
                        regencylib::policy::FREEZE_BYPASS,
                        &Resource::Settings,
                    ) =>
            {
                return Ok(Gate::Run(noted("change freeze bypassed (freeze.bypass)")));
            }
            (ApplyPath::Unattended, Some(_)) => "approval required: change freeze",
            (ApplyPath::Request, _) => "approval required: apply.request",
        };
        let note = noted(note);
        require(command_id, "command_id")?;
        let now = Utc::now();
        let approval = ApprovalDoc {
            kind: "approval".to_string(),
            approval_id: command_id.to_string(),
            requested_by: caller.principal.display(),
            requested_at: now,
            expires_at: now + chrono::Duration::hours(APPROVAL_TTL_HOURS),
            run: run.clone(),
            summary: run.command_target(),
            hosts: hosts.iter().take(1000).cloned().collect(),
            reason,
            freeze_reason: freeze.map(|f| f.reason).unwrap_or_default(),
            status: ApprovalStatus::Pending,
            decision: None,
            ticket: caller.ticket.clone(),
        };
        let mut accepted = self
            .publish_command_noted(
                caller,
                command_id,
                CommandBody::ApprovalRequest(Box::new(approval)),
                &note,
            )
            .await?
            .into_inner();
        accepted.set_pending_approval(true);
        Ok(Gate::Answered(Response::new(accepted)))
    }

    fn comment_resource(&self, target: &CommentTarget, host_id: &str) -> Resource {
        match target {
            CommentTarget::Host(id) => self.host_resource(id),
            CommentTarget::Job(_) => self.host_resource(host_id),
            CommentTarget::Assignment(id) => Resource::Assignment(id.clone()),
        }
    }

    fn may(&self, caller: &Caller, action: &str, resource: &Resource) -> bool {
        caller.bootstrap
            || self
                .view
                .authorizer()
                .is_authorized(&caller.principal, action, resource)
    }

    fn comment_message(&self, caller: &Caller, doc: &CommentDoc) -> Option<api::Comment> {
        let target = CommentTarget::parse(&doc.target).ok()?;
        let resource = self.comment_resource(&target, &doc.host_id);
        if !self.may(caller, "read", &resource) {
            return None;
        }
        let mine = doc.author == caller.principal.display();
        let mut message = api::Comment::new();
        message.set_comment_id(doc.comment_id.as_str());
        message.set_target(doc.target.as_str());
        message.set_host_id(doc.host_id.as_str());
        message.set_author(doc.author.as_str());
        message.set_at(ms(doc.at));
        message.set_edited_at(doc.edited_at.map(ms).unwrap_or(0));
        message.set_text(doc.text.as_str());
        message.set_mine(mine);
        message.set_can_delete(
            (mine && self.may(caller, "comment.write", &resource))
                || self.may(caller, "comment.moderate", &resource),
        );
        Some(message)
    }

    pub(crate) async fn tw_watch_activity(
        &self,
        request: Request<api::WatchActivityRequest>,
    ) -> Result<Response<EventStream<api::ActivityEvent>>, Status> {
        let span = rpc_span("WatchActivity");
        let caller = self.caller(&request).instrument(span.clone()).await?;
        self.allow(&caller, "activity.read", &Resource::Settings)?;
        let hours = match request.get_ref().since_hours() {
            0 => crate::activity::KEEP_HOURS,
            h => i64::from(h).min(crate::activity::KEEP_HOURS),
        };
        let since = Utc::now() - chrono::Duration::hours(hours);
        let (tx, rx) = mpsc::channel::<Result<api::ActivityEvent, Status>>(256);
        let hub = self.activity.clone();
        tokio::spawn(until_shutdown(
            self.shutdown.clone(),
            async move {
                let mut changes = hub.changes.subscribe();
                for entry in hub.entries_since(since) {
                    if tx.send(Ok(activity_event(&entry))).await.is_err() {
                        return;
                    }
                }
                let mut done = api::ActivityEvent::new();
                done.set_snapshot_done(true);
                if tx.send(Ok(done)).await.is_err() {
                    return;
                }
                let mut waiting: Vec<String> = Vec::new();
                let mut flush = tokio::time::interval(ACTIVITY_FLUSH);
                loop {
                    tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        change = changes.recv() => match change {
                            Ok(id) => if !waiting.contains(&id) { waiting.push(id) },
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                waiting = hub.entries_since(since).into_iter().map(|e| e.event.id).collect();
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        },
                        _ = flush.tick(), if !waiting.is_empty() => {
                            for id in std::mem::take(&mut waiting) {
                                if let Some(entry) = hub.get(&id)
                                    && tx.send(Ok(activity_event(&entry))).await.is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            .instrument(span),
        ));
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }

    pub(crate) async fn tw_list_comments(
        &self,
        request: Request<api::ListCommentsRequest>,
    ) -> Result<Response<api::ListCommentsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let targets: HashSet<String> =
                message.targets().iter().map(|t| t.to_string()).collect();
            let prefix = message.target_prefix().to_string();
            if targets.is_empty() && prefix.is_empty() {
                return Err(Status::invalid_argument(
                    "targets or target_prefix is required",
                ));
            }
            let mut docs: Vec<CommentDoc> = self
                .view
                .collab
                .comments()
                .into_iter()
                .filter(|c| {
                    targets.contains(&c.target)
                        || (!prefix.is_empty() && c.target.starts_with(&prefix))
                })
                .collect();
            docs.sort_by(|a, b| (a.at, &a.comment_id).cmp(&(b.at, &b.comment_id)));
            let mut response = api::ListCommentsResponse::new();
            for doc in &docs {
                if let Some(comment) = self.comment_message(&caller, doc) {
                    response.comments_mut().push(comment);
                }
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListComments"))
        .await
        .pipe(|r| self.done("ListComments", started, r))
    }

    pub(crate) async fn tw_upsert_comment(
        &self,
        request: Request<api::UpsertCommentRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let comment_id = message.comment_id().to_string();
            check_id(&comment_id, "comment").map_err(Status::invalid_argument)?;
            let target = CommentTarget::parse(&message.target().to_string())
                .map_err(Status::invalid_argument)?;
            let host_id = match &target {
                CommentTarget::Job(job_id) => match self.view.collab.comment(&comment_id) {
                    Some(existing) => existing.host_id,
                    None => self
                        .find_job(job_id)
                        .await?
                        .map(|job| job.host_id)
                        .ok_or_else(|| Status::not_found(format!("no job {job_id}")))?,
                },
                _ => String::new(),
            };
            let principal = caller.principal.display();
            let existing = self.view.collab.comment(&comment_id);
            if let Some(existing) = &existing
                && (existing.author != principal || existing.target != target.as_string())
            {
                return Err(Status::permission_denied("only its author edits a comment"));
            }
            self.allow(
                &caller,
                "comment.write",
                &self.comment_resource(&target, &host_id),
            )?;
            let now = Utc::now();
            let doc = CommentDoc {
                kind: "comment".to_string(),
                comment_id,
                target: target.as_string(),
                host_id,
                author: principal,
                at: existing.as_ref().map(|e| e.at).unwrap_or(now),
                edited_at: existing.is_some().then_some(now),
                text: message.text().to_string(),
            };
            doc.validate().map_err(Status::invalid_argument)?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::CommentUpsert(doc),
            )
            .await
        }
        .instrument(rpc_span("UpsertComment"))
        .await
        .pipe(|r| self.done("UpsertComment", started, r))
    }

    pub(crate) async fn tw_delete_comment(
        &self,
        request: Request<api::DeleteCommentRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let comment_id = message.comment_id().to_string();
            let doc = self
                .view
                .collab
                .comment(&comment_id)
                .ok_or_else(|| Status::not_found("no such comment"))?;
            let target = CommentTarget::parse(&doc.target).map_err(internal)?;
            let resource = self.comment_resource(&target, &doc.host_id);
            let action = if doc.author == caller.principal.display() {
                "comment.write"
            } else {
                "comment.moderate"
            };
            self.allow(&caller, action, &resource)?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::CommentDelete { comment_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteComment"))
        .await
        .pipe(|r| self.done("DeleteComment", started, r))
    }

    pub(crate) async fn tw_list_views(
        &self,
        request: Request<api::ListViewsRequest>,
    ) -> Result<Response<api::ListViewsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let page = request.get_ref().page().to_string();
            let principal = caller.principal.display();
            let mut views: Vec<SavedView> = self
                .view
                .collab
                .views()
                .into_iter()
                .filter(|v| page.is_empty() || v.page == page)
                .filter(|v| caller.bootstrap || v.visible_to(&principal, &caller.principal.groups))
                .collect();
            views.sort_by_key(|v| v.name.to_lowercase());
            let mut response = api::ListViewsResponse::new();
            for view in &views {
                response.views_mut().push(view_message(view, &principal));
            }
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListViews"))
        .await
        .pipe(|r| self.done("ListViews", started, r))
    }

    /// Who may change a view: its owner for a private one; for a shared
    /// one, its owner or anyone allowed `view.share` in its audience.
    fn may_change_view(&self, caller: &Caller, view: &SavedView) -> bool {
        let principal = caller.principal.display();
        if view.owner == principal || caller.bootstrap {
            return true;
        }
        view.scope.is_shared()
            && view.visible_to(&principal, &caller.principal.groups)
            && self.may(caller, "view.share", &Resource::Settings)
    }

    pub(crate) async fn tw_upsert_view(
        &self,
        request: Request<api::UpsertViewRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let wanted = message.view();
            let scope =
                ViewScope::parse(&wanted.scope().to_string()).map_err(Status::invalid_argument)?;
            let view = SavedView {
                kind: "view".to_string(),
                view_id: wanted.view_id().to_string(),
                name: wanted.name().to_string().trim().to_string(),
                page: wanted.page().to_string(),
                query: wanted
                    .query()
                    .to_string()
                    .trim_start_matches('?')
                    .to_string(),
                scope: scope.clone(),
                owner: caller.principal.display(),
                updated_at: Utc::now(),
            };
            view.validate().map_err(Status::invalid_argument)?;
            if let Some(existing) = self.view.collab.view(&view.view_id)
                && !self.may_change_view(&caller, &existing)
            {
                return Err(self.refused(&caller, "view.share", view.name.clone()));
            }
            if scope.is_shared() {
                self.allow(&caller, "view.share", &Resource::Settings)?;
                if let ViewScope::Group(group) = &scope
                    && !caller.bootstrap
                    && !caller.principal.groups.contains(group)
                {
                    return Err(Status::permission_denied(format!(
                        "you are not a member of group {group}"
                    )));
                }
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::ViewUpsert(view),
            )
            .await
        }
        .instrument(rpc_span("UpsertView"))
        .await
        .pipe(|r| self.done("UpsertView", started, r))
    }

    pub(crate) async fn tw_delete_view(
        &self,
        request: Request<api::DeleteViewRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let view_id = message.view_id().to_string();
            let Some(existing) = self.view.collab.view(&view_id) else {
                return Err(Status::not_found("no such view"));
            };
            if !self.may_change_view(&caller, &existing) {
                return Err(self.refused(&caller, "view.share", existing.name));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::ViewDelete { view_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteView"))
        .await
        .pipe(|r| self.done("DeleteView", started, r))
    }

    pub(crate) async fn tw_list_subscriptions(
        &self,
        request: Request<api::ListSubscriptionsRequest>,
    ) -> Result<Response<api::ListSubscriptionsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "notification.manage", &Resource::Settings)?;
            let mut docs = self.view.collab.subscriptions();
            docs.sort_by(|a, b| a.name.cmp(&b.name));
            let mut response = api::ListSubscriptionsResponse::new();
            for doc in &docs {
                response.subscriptions_mut().push(subscription_message(doc));
            }
            // what the notifiers advertise (D25's instance status)
            let mut channels = BTreeSet::new();
            let mut email = false;
            let mut running = false;
            for instance in self.view.instances() {
                if instance.service != "notifier"
                    || Utc::now() - instance.at > chrono::Duration::minutes(2)
                {
                    continue;
                }
                running = true;
                if let Some(names) = instance.advertised.get("channels") {
                    channels.extend(names.split(',').filter(|n| !n.is_empty()).map(String::from));
                }
                email |= instance
                    .advertised
                    .get("email")
                    .is_some_and(|v| v == "true");
            }
            for channel in channels {
                response.channels_mut().push(channel);
            }
            response.set_email_available(email);
            response.set_notifier_running(running);
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListSubscriptions"))
        .await
        .pipe(|r| self.done("ListSubscriptions", started, r))
    }

    pub(crate) async fn tw_upsert_subscription(
        &self,
        request: Request<api::UpsertSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "notification.manage", &Resource::Settings)?;
            let message = request.get_ref();
            let wanted = message.subscription();
            let mut events = BTreeSet::new();
            for name in wanted.events().iter() {
                let name = name.to_string();
                events
                    .insert(EventKind::parse(&name).ok_or_else(|| {
                        Status::invalid_argument(format!("unknown event {name}"))
                    })?);
            }
            let selector =
                Some(wanted.selector().to_string().trim().to_string()).filter(|s| !s.is_empty());
            let doc = SubscriptionDoc {
                kind: "subscription".to_string(),
                subscription_id: wanted.subscription_id().to_string(),
                name: wanted.name().to_string().trim().to_string(),
                updated_by: caller.principal.display(),
                events,
                selector,
                assignments: wanted.assignments().iter().map(|a| a.to_string()).collect(),
                attributes: wanted
                    .attributes()
                    .iter()
                    .map(|a| a.to_string().trim().to_string())
                    .filter(|a| !a.is_empty())
                    .collect(),
                delivery: Delivery {
                    email: wanted
                        .email()
                        .iter()
                        .map(|a| a.to_string().trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect(),
                    channels: wanted.channels().iter().map(|c| c.to_string()).collect(),
                },
                enabled: wanted.enabled(),
                updated_at: Utc::now(),
            };
            doc.validate().map_err(Status::invalid_argument)?;
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::SubscriptionUpsert(doc),
            )
            .await
        }
        .instrument(rpc_span("UpsertSubscription"))
        .await
        .pipe(|r| self.done("UpsertSubscription", started, r))
    }

    pub(crate) async fn tw_delete_subscription(
        &self,
        request: Request<api::DeleteSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "notification.manage", &Resource::Settings)?;
            let message = request.get_ref();
            let subscription_id = message.subscription_id().to_string();
            if self.view.collab.subscription(&subscription_id).is_none() {
                return Err(Status::not_found("no such notification rule"));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::SubscriptionDelete { subscription_id },
            )
            .await
        }
        .instrument(rpc_span("DeleteSubscription"))
        .await
        .pipe(|r| self.done("DeleteSubscription", started, r))
    }

    pub(crate) async fn tw_test_subscription(
        &self,
        request: Request<api::TestSubscriptionRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "notification.manage", &Resource::Settings)?;
            let message = request.get_ref();
            let subscription_id = message.subscription_id().to_string();
            if self.view.collab.subscription(&subscription_id).is_none() {
                return Err(Status::not_found("no such notification rule"));
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::SubscriptionTest { subscription_id },
            )
            .await
        }
        .instrument(rpc_span("TestSubscription"))
        .await
        .pipe(|r| self.done("TestSubscription", started, r))
    }

    /// Hosts a run selects now, and whether `caller` may approve it on all
    /// of them.
    fn may_approve(&self, caller: &Caller, run: &RunCommand) -> (Vec<String>, bool) {
        let (hostdefs, assignment_defs) = self.view.hostdefs();
        let resolution = resolve_with_agents(
            &run.selector,
            &hostdefs,
            &self.view.agents(),
            &assignment_defs,
            &DefaultPools::default(),
            None,
        );
        let hosts: Vec<String> = resolution.targets.into_iter().map(|t| t.host_id).collect();
        let allowed = caller.bootstrap
            || hosts
                .iter()
                .all(|h| self.may(caller, "apply.approve", &self.host_resource(h)));
        (hosts, allowed)
    }

    pub(crate) async fn tw_list_approvals(
        &self,
        request: Request<api::ListApprovalsRequest>,
    ) -> Result<Response<api::ListApprovalsResponse>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            self.allow(&caller, "activity.read", &Resource::Settings)?;
            let include_closed = request.get_ref().include_closed();
            let principal = caller.principal.display();
            let now = Utc::now();
            let mut docs: Vec<ApprovalDoc> = self
                .view
                .collab
                .approvals()
                .into_iter()
                .filter(|a| {
                    a.is_open_at(now)
                        || (include_closed && now - a.requested_at < chrono::Duration::days(7))
                })
                .collect();
            docs.sort_by_key(|d| std::cmp::Reverse(d.requested_at));
            let assignments = self.view.assignments();
            let mut response = api::ListApprovalsResponse::new();
            for doc in docs {
                let mut message = api::Approval::new();
                let open = doc.is_open_at(now);
                let status = if doc.status == ApprovalStatus::Pending && !open {
                    "expired"
                } else {
                    doc.status.as_str()
                };
                let can_decide =
                    open && doc.requested_by != principal && self.may_approve(&caller, &doc.run).1;
                message.set_approval_id(doc.approval_id.as_str());
                message.set_requested_by(doc.requested_by.as_str());
                message.set_requested_at(ms(doc.requested_at));
                message.set_expires_at(ms(doc.expires_at));
                message.set_summary(doc.summary.as_str());
                for host in &doc.hosts {
                    message.hosts_mut().push(host.as_str());
                }
                message.set_reason(doc.reason.as_str());
                message.set_freeze_reason(doc.freeze_reason.as_str());
                message.set_status(status);
                if let Some(decision) = &doc.decision {
                    message.set_decided_by(decision.by.as_str());
                    message.set_decided_at(ms(decision.at));
                    message.set_note(decision.note.as_str());
                }
                message.set_mode(mode_to(doc.run.mode));
                message.set_can_decide(can_decide);
                let mine = doc.requested_by == principal;
                message.set_mine(mine);
                for (index, runbook) in doc.run.runbooks.iter().enumerate() {
                    let mut entry = api::ApprovalRunbook::new();
                    entry.set_name(runbook.name.as_str());
                    if let Some(version) = doc.run.runbook_versions.get(index) {
                        entry.set_version(runbook_version_to(version));
                    }
                    if open && (mine || can_decide) {
                        entry.set_definition_yaml(
                            yaml_serde::to_string(runbook)
                                .map_err(|e| Status::internal(e.to_string()))?,
                        );
                    }
                    entry.set_changed(
                        assignments
                            .runbooks()
                            .get(&runbook.name)
                            .ok()
                            .is_none_or(|current| current != runbook),
                    );
                    message.runbooks_mut().push(entry);
                }
                response.approvals_mut().push(message);
            }
            response.set_freeze(freeze_message(self.change_freeze().await?.as_ref()));
            Ok(Response::new(response))
        }
        .instrument(rpc_span("ListApprovals"))
        .await
        .pipe(|r| self.done("ListApprovals", started, r))
    }

    pub(crate) async fn tw_decide_approval(
        &self,
        request: Request<api::DecideApprovalRequest>,
    ) -> Result<Response<api::Accepted>, Status> {
        let started = Instant::now();
        async {
            let caller = self.caller(&request).await?;
            let message = request.get_ref();
            let approval_id = message.approval_id().to_string();
            let note: String = message.note().to_string().chars().take(1000).collect();
            let doc = self
                .view
                .collab
                .approval(&approval_id)
                .ok_or_else(|| Status::not_found("no such approval request"))?;
            if !doc.is_open_at(Utc::now()) {
                return Err(Status::failed_precondition(format!(
                    "this request is {}",
                    if doc.status == ApprovalStatus::Pending {
                        "expired"
                    } else {
                        doc.status.as_str()
                    }
                )));
            }
            let principal = caller.principal.display();
            let status = match message.decision().to_string().as_str() {
                "approve" => ApprovalStatus::Approved,
                "reject" => ApprovalStatus::Rejected,
                "withdraw" => ApprovalStatus::Withdrawn,
                other => {
                    return Err(Status::invalid_argument(format!(
                        "decision must be approve, reject or withdraw, not {other:?}"
                    )));
                }
            };
            let decision = ApprovalDecision {
                status,
                by: principal.clone(),
                at: Utc::now(),
                note,
            };
            // four eyes, and only the requester withdraws
            let mut check = doc.clone();
            check
                .decide(decision.clone())
                .map_err(Status::failed_precondition)?;
            if status != ApprovalStatus::Withdrawn {
                let (hosts, allowed) = self.may_approve(&caller, &doc.run);
                if !allowed {
                    return Err(self.refused(&caller, "apply.approve", format!("{hosts:?}")));
                }
            }
            if status == ApprovalStatus::Approved {
                // the run itself, under its requester and its command id
                // (a retried approval republishes the same keys, D10)
                self.publish_as(
                    &doc.requested_by,
                    &approval_id,
                    CommandBody::Run(doc.run.clone()),
                    doc.ticket.clone(),
                )
                .await?;
                self.audit.record(Entry {
                    principal: principal.clone(),
                    via: caller.via.as_str(),
                    action: "run",
                    target: doc.run.command_target(),
                    outcome: AuditOutcome::Ok,
                    detail: format!("approved run of {}", doc.requested_by),
                    address: &caller.address,
                    command_id: &approval_id,
                });
            }
            self.publish_command(
                &caller,
                &message.command_id().to_string(),
                CommandBody::ApprovalDecide {
                    approval_id,
                    decision,
                },
            )
            .await
        }
        .instrument(rpc_span("DecideApproval"))
        .await
        .pipe(|r| self.done("DecideApproval", started, r))
    }
}
