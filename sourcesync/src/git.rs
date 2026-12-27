//! Fetching a Git source (blocking gix; call from `spawn_blocking`): a bare
//! clone per source under the work directory, fetched on every poll; files
//! are read from the commit tree, no worktree.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use gix::bstr::ByteSlice;
use regencylib::model::ScriptFiles;
use regent_sdk::runbook::{ScriptAction, ScriptFile};

use crate::links::Read;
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

/// A source at the head of its branch.
pub struct Fetched {
    pub sha: String,
    pub files: Vec<File>,
    /// One per link asked for, in order.
    pub links: Vec<Read>,
}

/// In a clone's folder: the repository address it was made from.
const CLONED_FROM: &str = "regency-cloned-from";

/// Fetch `branch` of `url` into `dir` (bare), returning the commit sha and
/// the files of [`FOLDERS`] below `subpath`, plus the Ansible inventory
/// (D48: a file, or a folder read recursively without its `group_vars` /
/// `host_vars`) and the files `links` ask for (D66).
#[allow(clippy::too_many_arguments)]
pub fn fetch(
    url: &str,
    branch: &str,
    subpath: &str,
    inventory: Option<&str>,
    dir: &Path,
    token: Option<String>,
    links: &[ScriptAction],
    max_bytes: u64,
) -> Result<Fetched, String> {
    // a clone keeps the address it was made from
    let cloned_from = dir.join(CLONED_FROM);
    if dir.exists() && std::fs::read_to_string(&cloned_from).ok().as_deref() != Some(url) {
        std::fs::remove_dir_all(dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    }
    if !dir.join("HEAD").exists() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let mut prepare =
            gix::prepare_clone_bare(url, dir).map_err(|e| format!("clone {url}: {e}"))?;
        if let Some(token) = token.clone() {
            prepare = prepare.configure_connection(move |connection| {
                connection.set_credentials(token_credentials(token.clone()));
                Ok(())
            });
        }
        prepare
            .fetch_only(gix::progress::Discard, &gix::interrupt::IS_INTERRUPTED)
            .map_err(|e| format!("clone {url}: {e}"))?;
        std::fs::write(&cloned_from, url)
            .map_err(|e| format!("write {}: {e}", cloned_from.display()))?;
    }
    let repo = {
        let repo = gix::open(dir).map_err(|e| format!("open {}: {e}", dir.display()))?;
        let remote = repo
            .find_remote("origin")
            .map_err(|e| format!("remote: {e}"))?
            // bare clones keep no fetch refspec: mirror the branches, and the
            // tags scripts are pinned to (D66)
            .with_refspecs(
                ["+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"],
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
    let tree = subtree(&commit, subpath)?;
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
                executable: false,
            });
        } else if let Ok(dir_tree) = object.try_into_tree() {
            collect(&repo, &dir_tree, inventory, true, &mut files)?;
        }
    }
    let mut listings = HashMap::new();
    let links = links
        .iter()
        .map(|script| read_link(&repo, &commit, subpath, script, max_bytes, &mut listings))
        .collect();
    Ok(Fetched { sha, files, links })
}

/// The folder `subpath` of a commit (the root when empty).
fn subtree<'r>(commit: &gix::Commit<'r>, subpath: &str) -> Result<gix::Tree<'r>, String> {
    let mut tree = commit.tree().map_err(|e| format!("tree: {e}"))?;
    let subpath = subpath.trim_matches('/');
    if subpath.is_empty() {
        return Ok(tree);
    }
    tree.peel_to_entry_by_path(subpath)
        .map_err(|e| format!("path {subpath}: {e}"))?
        .ok_or_else(|| format!("path {subpath} not found at {}", commit.id()))?
        .object()
        .map_err(|e| format!("path {subpath}: {e}"))?
        .try_into_tree()
        .map_err(|_| format!("path {subpath} is not a directory"))
}

#[derive(Clone, Copy)]
enum Kind {
    File { executable: bool },
    Symlink,
    Submodule,
}

type Listing = BTreeMap<String, (gix::ObjectId, Kind)>;

fn list(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    prefix: &str,
    out: &mut Listing,
) -> Result<(), String> {
    for item in tree.iter() {
        let item = item.map_err(|e| e.to_string())?;
        // a name that is not UTF-8 cannot be asked for
        let Ok(name) = item.filename().to_str() else {
            continue;
        };
        let path = format!("{prefix}{name}");
        let mode = item.mode();
        let kind = if mode.is_tree() {
            let below = repo
                .find_object(item.oid())
                .map_err(|e| e.to_string())?
                .try_into_tree()
                .map_err(|e| e.to_string())?;
            list(repo, &below, &format!("{path}/"), out)?;
            continue;
        } else if mode.is_link() {
            Kind::Symlink
        } else if mode.is_commit() {
            Kind::Submodule
        } else {
            Kind::File {
                executable: mode.is_executable(),
            }
        };
        out.insert(path, (item.oid().to_owned(), kind));
    }
    Ok(())
}

/// The tag or commit a script is pinned to.
fn pinned<'r>(repo: &'r gix::Repository, name: &str) -> Result<gix::Commit<'r>, String> {
    if let Ok(mut tag) = repo.find_reference(&format!("refs/tags/{name}")) {
        return tag.peel_to_commit().map_err(|e| format!("tag {name}: {e}"));
    }
    let unknown = || format!("Ref {name} is neither a tag nor a commit of the source");
    if name.len() < 7 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unknown());
    }
    let commit = repo
        .rev_parse_single(name)
        .map_err(|_| unknown())?
        .object()
        .map_err(|_| unknown())?
        .try_into_commit()
        .map_err(|_| unknown())?;
    // not a branch that looks like a commit
    if commit.id().to_string().starts_with(&name.to_lowercase()) {
        Ok(commit)
    } else {
        Err(unknown())
    }
}

/// The files `script` asks for (D66), at its `Ref` or at the branch.
fn read_link(
    repo: &gix::Repository,
    branch: &gix::Commit<'_>,
    subpath: &str,
    script: &ScriptAction,
    max_bytes: u64,
    listings: &mut HashMap<gix::ObjectId, Listing>,
) -> Read {
    let commit = match &script.r#ref {
        Some(name) => pinned(repo, name)?,
        None => branch.clone(),
    };
    let id = commit.id().detach();
    let listing = match listings.entry(id) {
        std::collections::hash_map::Entry::Occupied(known) => known.into_mut(),
        std::collections::hash_map::Entry::Vacant(new) => {
            let mut listing = Listing::new();
            list(repo, &subtree(&commit, subpath)?, "", &mut listing)?;
            new.insert(listing)
        }
    };
    let mut files = ScriptFiles::new();
    let mut size = 0;
    for path in script.select(listing.keys().map(String::as_str))? {
        let (oid, kind) = listing[&path];
        let executable = match kind {
            Kind::File { executable } => executable,
            Kind::Symlink => return Err(format!("{path} is a symbolic link: not followed")),
            Kind::Submodule => return Err(format!("{path} is a submodule: not read")),
        };
        let header = repo.find_header(oid).map_err(|e| format!("{path}: {e}"))?;
        size += header.size();
        if size > max_bytes {
            return Err(format!(
                "the script's files are over runbook_files_max_bytes ({max_bytes} bytes), at {path}"
            ));
        }
        let content = repo.find_object(oid).map_err(|e| format!("{path}: {e}"))?;
        files.insert(path, ScriptFile::new(content.data.clone(), executable));
    }
    Ok((id.to_string(), files))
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
                executable: item.mode().is_executable(),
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
        let Fetched { sha, files, links } = fetch(
            work.to_str().unwrap(),
            "main",
            "fleet",
            Some("inventory"),
            &root.join("clone"),
            None,
            &[],
            1024,
        )
        .unwrap();
        assert!(links.is_empty());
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

    #[cfg(unix)]
    #[test]
    fn linked_scripts_are_read_at_the_branch_a_tag_or_a_commit() {
        let root = std::env::temp_dir().join(format!("sourcesync-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("work");
        let write = |path: &str, content: &str| {
            let path = work.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write("ops/tools/purge.sh", "v1\n");
        write("ops/tools/lib/common.sh", "lib\n");
        write("ops/tools/lib/old.pyc", "x");
        write("elsewhere.sh", "outside\n");
        std::os::unix::fs::symlink("purge.sh", work.join("ops/tools/link.sh")).unwrap();
        std::fs::set_permissions(
            work.join("ops/tools/purge.sh"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "one"]);

        let script = |keys: &str| -> ScriptAction {
            yaml_serde::from_str(&format!(
                "{{ Interpreter: Bash, Source: tools, Entrypoint: tools/purge.sh{keys} }}"
            ))
            .unwrap()
        };
        let clone = root.join("clone");
        let read = |links: &[ScriptAction], max: u64| {
            fetch(
                work.to_str().unwrap(),
                "main",
                "ops",
                None,
                &clone,
                None,
                links,
                max,
            )
            .unwrap()
        };
        let text = |read: &Read| {
            read.as_ref().unwrap().1["tools/purge.sh"]
                .text()
                .unwrap()
                .to_string()
        };
        let first = read(&[script("")], 1024);
        assert_eq!(text(&first.links[0]), "v1\n");
        let (commit, files) = first.links[0].as_ref().unwrap();
        assert_eq!(*commit, first.sha);
        assert!(files["tools/purge.sh"].is_executable());

        // the tag and the next commit come after the clone
        git(&work, &["tag", "-a", "v1.0", "-m", "one"]);
        write("ops/tools/purge.sh", "v2\n");
        git(&work, &["commit", "-q", "-am", "two"]);
        let next = read(
            &[
                script(""),
                script(", Ref: v1.0"),
                script(&format!(", Ref: {}", &first.sha[..10])),
                script(", Ref: main"),
                script(", Include: ['tools/lib/**'], Exclude: ['*.pyc']"),
                script(", Include: ['tools/*.sh']"),
                script(", Include: ['nothing/*']"),
            ],
            1024,
        );
        assert_eq!(text(&next.links[0]), "v2\n");
        assert_eq!(text(&next.links[1]), "v1\n");
        assert_eq!(text(&next.links[2]), "v1\n");
        let error = |index: usize| next.links[index].as_ref().unwrap_err();
        assert!(error(3).contains("neither a tag nor a commit"));
        assert_eq!(
            next.links[4].as_ref().unwrap().1.keys().collect::<Vec<_>>(),
            ["tools/lib/common.sh", "tools/purge.sh"]
        );
        assert!(error(5).contains("symbolic link"));
        assert!(error(6).contains("matches no file"));
        assert!(
            read(&[script("")], 2).links[0]
                .as_ref()
                .unwrap_err()
                .contains("runbook_files_max_bytes")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
