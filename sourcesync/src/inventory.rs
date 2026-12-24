//! D48: the groups of a Git source's Ansible inventory (static YAML or INI
//! files, as `ansible-inventory` reads them), for the hosts' `group` label.
//! Dynamic inventories (scripts, plugin configurations) are not run.

use std::collections::{BTreeMap, BTreeSet};

use yaml_serde::Value;

use crate::parse::File;

/// Extensions Ansible skips in an inventory folder
/// (`inventory_ignore_extensions`).
const IGNORED: [&str; 13] = [
    ".pyc", ".pyo", ".swp", ".bak", "~", ".rpm", ".md", ".txt", ".rst", ".orig", ".ini", ".cfg",
    ".retry",
];

#[derive(Default)]
struct Group {
    hosts: BTreeSet<String>,
    children: BTreeSet<String>,
}

#[derive(Default)]
struct Inventory {
    groups: BTreeMap<String, Group>,
}

impl Inventory {
    fn group(&mut self, name: &str) -> &mut Group {
        self.groups.entry(name.to_string()).or_default()
    }

    /// Every host's groups (directly or through `children`), without the
    /// implicit `all` and `ungrouped`.
    fn host_groups(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for name in self.groups.keys() {
            if matches!(name.as_str(), "all" | "ungrouped") {
                continue;
            }
            let mut seen = BTreeSet::new();
            let mut todo = vec![name.as_str()];
            while let Some(current) = todo.pop() {
                if !seen.insert(current) {
                    continue;
                }
                if let Some(group) = self.groups.get(current) {
                    for host in &group.hosts {
                        out.entry(host.clone()).or_default().insert(name.clone());
                    }
                    todo.extend(group.children.iter().map(String::as_str));
                }
            }
        }
        out
    }
}

/// The groups of each host of the inventory at `path` (a file, or a folder
/// whose files are read in name order); errors name the file.
pub fn host_groups(
    path: &str,
    files: &[File],
) -> Result<BTreeMap<String, BTreeSet<String>>, Vec<String>> {
    let path = path.trim_matches('/');
    let prefix = format!("{path}/");
    let mut members: Vec<&File> = files
        .iter()
        .filter(|f| f.path == path || f.path.starts_with(&prefix))
        .filter(|f| f.path == path || !IGNORED.iter().any(|ext| f.path.ends_with(ext)))
        .collect();
    members.sort_by(|a, b| a.path.cmp(&b.path));
    let mut inventory = Inventory::default();
    let mut errors = Vec::new();
    for file in members {
        let result = std::str::from_utf8(&file.content)
            .map_err(|_| "not UTF-8".to_string())
            .and_then(|text| read(&mut inventory, &file.path, text));
        if let Err(e) = result {
            errors.push(format!("{}: {e}", file.path));
        }
    }
    if errors.is_empty() {
        Ok(inventory.host_groups())
    } else {
        Err(errors)
    }
}

fn read(inventory: &mut Inventory, path: &str, text: &str) -> Result<(), String> {
    if text.starts_with("#!") {
        return Err("a dynamic inventory script is not run by regency".to_string());
    }
    let yaml = path.ends_with(".yml") || path.ends_with(".yaml") || path.ends_with(".json");
    if yaml {
        return read_yaml(inventory, text);
    }
    match yaml_serde::from_str::<Value>(text) {
        Ok(Value::Mapping(_)) if !looks_ini(text) => read_yaml(inventory, text),
        _ => read_ini(inventory, text),
    }
}

fn looks_ini(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .any(|l| l.starts_with('[') && l.ends_with(']'))
}

fn read_yaml(inventory: &mut Inventory, text: &str) -> Result<(), String> {
    let root: Value = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
    let Value::Mapping(root) = root else {
        return match root {
            Value::Null => Ok(()),
            _ => Err("an inventory is a mapping of groups".to_string()),
        };
    };
    if root.contains_key("plugin") {
        return Err("an inventory plugin configuration is not run by regency".to_string());
    }
    for (name, body) in root {
        let name = key(&name)?;
        yaml_group(inventory, &name, &body)?;
    }
    Ok(())
}

fn key(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        other => Err(format!("unexpected key {other:?}")),
    }
}

fn yaml_group(inventory: &mut Inventory, name: &str, body: &Value) -> Result<(), String> {
    inventory.group(name);
    let Value::Mapping(body) = body else {
        return match body {
            Value::Null => Ok(()),
            _ => Err(format!("group {name}: a mapping (hosts, children, vars)")),
        };
    };
    for (field, value) in body {
        match key(field)?.as_str() {
            "hosts" => {
                if let Value::Mapping(hosts) = value {
                    for host in hosts.keys() {
                        let pattern = key(host)?;
                        let expanded = expand(&pattern)
                            .map_err(|e| format!("group {name}, host {pattern}: {e}"))?;
                        inventory.group(name).hosts.extend(expanded);
                    }
                } else if !matches!(value, Value::Null) {
                    return Err(format!("group {name}: hosts is a mapping"));
                }
            }
            "children" => {
                if let Value::Mapping(children) = value {
                    for (child, child_body) in children {
                        let child = key(child)?;
                        inventory.group(name).children.insert(child.clone());
                        yaml_group(inventory, &child, child_body)?;
                    }
                } else if !matches!(value, Value::Null) {
                    return Err(format!("group {name}: children is a mapping"));
                }
            }
            "vars" => {}
            other => return Err(format!("group {name}: unknown key {other}")),
        }
    }
    Ok(())
}

fn read_ini(inventory: &mut Inventory, text: &str) -> Result<(), String> {
    enum Section {
        Hosts(String),
        Children(String),
        Vars,
    }
    let mut section = Section::Hosts("ungrouped".to_string());
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = match header.split_once(':') {
                None => Section::Hosts(header.to_string()),
                Some((group, "children")) => Section::Children(group.to_string()),
                Some((_, "vars")) => Section::Vars,
                Some((_, other)) => {
                    return Err(format!("line {}: unknown section type {other}", number + 1));
                }
            };
            if let Section::Hosts(group) | Section::Children(group) = &section {
                inventory.group(group);
            }
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or_default();
        match &section {
            Section::Hosts(group) => {
                let hosts = expand(first).map_err(|e| format!("line {}: {e}", number + 1))?;
                inventory.group(group).hosts.extend(hosts);
            }
            Section::Children(group) => {
                inventory.group(group).children.insert(first.to_string());
                inventory.group(first);
            }
            Section::Vars => {}
        }
    }
    Ok(())
}

/// Ansible host ranges: `web[01:03]`, `db-[a:c]`, `n[0:10:5]`.
fn expand(pattern: &str) -> Result<Vec<String>, String> {
    let Some(open) = pattern.find('[') else {
        return Ok(vec![pattern.to_string()]);
    };
    let close = pattern[open..]
        .find(']')
        .map(|i| open + i)
        .ok_or("unclosed '['")?;
    let (head, range, tail) = (
        &pattern[..open],
        &pattern[open + 1..close],
        &pattern[close + 1..],
    );
    let parts: Vec<&str> = range.split(':').collect();
    let (start, end, stride) = match parts.as_slice() {
        [start, end] => (*start, *end, 1),
        [start, end, stride] => (
            *start,
            *end,
            stride
                .parse::<usize>()
                .ok()
                .filter(|s| *s > 0)
                .ok_or("bad stride")?,
        ),
        _ => return Err(format!("bad range [{range}]")),
    };
    let values: Vec<String> = match (start.parse::<u64>(), end.parse::<u64>()) {
        (Ok(a), Ok(b)) if a <= b => {
            let width = if start.len() > 1 && start.starts_with('0') {
                start.len()
            } else {
                0
            };
            (a..=b)
                .step_by(stride)
                .map(|n| format!("{n:0width$}"))
                .collect()
        }
        _ => match (start.as_bytes(), end.as_bytes()) {
            ([a], [b]) if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() && a <= b => (*a..=*b)
                .step_by(stride)
                .map(|c| (c as char).to_string())
                .collect(),
            _ => return Err(format!("bad range [{range}]")),
        },
    };
    if values.len() > 100_000 {
        return Err(format!("range [{range}] too large"));
    }
    let mut out = Vec::new();
    for value in values {
        for rest in expand(tail)? {
            out.push(format!("{head}{value}{rest}"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str) -> File {
        File {
            path: path.to_string(),
            content: content.as_bytes().to_vec(),
            executable: false,
        }
    }

    fn groups(map: &BTreeMap<String, BTreeSet<String>>, host: &str) -> Vec<String> {
        map.get(host)
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[test]
    fn yaml_inventories_with_children_and_ranges() {
        let map = host_groups(
            "inventory.yml",
            &[file(
                "inventory.yml",
                "all:\n  hosts:\n    bastion:\n  children:\n    prod:\n      children:\n        webservers:\n          hosts:\n            web[01:02]:\n              http_port: 80\n        dbservers:\n          hosts:\n            db-[a:b]:\n      vars:\n        env: prod\n",
            )],
        )
        .unwrap();
        assert_eq!(groups(&map, "web01"), ["prod", "webservers"]);
        assert_eq!(groups(&map, "web02"), ["prod", "webservers"]);
        assert_eq!(groups(&map, "db-b"), ["dbservers", "prod"]);
        assert!(groups(&map, "bastion").is_empty());
    }

    #[test]
    fn ini_inventories_and_folders() {
        let files = [
            file(
                "inventory/hosts",
                "solo ansible_host=10.0.0.9\n[web]\nweb1 ansible_port=22\nweb[2:3]\n[app:children]\nweb\n[app:vars]\nx=1\n",
            ),
            file("inventory/db.yml", "db:\n  hosts:\n    db1:\n"),
            file("inventory/README.md", "[not] an inventory"),
            file("other/x.yml", "elsewhere:\n  hosts:\n    web1:\n"),
        ];
        let map = host_groups("inventory", &files).unwrap();
        assert_eq!(groups(&map, "web1"), ["app", "web"]);
        assert_eq!(groups(&map, "web3"), ["app", "web"]);
        assert_eq!(groups(&map, "db1"), ["db"]);
        assert!(groups(&map, "solo").is_empty());
    }

    #[test]
    fn dynamic_inventories_are_refused() {
        let errors = host_groups(
            "inv",
            &[file("inv/aws_ec2.yml", "plugin: amazon.aws.aws_ec2\n")],
        )
        .unwrap_err();
        assert!(errors[0].contains("plugin"), "{errors:?}");
        let errors =
            host_groups("inv.py", &[file("inv.py", "#!/usr/bin/env python3\n")]).unwrap_err();
        assert!(errors[0].contains("script"), "{errors:?}");
    }

    #[test]
    fn ranges() {
        assert_eq!(expand("n[08:10]").unwrap(), ["n08", "n09", "n10"]);
        assert_eq!(expand("n[0:10:5]").unwrap(), ["n0", "n5", "n10"]);
        assert_eq!(
            expand("r[1:2]-[a:b]").unwrap(),
            ["r1-a", "r1-b", "r2-a", "r2-b"]
        );
        assert!(expand("n[1:").is_err());
    }
}
