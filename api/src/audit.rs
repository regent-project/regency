//! D37: the audit log. api records who did what (logins, second factors,
//! every command accepted, every Cedar refusal) as `audit.record` commands;
//! recorder writes them to `regency_audit_YYYYMM`. D44: a command that
//! changes something is published only after its entry is (publisher
//! confirm); logins and refusals stay best effort (logged when they cannot
//! be published: the JSON logs keep them).

use std::time::Duration;

use regencylib::amqp::PublisherLink;
use regencylib::identity::ActorKind;
use regencylib::messages::{Command, CommandBody};
use regencylib::model::{AuditEvent, AuditOutcome};
use regencylib::policy::{Principal, PrincipalKind};
use regencylib::topology::EX_COMMANDS;
use tracing::{info, warn};

#[derive(Clone)]
pub struct Auditor {
    pub publisher: PublisherLink,
    pub wait: Duration,
    /// D54: the principals' kinds.
    pub view: std::sync::Arc<crate::view::View>,
}

/// What an audit entry says, before its id and time.
pub struct Entry<'a> {
    pub principal: String,
    pub via: &'a str,
    pub action: &'a str,
    pub target: String,
    pub outcome: AuditOutcome,
    pub detail: String,
    pub address: &'a str,
    pub command_id: &'a str,
}

/// D39: largest before / after kept in an entry.
const CHANGE_MAX: usize = 32 * 1024;

/// Pretty JSON of an item, cropped to [`CHANGE_MAX`].
pub fn snapshot(value: &impl serde::Serialize) -> Option<String> {
    let mut text = serde_json::to_string_pretty(value).ok()?;
    if text.len() > CHANGE_MAX {
        let mut end = CHANGE_MAX;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (cropped)");
    }
    Some(text)
}

impl Auditor {
    /// D54: empty when the principal is not one (a refused login's name).
    fn kind_of(&self, principal: &str) -> String {
        let Some(principal) = Principal::parse(principal) else {
            return String::new();
        };
        match principal.kind {
            PrincipalKind::User => ActorKind::Human,
            PrincipalKind::ServiceAccount => self
                .view
                .user(&principal.name)
                .map(|u| u.actor())
                .unwrap_or_default(),
        }
        .as_str()
        .to_string()
    }

    pub fn record(&self, entry: Entry<'_>) {
        self.record_change(entry, None, None);
    }

    /// D39: an entry with the item as it was and as it became. Best effort
    /// (logins, refusals).
    pub fn record_change(&self, entry: Entry<'_>, before: Option<String>, after: Option<String>) {
        let command = self.command(entry, before, after, None);
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.send(&command).await {
                warn!(error = %e, "audit entry not recorded");
            }
        });
    }

    /// D44: an entry of a command that changes something, stored (publisher
    /// confirm) before the command is published; an error means the command
    /// must not be.
    pub async fn record_command(
        &self,
        entry: Entry<'_>,
        before: Option<String>,
        after: Option<String>,
        ticket: Option<&str>,
    ) -> Result<(), String> {
        let command = self.command(entry, before, after, ticket);
        self.send(&command).await
    }

    fn command(
        &self,
        entry: Entry<'_>,
        before: Option<String>,
        after: Option<String>,
        ticket: Option<&str>,
    ) -> Command {
        let at = chrono::Utc::now();
        let kind = self.kind_of(&entry.principal);
        let event = AuditEvent {
            id: AuditEvent::new_id(at, rand::random()),
            at,
            principal: entry.principal,
            via: entry.via.to_string(),
            action: entry.action.to_string(),
            target: entry.target,
            outcome: entry.outcome,
            detail: entry.detail,
            address: entry.address.to_string(),
            command_id: entry.command_id.to_string(),
            before,
            after,
            kind,
            ticket: ticket.unwrap_or_default().to_string(),
        };
        info!(
            target: "regency::audit",
            principal = %event.principal,
            kind = %event.kind,
            via = %event.via,
            action = %event.action,
            audit_target = %event.target,
            outcome = event.outcome.as_str(),
            detail = %event.detail,
            address = %event.address,
            command_id = %event.command_id,
            ticket = %event.ticket,
            "audit"
        );
        Command::new(
            format!("audit:{}", event.id),
            "service:api",
            CommandBody::AuditRecord(event),
        )
    }

    async fn send(&self, command: &Command) -> Result<(), String> {
        let publisher = self
            .publisher
            .wait(self.wait)
            .await
            .ok_or_else(|| "RabbitMQ unavailable".to_string())?;
        let bytes = command.to_bytes().map_err(|e| e.to_string())?;
        publisher
            .publish_json(EX_COMMANDS, command.routing_key(), &bytes)
            .await
            .map_err(|e| e.to_string())
    }
}

/// D44: longest ticket kept.
const TICKET_MAX: usize = 200;

/// D44: the change reference of a request (metadata `regency-ticket`),
/// trimmed; empty = none.
pub fn ticket<T>(request: &tonic::Request<T>) -> Result<Option<String>, tonic::Status> {
    let Some(value) = request.metadata().get("regency-ticket") else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .map_err(|_| tonic::Status::invalid_argument("regency-ticket: printable ASCII only"))?
        .trim();
    if text.chars().count() > TICKET_MAX {
        return Err(tonic::Status::invalid_argument(format!(
            "regency-ticket: at most {TICKET_MAX} characters"
        )));
    }
    Ok((!text.is_empty()).then(|| text.to_string()))
}

/// The client's address, with `X-Forwarded-For` when a proxy set it.
pub fn address<T>(request: &tonic::Request<T>) -> String {
    let peer = request
        .remote_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();
    match request
        .metadata()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
    {
        Some(forwarded) if !forwarded.trim().is_empty() => {
            format!("{} (via {peer})", forwarded.trim())
        }
        _ => peer,
    }
}
