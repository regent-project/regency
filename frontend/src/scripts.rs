//! D66: scripts linked to a Git source, as last read by sourcesync, and the
//! version of a runbook (`DescribeRunbook`).

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::{api, authed, client};

/// While a link was never read, ask again after this long.
const PENDING_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

pub type Described = RwSignal<Option<api::DescribeRunbookResponse>>;

/// Source and name of the runbook a dialog shows.
pub type Shown = Memo<Option<(String, String)>>;

/// Load what is known of the runbook shown into `into`, again as long as one
/// of its scripts is waiting for its first read.
pub fn load_described(session: Session, shown: Shown, into: Described) {
    let Some(wanted) = shown.try_get_untracked().flatten() else {
        return;
    };
    spawn_local(async move {
        let request = api::DescribeRunbookRequest {
            source_id: wanted.0.clone(),
            name: wanted.1.clone(),
        };
        let answer = client()
            .describe_runbook(authed(request, &session.token()))
            .await;
        // the dialog may be closed or show another runbook by now
        if shown.try_get_untracked().flatten() != Some(wanted) {
            return;
        }
        match answer {
            Ok(response) => {
                let response = response.into_inner();
                if response.scripts.iter().any(is_pending) {
                    set_timeout(move || load_described(session, shown, into), PENDING_EVERY);
                }
                let _ = into.try_set(Some(response));
            }
            Err(status) => {
                session.check(&status);
            }
        }
    });
}

fn is_pending(script: &api::LinkedScript) -> bool {
    script.files.is_empty() && script.version.as_ref().is_some_and(|v| v.commit.is_empty())
}

pub fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

/// `tools/bin/purge.sh at 1a2b3c4d`, one per linked script.
pub fn version_text(version: &api::RunbookVersion) -> String {
    let scripts: Vec<String> = version
        .scripts
        .iter()
        .map(|s| format!("{}/{} at {}", s.source, s.entrypoint, short(&s.commit)))
        .collect();
    format!("{}: {}", version.name, scripts.join(", "))
}

/// Which scripts of Git sources a job ran.
pub fn versions_view(versions: &[api::RunbookVersion]) -> impl IntoView + use<> {
    let lines: Vec<(String, String)> = versions
        .iter()
        .filter(|v| !v.scripts.is_empty())
        .map(|v| {
            let commits: Vec<&str> = v.scripts.iter().map(|s| s.commit.as_str()).collect();
            (version_text(v), commits.join("\n"))
        })
        .collect();
    (!lines.is_empty()).then(|| {
        lines
            .into_iter()
            .map(|(text, commits)| view! { <p class="muted small" title=commits>"Runbook " {text}</p> })
            .collect_view()
    })
}

/// The runbook's last run, and whether what runs changed since.
#[component]
pub fn LastRunLine(described: Described) -> impl IntoView {
    move || {
        described.with(|d| {
            let d = d.as_ref()?;
            let error = (!d.error.is_empty())
                .then(|| view! { <p class="warning">"⚠ Cannot run: " {d.error.clone()}</p> });
            let last = d.last_run.as_ref().map(|job| {
                let result = if job.compliance.is_empty() {
                    job.state.to_lowercase()
                } else {
                    job.compliance.replace('_', " ")
                };
                view! {
                    <p class="muted small">"Last run " {crate::ux::when(job.created_at)} " on "
                        {crate::links::host(&job.host_id)} ": " {result}
                        {d.changed_since.then(|| view! { " " <span class="tag warn">"changed since"</span> })}
                    </p>
                }
            });
            Some(view! { {error}{last} })
        })
    }
}

/// The files read for one link: commit, last error, content on demand.
#[component]
pub fn LinkedFiles(
    described: Described,
    /// Source, ref and entrypoint, as in the form.
    #[prop(into)]
    link: Signal<(String, String, String)>,
) -> impl IntoView {
    move || {
        let (source, git_ref, entrypoint) = link.get();
        described.with(|d| {
            let d = d.as_ref()?;
            let script = d.scripts.iter().find(|s| {
                s.version.as_ref().is_some_and(|v| {
                    v.source == source && v.r#ref == git_ref && v.entrypoint == entrypoint
                })
            })?;
            let commit = script
                .version
                .as_ref()
                .map(|v| v.commit.clone())
                .unwrap_or_default();
            let error = (!script.error.is_empty()).then(|| {
                let kept = if script.files.is_empty() {
                    ""
                } else {
                    " (the files below stay in use)"
                };
                view! { <p class="warning">"⚠ " {script.error.clone()} {kept}</p> }
            });
            let total: u64 = script.files.iter().map(|f| f.size).sum();
            let files = script
                .files
                .iter()
                .map(|file| {
                    let head = format!("{} · {}", file.path, size(file.size));
                    if file.binary {
                        view! { <div class="linked-file">{head} " · binary"</div> }.into_any()
                    } else {
                        view! {
                            <details class="linked-file"><summary>{head}</summary><pre>{file.text.clone()}</pre></details>
                        }
                        .into_any()
                    }
                })
                .collect_view();
            Some(view! {
                <div class="linked-files">
                    {error}
                    {(!commit.is_empty()).then(|| view! {
                        <p class="muted small" title=commit.clone()>
                            {format!("{}, {} · commit {}", crate::ux::count(script.files.len(), "file"), size(total), short(&commit))}
                        </p>
                    })}
                    {files}
                </div>
            })
        })
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

/// The interpreter a file's extension suggests, and its program when it is
/// none of the known ones; `current` stays when it fits.
pub fn suggested(entrypoint: &str, current: &str) -> Option<(&'static str, &'static str)> {
    let (_, extension) = entrypoint.rsplit('/').next()?.rsplit_once('.')?;
    let suggestion = match extension.to_ascii_lowercase().as_str() {
        "sh" if current == "Sh" => return None,
        "sh" | "bash" => ("Bash", ""),
        "ps1" if current == "PowerShell" => return None,
        "ps1" => ("Pwsh", ""),
        "py" => ("Python", ""),
        "cmd" | "bat" => ("Cmd", ""),
        "pl" => ("Other", "perl"),
        "rb" => ("Other", "ruby"),
        _ => return None,
    };
    (suggestion.0 != current).then_some(suggestion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreter_follows_the_extension() {
        assert_eq!(suggested("bin/a.py", "Bash"), Some(("Python", "")));
        assert_eq!(suggested("a.sh", "Sh"), None);
        assert_eq!(suggested("a.sh", "Python"), Some(("Bash", "")));
        assert_eq!(suggested("a.ps1", "PowerShell"), None);
        assert_eq!(suggested("a.pl", "Bash"), Some(("Other", "perl")));
        assert_eq!(suggested("dir.py/run", "Bash"), None);
    }

    #[test]
    fn versions_name_their_commits() {
        let version = api::RunbookVersion {
            name: "purge".into(),
            revision: "r".into(),
            scripts: vec![api::ScriptVersion {
                source: "tools".into(),
                r#ref: String::new(),
                entrypoint: "bin/purge.sh".into(),
                commit: "1a2b3c4d5e6f".into(),
            }],
        };
        assert_eq!(
            version_text(&version),
            "purge: tools/bin/purge.sh at 1a2b3c4d"
        );
    }
}
