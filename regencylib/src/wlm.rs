//! D58: labels collected from workload managers (Slurm, PBS, Kubernetes).
//!
//! sourcesync reads each `slurm` / `pbs` / `kubernetes` source, turns its
//! nodes into reserved labels ([`slurm_nodes`], [`pbs_nodes`],
//! [`kubernetes_node`]), finds the hosts they belong to ([`match_nodes`])
//! and publishes what changed ([`diff`]) as `catalog.labels`. recorder keeps
//! one `labels:{source}:{host}` catalog doc per host; every reader of the
//! catalog gets them merged into the host definitions by [`hostdefs`],
//! where a source unread for too long has its state keys read `stale`.
//! These sources only label hosts defined elsewhere.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::labels::{STALE, VALUES_SEPARATOR};
use crate::model::{
    CatalogBody, CatalogItem, CollectedLabels, Collector, HostDef, NameMatch, StateKeys,
};

/// A host's label overriding its node name (`wlm_node=cn001`).
pub const NODE_LABEL: &str = "wlm_node";

/// Keys telling a node's state: they read `stale` when their source is not
/// read any more.
pub const STATE_KEYS: [&str; 4] = ["slurm_state", "pbs_state", "k8s_ready", "k8s_schedulable"];

pub type Labels = BTreeMap<String, BTreeSet<String>>;

/// A node as a workload manager reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub labels: Labels,
}

fn add(labels: &mut Labels, key: &str, value: impl Into<String>) {
    let value = value.into();
    if !value.is_empty() {
        labels.entry(key.to_string()).or_default().insert(value);
    }
}

/// Strings of a JSON array, or of a comma-separated string (older Slurm).
fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(text) => text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

const SLURM_BASE: [&str; 7] = [
    "idle",
    "mixed",
    "allocated",
    "down",
    "error",
    "future",
    "unknown",
];

/// Slurm node states as label values: the base state and its flags, lower
/// case, plus `drained` / `draining` as `sinfo` shows them. With
/// [`StateKeys::Flags`], only flags and `down` / `error`.
pub fn slurm_states(raw: &[String], keys: StateKeys) -> BTreeSet<String> {
    let mut states: BTreeSet<String> = raw
        .iter()
        .map(|s| s.to_ascii_lowercase().replace(['-', ' '], "_"))
        .collect();
    let base = |s: &str| states.contains(s);
    if base("drain") {
        if base("idle") || base("down") {
            states.insert("drained".to_string());
        } else if base("allocated") || base("mixed") {
            states.insert("draining".to_string());
        }
    }
    if keys == StateKeys::Flags {
        states.retain(|s| !SLURM_BASE.contains(&s.as_str()) || s == "down" || s == "error");
    }
    states
}

/// slurmrestd `GET /slurm/v0.0.4x/nodes` or `scontrol show nodes --json`.
pub fn slurm_nodes(
    json: &Value,
    keys: StateKeys,
    cluster: Option<&str>,
) -> Result<Vec<Node>, String> {
    let nodes = json
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("no \"nodes\" array in Slurm's answer")?;
    let cluster = cluster
        .map(str::to_string)
        .or_else(|| {
            json.pointer("/meta/slurm/cluster")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    Ok(nodes
        .iter()
        .filter_map(|node| {
            let name = node.get("name").and_then(Value::as_str)?.to_string();
            let mut labels = Labels::new();
            for state in slurm_states(&strings(node.get("state").unwrap_or(&Value::Null)), keys) {
                add(&mut labels, "slurm_state", state);
            }
            for partition in strings(node.get("partitions").unwrap_or(&Value::Null)) {
                add(&mut labels, "slurm_partition", partition);
            }
            let features = node
                .get("active_features")
                .filter(|f| !strings(f).is_empty())
                .or_else(|| node.get("features"))
                .unwrap_or(&Value::Null);
            for feature in strings(features) {
                add(&mut labels, "slurm_feature", feature);
            }
            add(&mut labels, "slurm_cluster", cluster.clone());
            Some(Node { name, labels })
        })
        .collect())
}

const PBS_BASE: [&str; 5] = [
    "free",
    "job-busy",
    "job-exclusive",
    "resv-exclusive",
    "busy",
];

/// `pbsnodes -a -F json`.
pub fn pbs_nodes(json: &Value, keys: StateKeys, server: Option<&str>) -> Result<Vec<Node>, String> {
    let nodes = json
        .get("nodes")
        .and_then(Value::as_object)
        .ok_or("no \"nodes\" object in pbsnodes' answer")?;
    let server = server
        .map(str::to_string)
        .or_else(|| {
            json.get("pbs_server")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    Ok(nodes
        .iter()
        .map(|(name, node)| {
            let mut labels = Labels::new();
            for state in strings(node.get("state").unwrap_or(&Value::Null)) {
                if keys == StateKeys::Flags && PBS_BASE.contains(&state.as_str()) {
                    continue;
                }
                add(&mut labels, "pbs_state", state);
            }
            if let Some(queue) = node.get("queue").and_then(Value::as_str) {
                add(&mut labels, "pbs_queue", queue);
            }
            add(&mut labels, "pbs_server", server.clone());
            Node {
                name: name.clone(),
                labels,
            }
        })
        .collect())
}

const ROLE_PREFIX: &str = "node-role.kubernetes.io/";
const PRESSURES: [&str; 4] = [
    "MemoryPressure",
    "DiskPressure",
    "PIDPressure",
    "NetworkUnavailable",
];

/// A Kubernetes `Node` object.
pub fn kubernetes_node(
    node: &Value,
    cluster: &str,
    copy_labels: &BTreeMap<String, String>,
) -> Option<Node> {
    let name = node
        .pointer("/metadata/name")
        .and_then(Value::as_str)?
        .to_string();
    let node_labels = node
        .pointer("/metadata/labels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut labels = Labels::new();
    let conditions = node
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let status_of = |kind: &str| {
        conditions
            .iter()
            .find(|c| c.get("type").and_then(Value::as_str) == Some(kind))
            .and_then(|c| c.get("status").and_then(Value::as_str))
            .map(str::to_string)
    };
    let ready = match status_of("Ready").as_deref() {
        Some("True") => "true",
        Some("False") => "false",
        _ => "unknown",
    };
    add(&mut labels, "k8s_ready", ready);
    let cordoned = node
        .pointer("/spec/unschedulable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    add(
        &mut labels,
        "k8s_schedulable",
        if cordoned { "false" } else { "true" },
    );
    for pressure in PRESSURES {
        if status_of(pressure).as_deref() == Some("True") {
            add(&mut labels, "k8s_condition", pressure);
        }
    }
    for key in node_labels.keys() {
        if let Some(role) = key.strip_prefix(ROLE_PREFIX) {
            add(&mut labels, "k8s_role", role);
        }
    }
    add(&mut labels, "k8s_cluster", cluster);
    for (short, from) in copy_labels {
        if let Some(value) = node_labels.get(from).and_then(Value::as_str) {
            add(&mut labels, &format!("k8s_{short}"), value);
        }
    }
    Some(Node { name, labels })
}

/// `copy_labels` keys usable after `k8s_`.
pub fn check_collector(collector: &Collector) -> Result<(), String> {
    if let Some(key) = collector
        .copy_labels
        .keys()
        .find(|k| !crate::labels::valid_key(&format!("k8s_{k}")))
    {
        return Err(format!("copy_labels: k8s_{key} is not a label key"));
    }
    Ok(())
}

/// Nodes found, per host, plus what could not be matched.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Matching {
    pub by_host: BTreeMap<String, Labels>,
    pub unmatched: Vec<String>,
    /// Nodes several hosts claim: nobody gets their labels.
    pub clashes: Vec<String>,
}

fn short(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

/// Finds each node's host: a host's `wlm_node` label, else its id, equal
/// to the node name (`exact`) or up to the first dot of both (`short`).
pub fn match_nodes(
    nodes: &[Node],
    hosts: &[(String, Option<String>)],
    mode: NameMatch,
) -> Matching {
    let key = |name: &str| -> String {
        match mode {
            NameMatch::Exact => name.to_string(),
            NameMatch::Short => short(name).to_string(),
        }
    };
    let mut claims: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (host_id, node) in hosts {
        claims
            .entry(key(node.as_deref().unwrap_or(host_id)))
            .or_default()
            .push(host_id);
    }
    let mut matching = Matching::default();
    for node in nodes {
        match claims.get(&key(&node.name)).map(Vec::as_slice) {
            None | Some([]) => matching.unmatched.push(node.name.clone()),
            Some([host]) => {
                let labels = matching.by_host.entry((*host).to_string()).or_default();
                for (k, values) in &node.labels {
                    labels
                        .entry(k.clone())
                        .or_default()
                        .extend(values.iter().cloned());
                }
            }
            Some(_) => matching.clashes.push(node.name.clone()),
        }
    }
    matching
}

/// What to publish: hosts whose labels changed, and hosts no longer
/// labelled.
pub fn diff(
    before: &BTreeMap<String, Labels>,
    now: &BTreeMap<String, Labels>,
) -> (Vec<String>, Vec<String>) {
    let changed = now
        .iter()
        .filter(|(host, labels)| before.get(*host) != Some(*labels))
        .map(|(host, _)| host.clone())
        .collect();
    let removed = before
        .keys()
        .filter(|host| !now.contains_key(*host))
        .cloned()
        .collect();
    (changed, removed)
}

/// The catalog doc of a host's labels.
pub fn collected(source_id: &str, host_id: &str, labels: &Labels, at: i64) -> CollectedLabels {
    CollectedLabels {
        source_id: source_id.to_string(),
        host_id: host_id.to_string(),
        labels: labels
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().cloned().collect()))
            .collect(),
        observed_at: at,
    }
}

/// The catalog's host definitions with the labels collected for them
/// merged in (flat: values joined by `,`, split again by
/// [`crate::labels::HostLabels::new`]), and their sources added to
/// `collected_sources`. State keys of a source unread for longer than its
/// `stale_after_sec` read `stale` (`now`: Unix seconds). D48: the Ansible
/// groups of every definition of a host make its `group` label, on each of
/// them. D61: a definition naming a credential gets its authentication.
pub fn hostdefs<'a>(items: impl IntoIterator<Item = &'a CatalogItem>, now: i64) -> Vec<HostDef> {
    let mut defs = Vec::new();
    let mut stale_after: BTreeMap<&str, u64> = BTreeMap::new();
    let mut read_at: BTreeMap<&str, i64> = BTreeMap::new();
    let mut collected: Vec<&CollectedLabels> = Vec::new();
    let mut credentials = Vec::new();
    for item in items {
        match &item.body {
            CatalogBody::Hostdef(def) => defs.push(def.clone()),
            CatalogBody::Credential(def) => credentials.push(def),
            CatalogBody::Source(def) if def.kind.collects() => {
                let after = def.collector.as_ref().map_or_else(
                    || Collector::default().stale_after_sec(),
                    Collector::stale_after_sec,
                );
                stale_after.insert(&def.source_id, after);
            }
            CatalogBody::CollectorStatus(status) => {
                read_at.insert(&status.source_id, status.read_at);
            }
            CatalogBody::Labels(labels) => collected.push(labels),
            _ => {}
        }
    }
    merge_groups(&mut defs);
    // D61: the authentication of the credential a definition names
    crate::credential::resolve(&mut defs, &crate::credential::by_reference(credentials));
    if collected.is_empty() {
        return defs;
    }
    let mut by_host: BTreeMap<&str, (Labels, BTreeSet<String>)> = BTreeMap::new();
    for doc in collected {
        let Some(after) = stale_after.get(doc.source_id.as_str()) else {
            continue;
        };
        let read = read_at.get(doc.source_id.as_str()).copied().unwrap_or(0);
        let stale = now.saturating_sub(read) > *after as i64;
        let (labels, sources) = by_host.entry(&doc.host_id).or_default();
        sources.insert(doc.source_id.clone());
        for (key, values) in &doc.labels {
            let entry = labels.entry(key.clone()).or_default();
            if stale && STATE_KEYS.contains(&key.as_str()) {
                entry.insert(STALE.to_string());
            } else {
                entry.extend(values.iter().cloned());
            }
        }
    }
    for def in &mut defs {
        if let Some((labels, sources)) = by_host.get(def.host_id.as_str()) {
            for (key, values) in labels {
                let joined: Vec<&str> = values.iter().map(String::as_str).collect();
                def.labels
                    .insert(key.clone(), joined.join(&VALUES_SEPARATOR.to_string()));
            }
            def.collected_sources = sources.iter().cloned().collect();
        }
    }
    defs
}

fn merge_groups(defs: &mut [HostDef]) {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for def in defs.iter() {
        if !def.groups.is_empty() {
            groups
                .entry(def.host_id.clone())
                .or_default()
                .extend(def.groups.iter().cloned());
        }
    }
    for def in defs.iter_mut() {
        def.labels.remove(crate::labels::GROUP);
        if let Some(groups) = groups.get(&def.host_id) {
            let joined: Vec<&str> = groups.iter().map(String::as_str).collect();
            def.labels.insert(
                crate::labels::GROUP.to_string(),
                joined.join(&VALUES_SEPARATOR.to_string()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::labels::LabelSelector;
    use crate::model::{SourceDef, SourceKind};
    use serde_json::json;

    fn values(node: &Node, key: &str) -> Vec<String> {
        node.labels
            .get(key)
            .map(|v| v.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The shape of slurmrestd v0.0.41 `/nodes` (and `scontrol --json`).
    fn slurm_answer() -> Value {
        json!({
            "meta": { "slurm": { "cluster": "hpc1", "release": "24.05.3" } },
            "nodes": [
                { "name": "cn001", "state": ["IDLE"], "partitions": ["batch", "debug"],
                  "features": ["a100", "ib"], "active_features": ["a100", "ib"] },
                { "name": "cn002", "state": ["ALLOCATED", "DRAIN"], "partitions": ["batch"],
                  "features": "a100", "active_features": "" },
                { "name": "cn003", "state": ["DOWN", "NOT_RESPONDING"], "partitions": [] }
            ],
            "errors": [], "warnings": []
        })
    }

    #[test]
    fn slurm_nodes_give_state_flags_partitions_features_and_cluster() {
        let nodes = slurm_nodes(&slurm_answer(), StateKeys::All, None).unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(values(&nodes[0], "slurm_state"), ["idle"]);
        assert_eq!(values(&nodes[0], "slurm_partition"), ["batch", "debug"]);
        assert_eq!(values(&nodes[0], "slurm_feature"), ["a100", "ib"]);
        assert_eq!(values(&nodes[0], "slurm_cluster"), ["hpc1"]);
        assert_eq!(
            values(&nodes[1], "slurm_state"),
            ["allocated", "drain", "draining"]
        );
        assert_eq!(values(&nodes[1], "slurm_feature"), ["a100"]);
        assert_eq!(values(&nodes[2], "slurm_state"), ["down", "not_responding"]);
        let flags = slurm_nodes(&slurm_answer(), StateKeys::Flags, Some("named")).unwrap();
        assert_eq!(values(&flags[0], "slurm_state"), Vec::<String>::new());
        assert_eq!(values(&flags[1], "slurm_state"), ["drain", "draining"]);
        assert_eq!(values(&flags[2], "slurm_state"), ["down", "not_responding"]);
        assert_eq!(values(&flags[0], "slurm_cluster"), ["named"]);
        assert!(slurm_nodes(&json!({}), StateKeys::All, None).is_err());
    }

    #[test]
    fn pbs_nodes_give_states_queue_and_server() {
        let answer = json!({
            "timestamp": 1765500000, "pbs_version": "23.06.06", "pbs_server": "pbs01",
            "nodes": {
                "cn001": { "Mom": "cn001.hpc", "state": "free", "queue": "workq" },
                "cn002": { "Mom": "cn002.hpc", "state": "offline,job-busy" }
            }
        });
        let nodes = pbs_nodes(&answer, StateKeys::All, None).unwrap();
        assert_eq!(values(&nodes[0], "pbs_state"), ["free"]);
        assert_eq!(values(&nodes[0], "pbs_queue"), ["workq"]);
        assert_eq!(values(&nodes[1], "pbs_state"), ["job-busy", "offline"]);
        assert_eq!(values(&nodes[1], "pbs_server"), ["pbs01"]);
        let flags = pbs_nodes(&answer, StateKeys::Flags, None).unwrap();
        assert_eq!(values(&flags[1], "pbs_state"), ["offline"]);
    }

    #[test]
    fn kubernetes_nodes_give_readiness_cordon_conditions_roles_and_copies() {
        let node = json!({
            "metadata": { "name": "k-w1", "labels": {
                "node-role.kubernetes.io/worker": "",
                "topology.kubernetes.io/zone": "eu-west-1a" } },
            "spec": { "unschedulable": true },
            "status": { "conditions": [
                { "type": "Ready", "status": "True" },
                { "type": "DiskPressure", "status": "True" },
                { "type": "MemoryPressure", "status": "False" } ] }
        });
        let copy = BTreeMap::from([(
            "zone".to_string(),
            "topology.kubernetes.io/zone".to_string(),
        )]);
        let node = kubernetes_node(&node, "prod", &copy).unwrap();
        assert_eq!(values(&node, "k8s_ready"), ["true"]);
        assert_eq!(values(&node, "k8s_schedulable"), ["false"]);
        assert_eq!(values(&node, "k8s_condition"), ["DiskPressure"]);
        assert_eq!(values(&node, "k8s_role"), ["worker"]);
        assert_eq!(values(&node, "k8s_zone"), ["eu-west-1a"]);
        assert_eq!(values(&node, "k8s_cluster"), ["prod"]);
        let bare = kubernetes_node(
            &json!({ "metadata": { "name": "x" } }),
            "c",
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(values(&bare, "k8s_ready"), ["unknown"]);
    }

    fn node(name: &str) -> Node {
        Node {
            name: name.to_string(),
            labels: Labels::from([(
                "slurm_state".to_string(),
                BTreeSet::from(["idle".to_string()]),
            )]),
        }
    }

    #[test]
    fn nodes_find_their_host_or_are_reported() {
        let nodes = [
            node("cn001"),
            node("cn002.hpc"),
            node("cn003"),
            node("cn009"),
        ];
        let hosts = vec![
            ("cn001.hpc.example.org".to_string(), None),
            ("cn002".to_string(), None),
            ("gpu-a".to_string(), Some("cn003".to_string())),
            ("cn003".to_string(), None),
        ];
        let exact = match_nodes(&nodes, &hosts, NameMatch::Exact);
        assert_eq!(
            exact.by_host.keys().collect::<Vec<_>>(),
            Vec::<&String>::new()
        );
        assert_eq!(exact.clashes, ["cn003"]);
        assert_eq!(exact.unmatched, ["cn001", "cn002.hpc", "cn009"]);
        let hosts = &hosts[..3];
        let short = match_nodes(&nodes, hosts, NameMatch::Short);
        assert_eq!(
            short.by_host.keys().collect::<Vec<_>>(),
            ["cn001.hpc.example.org", "cn002", "gpu-a"]
        );
        assert_eq!(short.unmatched, ["cn009"]);
    }

    #[test]
    fn only_differences_are_published() {
        let a = Labels::from([(
            "slurm_state".to_string(),
            BTreeSet::from(["idle".to_string()]),
        )]);
        let b = Labels::from([(
            "slurm_state".to_string(),
            BTreeSet::from(["mixed".to_string()]),
        )]);
        let before = BTreeMap::from([("h1".to_string(), a.clone()), ("h2".to_string(), a.clone())]);
        let now = BTreeMap::from([("h1".to_string(), a), ("h3".to_string(), b)]);
        assert_eq!(
            diff(&before, &now),
            (vec!["h3".to_string()], vec!["h2".to_string()])
        );
    }

    fn item(body: CatalogBody) -> CatalogItem {
        CatalogItem {
            body,
            revision: "r".to_string(),
        }
    }

    #[test]
    fn collected_labels_select_hosts_and_go_stale() {
        let def: HostDef = serde_json::from_value(json!({
            "source_id": "git", "host_id": "cn002",
            "builder": { "Id": "cn002", "Endpoint": "cn002" }, "labels": { "env": "hpc" }
        }))
        .unwrap();
        let source = SourceDef {
            source_id: "slurm-a".to_string(),
            kind: SourceKind::Slurm,
            repo: None,
            branch: None,
            path: None,
            poll_interval_sec: 30,
            credentials: None,
            sync: Default::default(),
            collector: Some(Collector::default()),
            ansible_inventory: None,
        };
        let mut labels = Labels::new();
        labels.insert(
            "slurm_state".into(),
            BTreeSet::from(["allocated".into(), "drain".into()]),
        );
        labels.insert("slurm_partition".into(), BTreeSet::from(["batch".into()]));
        let items = vec![
            item(CatalogBody::Hostdef(def)),
            item(CatalogBody::Source(source)),
            item(CatalogBody::CollectorStatus(
                crate::model::CollectorStatus {
                    source_id: "slurm-a".to_string(),
                    read_at: 1000,
                    ..Default::default()
                },
            )),
            item(CatalogBody::Labels(collected(
                "slurm-a", "cn002", &labels, 990,
            ))),
        ];
        let defs = hostdefs(&items, 1010);
        assert_eq!(defs[0].labels["slurm_state"], "allocated,drain");
        assert_eq!(defs[0].collected_sources, ["slurm-a"]);
        let host = crate::selector::host_labels("cn002", &[&defs[0]]);
        let selects = |text: &str| text.parse::<LabelSelector>().unwrap().matches(&host);
        assert!(selects(r#"{slurm_state="drain"}"#));
        assert!(selects(r#"{source="slurm-a", env="hpc"}"#));
        assert!(!selects(r#"{slurm_state="idle"}"#));
        let stale = hostdefs(&items, 1000 + 121 + 150);
        assert_eq!(stale[0].labels["slurm_state"], STALE);
        assert_eq!(stale[0].labels["slurm_partition"], "batch");
    }

    #[test]
    fn users_cannot_set_collected_keys() {
        let labels = BTreeMap::from([("slurm_state".to_string(), "idle".to_string())]);
        assert!(crate::labels::check_user_labels(&labels).is_err());
    }
}
