//! D55: `regencyctl mcp`, a Model Context Protocol server on stdio for AI
//! agents, signed in with the agent's own context (its token, its Cedar
//! rights, its audit entries). Read-only tools and Assess; Apply only
//! through the agent's rights (with `apply.request` only, it becomes an
//! approval request, D47). JSON-RPC 2.0, one message per line; logs never
//! go to stdout.

use std::io::Write as _;

use regency_client::api;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::Client;
use super::commands::{catalog, hosts, jobs, log_line, mode_name, start_run};
use super::{command_id, host_selector};

const PROTOCOL_VERSION: &str = "2025-06-18";
/// Hosts or jobs returned at most per call (agents' context is small).
const LIMIT: usize = 200;

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        },
    })
}

fn tools() -> Vec<Value> {
    let targets = json!({
        "assignments": { "type": "array", "items": { "type": "string" }, "description": "assignments (source/name): each runs on the hosts it selects" },
        "hosts": { "type": "array", "items": { "type": "string" }, "description": "host ids: each runs its assignments" },
        "selector": { "type": "string", "description": "label selector, e.g. {env=\"prod\", role=~\"web|api\"}" },
    });
    let mut apply = targets.clone();
    apply["reason"] =
        json!({ "type": "string", "description": "why: shown to the people asked to approve" });
    let mut runbook = apply.clone();
    runbook["runbook"] = json!({ "type": "string", "description": "the runbook's name" });
    runbook["inputs"] = json!({
        "type": "object",
        "description": "its inputs, name → value (string, number, bool, list of strings)"
    });
    vec![
        tool(
            "whoami",
            "The principal this server acts as, its groups and whether its Apply runs at once or as an approval request.",
            json!({}),
            &[],
        ),
        tool(
            "list_hosts",
            "Hosts with their compliance state (compliant, non_compliant, remediated, failed, error, unknown), assignments and labels.",
            json!({
                "selector": { "type": "string", "description": "label selector, e.g. {env=\"prod\"}" },
                "assignment": { "type": "string", "description": "only the hosts of this assignment (source/name)" },
                "state": { "type": "string", "description": "only hosts in this state, e.g. non_compliant" },
            }),
            &[],
        ),
        tool(
            "describe_host",
            "Everything known about one host: state per assignment, labels, last jobs, agent, pause.",
            json!({ "host_id": { "type": "string" } }),
            &["host_id"],
        ),
        tool(
            "list_assignments",
            "Assignments: label selector, priority and stack of desired states.",
            json!({}),
            &[],
        ),
        tool(
            "list_jobs",
            "Recent jobs (newest first), of a run or schedule (origin) or of some hosts.",
            json!({
                "origin": { "type": "string", "description": "a run's command id or a schedule id" },
                "host_id": { "type": "string" },
                "since_hours": { "type": "integer", "description": "default 24" },
            }),
            &[],
        ),
        tool(
            "get_run_log",
            "What a job did on its host, line by line (attributes, commands, output).",
            json!({ "job_id": { "type": "string" } }),
            &["job_id"],
        ),
        tool(
            "run_assess",
            "Assess hosts now (read-only compliance check). Returns the run's command id; follow it with list_jobs(origin).",
            targets,
            &[],
        ),
        tool(
            "run_apply",
            "Apply hosts' desired state (changes hosts). Allowed only by this principal's policies: with apply.request it waits for a person's approval.",
            apply,
            &["reason"],
        ),
        tool(
            "run_runbook",
            "Run a runbook on hosts (changes hosts, an Apply). Needs runbook.run besides the Apply rights; with apply.request it waits for a person's approval.",
            runbook,
            &["reason", "runbook"],
        ),
    ]
}

fn strings(arguments: &Value, key: &str) -> Vec<String> {
    arguments[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn string(arguments: &Value, key: &str) -> Option<String> {
    arguments[key]
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

async fn call(client: &mut Client, name: &str, arguments: &Value) -> anyhow::Result<Value> {
    Ok(match name {
        "whoami" => {
            let me = client
                .api
                .who_am_i(client.req(api::WhoAmIRequest {}))
                .await?
                .into_inner();
            serde_json::to_value(me)?
        }
        "list_hosts" => {
            let selector = host_selector(
                &[],
                &string(arguments, "assignment")
                    .into_iter()
                    .collect::<Vec<_>>(),
                string(arguments, "selector").as_deref(),
            );
            let state = string(arguments, "state");
            let all = hosts(client, selector).await?;
            let matching: Vec<Value> = all
                .iter()
                .filter(|h| state.as_ref().is_none_or(|s| &h.compliance == s))
                .map(|h| {
                    json!({
                        "host_id": h.host_id,
                        "state": h.compliance,
                        "assignments": h.assignments,
                        "labels": h.labels,
                        "engine": h.engine,
                        "paused": h.pause.as_ref().map(|p| p.reason.clone()),
                        "error": h.error,
                    })
                })
                .collect();
            let total = matching.len();
            json!({ "total": total, "hosts": matching.into_iter().take(LIMIT).collect::<Vec<_>>(), "truncated": total > LIMIT })
        }
        "describe_host" => {
            let id = string(arguments, "host_id").unwrap_or_default();
            match hosts(client, host_selector(std::slice::from_ref(&id), &[], None))
                .await?
                .into_iter()
                .next()
            {
                Some(host) => serde_json::to_value(host)?,
                None => anyhow::bail!("no host {id}"),
            }
        }
        "list_assignments" => {
            let items = catalog(client, "assignment").await?;
            json!(
                items
                    .into_iter()
                    .map(|(name, item)| json!({
                        "assignment": name,
                        "selector": item["selector"],
                        "priority": item["priority"],
                        "desired_states": item["desired_states"],
                    }))
                    .collect::<Vec<_>>()
            )
        }
        "list_jobs" => {
            let filter =
                match (string(arguments, "origin"), string(arguments, "host_id")) {
                    (Some(origin), _) => Some(api::watch_jobs_request::Filter::Origin(origin)),
                    (None, Some(host)) => Some(api::watch_jobs_request::Filter::Hosts(
                        host_selector(&[host], &[], None),
                    )),
                    (None, None) => None,
                };
            let since = arguments["since_hours"].as_u64().unwrap_or(24) as u32;
            let all = jobs(client, filter, since).await?;
            let total = all.len();
            json!({
                "total": total,
                "truncated": total > LIMIT,
                "jobs": all.into_iter().take(LIMIT).map(|j| json!({
                    "job_id": j.job_id,
                    "host_id": j.host_id,
                    "mode": mode_name(j.mode),
                    "state": j.state,
                    "result": j.compliance,
                    "error": j.error,
                    "origin": j.origin,
                })).collect::<Vec<_>>(),
            })
        }
        "get_run_log" => {
            let job_id = string(arguments, "job_id").unwrap_or_default();
            let log = client
                .api
                .get_run_log(client.req(api::GetRunLogRequest {
                    job_id: job_id.clone(),
                    month: String::new(),
                }))
                .await?
                .into_inner();
            if !log.found {
                anyhow::bail!("no run log kept for {job_id}");
            }
            Value::String(
                log.entries
                    .iter()
                    .map(log_line)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        "run_assess" | "run_apply" | "run_runbook" => {
            let selector = host_selector(
                &strings(arguments, "hosts"),
                &strings(arguments, "assignments"),
                string(arguments, "selector").as_deref(),
            );
            if selector.hosts.is_empty()
                && selector.assignments.is_empty()
                && selector.selector.is_empty()
            {
                anyhow::bail!("say which hosts: assignments, hosts or selector");
            }
            let apply = name != "run_assess";
            let runbook = string(arguments, "runbook").map(|name| api::RunbookRun {
                name,
                inputs_json: arguments
                    .get("inputs")
                    .filter(|inputs| !inputs.is_null())
                    .map(Value::to_string)
                    .unwrap_or_default(),
            });
            if name == "run_runbook" && runbook.is_none() {
                anyhow::bail!("say which runbook");
            }
            let request = api::RunNowRequest {
                command_id: command_id("mcp"),
                selector: Some(selector),
                mode: if apply {
                    api::Mode::Apply
                } else {
                    api::Mode::Assess
                } as i32,
                pool: String::new(),
                ad_hoc_yaml: String::new(),
                confirm_concurrent: false,
                reason: string(arguments, "reason").unwrap_or_default(),
                confirm_paused: false,
                waves: None,
                runbook,
            };
            let accepted = start_run(client, request, false).await?;
            json!({
                "command_id": accepted.command_id,
                "pending_approval": accepted.pending_approval,
                "note": if accepted.pending_approval {
                    "the Apply waits for a person's approval"
                } else {
                    "accepted: follow it with list_jobs(origin = command_id)"
                },
            })
        }
        other => anyhow::bail!("unknown tool {other}"),
    })
}

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// The first required argument missing or empty.
fn missing_argument(name: &str, arguments: &Value) -> Option<String> {
    let tool = tools().into_iter().find(|tool| tool["name"] == name)?;
    tool["inputSchema"]["required"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|required| {
            arguments[*required]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
        })
        .map(str::to_string)
}

/// One request's answer (`None` for notifications).
pub async fn handle(client: &mut Client, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    Some(match method {
        "initialize" => reply(
            &id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "regencyctl", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Fleet state and runs of a regency instance, as the signed-in principal. Prefer Assess; Apply changes hosts and may need a person's approval.",
            }),
        ),
        "ping" => reply(&id, json!({})),
        "tools/list" => reply(&id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let arguments = message["params"]["arguments"].clone();
            let arguments = if arguments.is_null() {
                json!({})
            } else {
                arguments
            };
            let answer = match missing_argument(name, &arguments) {
                Some(missing) => Err(anyhow::anyhow!("{missing} is required")),
                None => call(client, name, &arguments).await,
            };
            match answer {
                Ok(value) => {
                    let text = match value {
                        Value::String(text) => text,
                        other => serde_json::to_string_pretty(&other).unwrap_or_default(),
                    };
                    reply(
                        &id,
                        json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
                    )
                }
                Err(e) => {
                    let (_, message) = super::outcome(&e);
                    reply(
                        &id,
                        json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
                    )
                }
            }
        }
        _ => error(&id, -32601, &format!("method not found: {method}")),
    })
}

pub async fn serve(mut client: Client) -> anyhow::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(&mut client, &message).await,
            Err(e) => Some(error(&Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(answer) = answer {
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{answer}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_arguments_are_asked_for() {
        assert_eq!(
            missing_argument("run_apply", &json!({ "hosts": ["web-01"] })),
            Some("reason".to_string())
        );
        assert_eq!(
            missing_argument("describe_host", &json!({ "host_id": " " })),
            Some("host_id".to_string())
        );
        assert_eq!(
            missing_argument("describe_host", &json!({ "host_id": "web-01" })),
            None
        );
        assert_eq!(missing_argument("list_hosts", &json!({})), None);
    }

    #[test]
    fn every_tool_has_an_object_schema() {
        let tools = tools();
        assert_eq!(tools.len(), 9);
        for tool in &tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
        assert!(
            tools
                .iter()
                .any(|t| t["name"] == "run_apply" && t["inputSchema"]["required"][0] == "reason")
        );
    }
}
