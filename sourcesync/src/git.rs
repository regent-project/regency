//! Fetching a Git source (blocking gix; call from `spawn_blocking`): a bare
//! clone per source under the work directory, fetched on every poll; files
//! are read from the commit tree, no worktree.

use std::path::Path;

use gix::bstr::ByteSlice;

use crate::parse::File;

fn token_credentials(
    token: String,
) -> impl FnMut(
    gix::credentials::helper::Action,
) -> gix::Result<Option<gix::credentials::protocol::Outcome>>
+ 'static {
    move |action| match action {
        gix::credentials::helper::Action::Get(context) => {
            Ok(Some(gix::credentials::protocol::Outcome {
                credentials: gix::sec::identity::Credentials::UsernamePassword {
                    username: "oauth2".to_string(),
                    password: token.clone(),
                    oauth_refresh_token: None,
                },
                next: context.into(),
            }))
        }
        _ => Ok(None),
    }
}

/// Folders of a source read by sourcesync (one level, files only; D64:
/// `runbooks` recursively, for the scripts runbooks name).
const FOLDERS: [&str; 7] = [
    "hosts",
    "inventories",
    "desired_states",
    "assignments",
    "schedules",
    "policies",
    "runbooks",
];

/// Fetch `branch` of `url` into `dir` (bare), returning the commit sha and
/// the files of [`FOLDERS`] below `subpath`, plus the Ansible inventory
/// (D48: a file, or a folder read recursively without its `group_vars` /
/// `host_vars`).
pub fn fetch(
    url: &str,
    branch: &str,
    subpath: &str,
    inventory: Option<&str>,
    dir: &Path,
    token: Option<String>,
) -> Result<(String, Vec<File>), String> {
    let repo = if dir.join("HEAD").exists() {
        let repo = gix::open(dir).map_err(|e| format!("open {}: {e}", dir.display()))?;
        let remote = repo
            .find_remote("origin")
            .map_err(|e| format!("remote: {e}"))?
            // bare clones keep no fetch refspec: mirror the branches
            .with_refspecs(
                ["+refs/heads/*:refs/heads/*"],
                gix::remote::Direction::Fetch,
            )
            .map_err(|e| format!("refspec: {e}"))?;
        let mut connection = remote
            .connect(gix::remote::Direction::Fetch)
            .map_err(|e| format!("connect {url}: {e}"))?;
        if let Some(token) = token {
            connection.set_credentials(token_credentials(token));
        }
        connection
            .prepare_fetch(gix::progress::Discard, Default::default())
            .map_err(|e| format!("fetch {url}: {e}"))?
            .receive(gix::progress::Discard, &gix::interrupt::IS_INTERRUPTED)
            .map_err(|e| format!("fetch {url}: {e}"))?;
        repo
    } else {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let mut prepare =
            gix::prepare_clone_bare(url, dir).map_err(|e| format!("clone {url}: {e}"))?;
        if let Some(token) = token {
            prepare = prepare.configure_connection(move |connection| {
                connection.set_credentials(token_credentials(token.clone()));
                Ok(())
            });
        }
        let (repo, _) = prepare
            .fetch_only(gix::progress::Discard, &gix::interrupt::IS_INTERRUPTED)
            .map_err(|e| format!("clone {url}: {e}"))?;
        repo
    };

    // bare clones map remote branches to refs/heads/*
    let mut reference = repo
        .find_reference(&format!("refs/heads/{branch}"))
        .or_else(|_| repo.find_reference(&format!("refs/remotes/origin/{branch}")))
        .map_err(|e| format!("branch {branch}: {e}"))?;
    let commit = reference
        .peel_to_commit()
        .map_err(|e| format!("branch {branch}: {e}"))?;
    let sha = commit.id().to_string();
    let mut tree = commit.tree().map_err(|e| format!("tree: {e}"))?;
    let subpath = subpath.trim_matches('/');
    if !subpath.is_empty() {
        let entry = tree
            .peel_to_entry_by_path(subpath)
            .map_err(|e| format!("path {subpath}: {e}"))?
            .ok_or_else(|| format!("path {subpath} not found at {sha}"))?;
        tree = entry
            .object()
            .map_err(|e| format!("path {subpath}: {e}"))?
            .try_into_tree()
            .map_err(|_| format!("path {subpath} is not a directory"))?;
    }
    let mut files = Vec::new();
    for dir_name in FOLDERS {
        let Some(entry) = tree
            .clone()
            .peel_to_entry_by_path(dir_name)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        if let Ok(dir_tree) = entry.object().map_err(|e| e.to_string())?.try_into_tree() {
            collect(
                &repo,
                &dir_tree,
                dir_name,
                dir_name == "runbooks",
                &mut files,
            )?;
        }
    }
    if let Some(inventory) = inventory.map(|i| i.trim_matches('/')) {
        let entry = tree
            .clone()
            .peel_to_entry_by_path(inventory)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Ansible inventory {inventory} not found at {sha}"))?;
        let object = entry.object().map_err(|e| e.to_string())?;
        if entry.mode().is_blob() {
            files.push(File {
                path: inventory.to_string(),
                content: object.data.clone(),
            });
        } else if let Ok(dir_tree) = object.try_into_tree() {
            collect(&repo, &dir_tree, inventory, true, &mut files)?;
        }
    }
    Ok((sha, files))
}

fn collect(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    prefix: &str,
    recursive: bool,
    files: &mut Vec<File>,
) -> Result<(), String> {
    for item in tree.iter() {
        let item = item.map_err(|e| e.to_string())?;
        let name = item.filename().to_str_lossy().to_string();
        let path = format!("{prefix}/{name}");
        if item.mode().is_blob() {
            let blob = repo.find_object(item.oid()).map_err(|e| e.to_string())?;
            files.push(File {
                path,
                content: blob.data.clone(),
            });
        } else if recursive
            && item.mode().is_tree()
            && !matches!(name.as_str(), "group_vars" | "host_vars")
        {
            let sub = repo
                .find_object(item.oid())
                .map_err(|e| e.to_string())?
                .try_into_tree()
                .map_err(|e| e.to_string())?;
            collect(repo, &sub, &path, true, files)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn every_folder_and_the_ansible_inventory_are_read() {
        let root = std::env::temp_dir().join(format!("sourcesync-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("work");
        for (path, content) in [
            ("fleet/hosts/web.yaml", "Hosts: []\n"),
            ("fleet/desired_states/base.yaml", "Attributes: []\n"),
            ("fleet/assignments/a.yaml", "Selector: '{}'\n"),
            ("fleet/schedules/s.yaml", "Assignment: a\n"),
            (
                "fleet/policies/p.cedar",
                "permit(principal, action, resource);\n",
            ),
            ("fleet/inventory/hosts", "[web]\nweb1\n"),
            ("fleet/inventory/prod/more.yml", "db:\n  hosts:\n    db1:\n"),
            ("fleet/inventory/group_vars/web.yml", "x: 1\n"),
            ("fleet/README.md", "not read\n"),
        ] {
            let path = work.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "fleet"]);
        let (sha, files) = fetch(
            work.to_str().unwrap(),
            "main",
            "fleet",
            Some("inventory"),
            &root.join("clone"),
            None,
        )
        .unwrap();
        assert_eq!(sha.len(), 40);
        let mut paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "assignments/a.yaml",
                "desired_states/base.yaml",
                "hosts/web.yaml",
                "inventory/hosts",
                "inventory/prod/more.yml",
                "policies/p.cedar",
                "schedules/s.yaml",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
