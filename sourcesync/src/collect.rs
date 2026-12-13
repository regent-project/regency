//! D58: reading workload managers (Slurm, PBS, Kubernetes) and publishing
//! the labels their nodes give hosts (`catalog.labels`), differences only.
//! Parsing, matching and diffs: `regencylib::wlm`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::Utc;
use regencylib::amqp::Publisher;
use regencylib::config::resolve_secret;
use regencylib::messages::{CatalogLabels, Command, CommandBody};
use regencylib::model::{Collector, CollectorStatus, SourceDef, SourceKind};
use regencylib::security::Level;
use regencylib::topology::EX_COMMANDS;
use regencylib::wlm::{self, Labels, Node};
use regent_sdk::hosts::raw::{RawExit, RawOptions};
use regent_sdk::secrets::SecretProvidersPool;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::info;

/// Every this long, a source's labels are all sent again (recorder skips
/// identical ones), so a lost write does not last.
const FULL_EVERY: Duration = Duration::from_secs(600);
/// At most this many node names in a status.
const LISTED: usize = 50;
const DEFAULT_SLURM_API: &str = "v0.0.41";

/// What a source gave last time, per host.
struct Last {
    by_host: BTreeMap<String, Labels>,
    full_at: Instant,
    read_at: i64,
}

pub struct Collectors {
    pub secrets: SecretProvidersPool,
    pub level: Level,
    last: Mutex<HashMap<String, Last>>,
}

impl Collectors {
    pub fn new(secrets: SecretProvidersPool, level: Level) -> Self {
        Self {
            secrets,
            level,
            last: Mutex::default(),
        }
    }

    /// Forgets a source this replica no longer owns (its next owner starts
    /// with a full write).
    pub fn forget(&self, source_id: &str) {
        self.last.lock().expect("collectors").remove(source_id);
    }

    /// D19 checks of a source's configuration.
    fn check(&self, source: &SourceDef, collector: &Collector) -> Result<(), String> {
        wlm::check_collector(collector)?;
        if self.level >= Level::Encrypted {
            if let Some(endpoint) = &collector.endpoint
                && !endpoint.starts_with("https://")
            {
                return Err(format!(
                    "security level {} requires an https:// endpoint, not {endpoint}",
                    self.level
                ));
            }
            if source.kind == SourceKind::Kubernetes && collector.ca_file.is_none() {
                return Err(format!(
                    "security level {} requires the Kubernetes API server's CA (ca_file)",
                    self.level
                ));
            }
        }
        if let Some(host) = &collector.ssh_host {
            regencylib::security::check_host(self.level, host)?;
        }
        Ok(())
    }

    async fn token(&self, source: &SourceDef) -> Result<Option<String>, String> {
        match &source.credentials {
            Some(reference) => resolve_secret(&self.secrets, reference)
                .await
                .map(Some)
                .map_err(|e| e.to_string()),
            None => Ok(None),
        }
    }

    fn http(&self, collector: &Collector) -> Result<reqwest::Client, String> {
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if let Some(path) = &collector.ca_file {
            let pem = std::fs::read(path).map_err(|e| format!("CA file {path}: {e}"))?;
            let ca = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| e.to_string())?;
            builder = builder.tls_certs_only(ca);
        }
        builder.build().map_err(|e| e.to_string())
    }

    async fn get_json(
        &self,
        collector: &Collector,
        url: &str,
        headers: &[(&str, String)],
    ) -> Result<Value, String> {
        let mut request = self.http(collector)?.get(url);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = request.send().await.map_err(|e| format!("{url}: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("{url}: HTTP {status}"));
        }
        response.json().await.map_err(|e| format!("{url}: {e}"))
    }

    /// Runs `line` on the collector's SSH host and parses its JSON output
    /// (the text between the first `{` and the last `}`: the command runs in
    /// a terminal, which may add stray lines).
    async fn over_ssh(&self, collector: &Collector, line: &str) -> Result<Value, String> {
        let builder = collector
            .ssh_host
            .clone()
            .ok_or("neither an endpoint nor an ssh_host to read from")?;
        let mut host = builder
            .build(Some(self.secrets.clone()))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let mut output = Vec::new();
        let options = RawOptions {
            timeout: Duration::from_secs(60),
            ..RawOptions::default()
        };
        let result = host
            .run_raw(
                line,
                &options,
                &mut |bytes: &[u8]| output.extend_from_slice(bytes),
                CancellationToken::new(),
            )
            .await;
        let _ = host.disconnect().await;
        match result.outcome {
            Ok(RawExit::Status(0)) => {}
            Ok(exit) => {
                let text = String::from_utf8_lossy(&output);
                return Err(format!(
                    "{line}: {exit:?}: {}",
                    text.chars().take(300).collect::<String>()
                ));
            }
            Err(e) => return Err(format!("{line}: {e:?}")),
        }
        let text = String::from_utf8_lossy(&output);
        let json = match (text.find('{'), text.rfind('}')) {
            (Some(start), Some(end)) if start < end => &text[start..=end],
            _ => return Err(format!("{line}: no JSON in its output")),
        };
        serde_json::from_str(json).map_err(|e| format!("{line}: {e}"))
    }

    async fn nodes(&self, source: &SourceDef, collector: &Collector) -> Result<Vec<Node>, String> {
        let cluster = collector.cluster_name.as_deref();
        match source.kind {
            SourceKind::Slurm => {
                let json = match &collector.endpoint {
                    Some(endpoint) => {
                        let version = collector
                            .api_version
                            .as_deref()
                            .unwrap_or(DEFAULT_SLURM_API);
                        let mut headers = Vec::new();
                        if let Some(user) = &collector.user {
                            headers.push(("X-SLURM-USER-NAME", user.clone()));
                        }
                        if let Some(token) = self.token(source).await? {
                            headers.push(("X-SLURM-USER-TOKEN", token));
                        }
                        let url =
                            format!("{}/slurm/{version}/nodes", endpoint.trim_end_matches('/'));
                        self.get_json(collector, &url, &headers).await?
                    }
                    None => {
                        self.over_ssh(collector, "scontrol show nodes --json")
                            .await?
                    }
                };
                wlm::slurm_nodes(&json, collector.states, cluster)
            }
            SourceKind::Pbs => {
                let json = self.over_ssh(collector, "pbsnodes -a -F json").await?;
                wlm::pbs_nodes(&json, collector.states, cluster)
            }
            SourceKind::Kubernetes => {
                let endpoint = collector
                    .endpoint
                    .as_deref()
                    .ok_or("a kubernetes source needs its API server (endpoint)")?;
                let mut headers = Vec::new();
                if let Some(token) = self.token(source).await? {
                    headers.push(("Authorization", format!("Bearer {token}")));
                }
                let url = format!("{}/api/v1/nodes", endpoint.trim_end_matches('/'));
                let json = self.get_json(collector, &url, &headers).await?;
                let cluster = cluster.unwrap_or(&source.source_id);
                Ok(json
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or("no \"items\" in the node list")?
                    .iter()
                    .filter_map(|node| wlm::kubernetes_node(node, cluster, &collector.copy_labels))
                    .collect())
            }
            SourceKind::Git | SourceKind::Api | SourceKind::Frontend => {
                Err("not a workload-manager source".to_string())
            }
        }
    }

    /// Reads `source` and publishes what changed. `hosts`: every host id of
    /// the catalog with its `wlm_node` label; `stored_read_at`: the stored
    /// status' last read (kept when this read fails).
    pub async fn collect(
        &self,
        publisher: &Publisher,
        source: &SourceDef,
        hosts: &[(String, Option<String>)],
        stored_read_at: i64,
    ) -> Result<(), String> {
        let collector = source.collector.clone().unwrap_or_default();
        let now = Utc::now().timestamp();
        let read = match self.check(source, &collector) {
            Ok(()) => self.nodes(source, &collector).await,
            Err(e) => Err(e),
        };
        let nodes = match read {
            Ok(nodes) => nodes,
            Err(error) => {
                let read_at = self
                    .last
                    .lock()
                    .expect("collectors")
                    .get(&source.source_id)
                    .map_or(stored_read_at, |l| l.read_at);
                let status = CollectorStatus {
                    source_id: source.source_id.clone(),
                    read_at,
                    error: Some(error.clone()),
                    ..CollectorStatus::default()
                };
                self.publish(publisher, status, Vec::new(), Vec::new(), now)
                    .await?;
                return Err(error);
            }
        };
        let matching = wlm::match_nodes(&nodes, hosts, collector.name_match);
        let (changed, removed, full) = {
            let mut last = self.last.lock().expect("collectors");
            let entry = last
                .entry(source.source_id.clone())
                .or_insert_with(|| Last {
                    by_host: BTreeMap::new(),
                    full_at: Instant::now() - FULL_EVERY,
                    read_at: stored_read_at,
                });
            let full = entry.full_at.elapsed() >= FULL_EVERY;
            let (mut changed, removed) = wlm::diff(&entry.by_host, &matching.by_host);
            if full {
                changed = matching.by_host.keys().cloned().collect();
                entry.full_at = Instant::now();
            }
            entry.by_host = matching.by_host.clone();
            entry.read_at = now;
            (changed, removed, full)
        };
        let docs = changed
            .iter()
            .filter_map(|host| {
                matching
                    .by_host
                    .get(host)
                    .map(|labels| wlm::collected(&source.source_id, host, labels, now))
            })
            .collect::<Vec<_>>();
        let status = CollectorStatus {
            source_id: source.source_id.clone(),
            read_at: now,
            nodes: nodes.len() as u32,
            matched: matching.by_host.len() as u32,
            unmatched: matching.unmatched.iter().take(LISTED).cloned().collect(),
            clashes: matching.clashes.iter().take(LISTED).cloned().collect(),
            error: None,
        };
        let changes = docs.len();
        let removals = removed.len();
        self.publish(publisher, status, docs, removed, now).await?;
        info!(
            nodes = nodes.len(),
            matched = matching.by_host.len(),
            unmatched = matching.unmatched.len(),
            clashes = matching.clashes.len(),
            changes,
            removals,
            full,
            "workload manager read"
        );
        Ok(())
    }

    async fn publish(
        &self,
        publisher: &Publisher,
        status: CollectorStatus,
        changed: Vec<regencylib::model::CollectedLabels>,
        removed: Vec<String>,
        now: i64,
    ) -> Result<(), String> {
        let command = Command::new(
            format!("labels:{}:{now}", status.source_id),
            crate::ISSUER,
            CommandBody::CatalogLabels(CatalogLabels {
                status,
                changed,
                removed,
            }),
        );
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())
    }
}
