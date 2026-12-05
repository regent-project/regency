//! REPL mode (D34): checking a `ReplRun` request into a REPL command, and
//! presenting REPL jobs and reports.

use regencylib::model::{HostState, JobDoc, ReportDoc};
use regencylib::proto as api;
use regencylib::repl::{ReplAction, ReplInfo, ReplKind, ReplRequest};
use regent_sdk::PtySize;
use regent_sdk::engine::ansible::AnsibleModuleCall;
use regent_sdk::task::Mode;
use tonic::Status;

use crate::convert::{ad_hoc_from_yaml, mode_from, mode_to};

/// Longest input accepted (a line, an attribute or a module call).
const MAX_INPUT: usize = 64 * 1024;

pub fn kind_from(kind: api::ReplKind) -> Result<ReplKind, Status> {
    match kind {
        api::ReplKind::Raw => Ok(ReplKind::Raw),
        api::ReplKind::Regent => Ok(ReplKind::Regent),
        api::ReplKind::Ansible => Ok(ReplKind::Ansible),
        _ => Err(Status::invalid_argument(
            "kind must be RAW, REGENT or ANSIBLE",
        )),
    }
}

pub fn kind_to(kind: ReplKind) -> api::ReplKind {
    match kind {
        ReplKind::Raw => api::ReplKind::Raw,
        ReplKind::Regent => api::ReplKind::Regent,
        ReplKind::Ansible => api::ReplKind::Ansible,
    }
}

/// The REPL command of a request, and the mode it runs in (raw: Apply, as it
/// may change anything).
pub fn request(
    message: &api::ReplRunRequest,
    principal: &str,
) -> Result<(ReplRequest, Mode), Status> {
    let session_id = message.session_id().to_string();
    if session_id.is_empty() || session_id.contains(':') || session_id.len() > 128 {
        return Err(Status::invalid_argument(
            "session_id is required (at most 128 characters, no `:`)",
        ));
    }
    let kind = kind_from(message.kind())?;
    let input = message.input().to_string();
    if input.trim().is_empty() {
        return Err(Status::invalid_argument("input is empty"));
    }
    if input.len() > MAX_INPUT {
        return Err(Status::invalid_argument("input longer than 64 KiB"));
    }
    let cwd = Some(message.cwd().to_string()).filter(|cwd| !cwd.is_empty());
    let (action, mode) = match kind {
        ReplKind::Raw => {
            if input.contains('\0') {
                return Err(Status::invalid_argument(
                    "the command line holds a NUL byte",
                ));
            }
            let size = |value: u32, default: u16| {
                if value == 0 {
                    default
                } else {
                    value.clamp(10, 1000) as u16
                }
            };
            let pty = PtySize {
                cols: size(message.cols(), PtySize::default().cols),
                rows: size(message.rows(), PtySize::default().rows),
            };
            (
                ReplAction::Raw {
                    line: input.clone(),
                    pty,
                },
                Mode::Apply,
            )
        }
        ReplKind::Regent => {
            let state = ad_hoc_from_yaml(&input)
                .map_err(|e| Status::invalid_argument(format!("not an attribute (YAML): {e}")))?;
            if state.attributes.is_empty() {
                return Err(Status::invalid_argument("no attribute to run"));
            }
            (ReplAction::Regent(state), mode_from(message.mode())?)
        }
        ReplKind::Ansible => {
            let call = ansible_call(&input, message.r#become())
                .map_err(|e| Status::invalid_argument(format!("not a module call: {e}")))?;
            (ReplAction::Ansible(call), mode_from(message.mode())?)
        }
    };
    let request = ReplRequest {
        info: ReplInfo {
            session_id,
            kind,
            input,
            cwd: if kind == ReplKind::Raw { cwd } else { None },
            principal: principal.to_string(),
            timeout_sec: u64::from(message.timeout_sec()),
        },
        action,
    };
    Ok((request, mode))
}

/// An Ansible module call: ansible-console's one-line form, or YAML
/// `{Module, Args, Become}`.
pub fn ansible_call(input: &str, r#become: bool) -> Result<AnsibleModuleCall, String> {
    let trimmed = input.trim();
    let looks_yaml = trimmed.contains('\n') || trimmed.starts_with("Module:");
    let call = if looks_yaml {
        yaml_serde::from_str::<AnsibleModuleCall>(trimmed).map_err(|e| e.to_string())?
    } else {
        AnsibleModuleCall::from_line(trimmed, r#become)?
    };
    call.check()?;
    Ok(call)
}

pub fn info_to(info: &ReplInfo) -> api::ReplCommandInfo {
    let mut message = api::ReplCommandInfo::new();
    message.set_session_id(info.session_id.as_str());
    message.set_kind(kind_to(info.kind));
    message.set_input(info.input.as_str());
    message.set_cwd(info.cwd.clone().unwrap_or_default());
    message.set_principal(info.principal.as_str());
    message.set_timeout_sec(info.timeout_sec.min(u64::from(u32::MAX)) as u32);
    message
}

/// One REPL command on one host, from its job and (once finished) its
/// report.
pub fn entry(job: &JobDoc, report: Option<&ReportDoc>) -> api::ReplEntry {
    let mut entry = api::ReplEntry::new();
    entry.set_job_id(job.job_id.as_str());
    entry.set_host_id(job.host_id.as_str());
    entry.set_state(job.state.as_str());
    entry.set_created_at(job.created_at.timestamp_millis());
    entry.set_mode(mode_to(job.mode));
    if let Some(info) = job.repl.as_ref().or(report.and_then(|r| r.repl.as_ref())) {
        entry.set_repl(info_to(info));
    }
    if let Some(reference) = &job.report {
        entry.set_report_month(reference.month.as_str());
        entry.set_finished_at(reference.finished_at.timestamp_millis());
    }
    let state = report.map(|r| &r.state).or(job.result.as_ref());
    if let Some(HostState {
        compliance,
        items,
        error,
    }) = state
    {
        entry.set_result(compliance.as_str());
        entry.set_error(error.clone().unwrap_or_default());
        if !items.is_empty() {
            entry.set_items_json(serde_json::to_string(items).unwrap_or_default());
        }
    }
    if let Some(raw) = report.and_then(|r| r.raw.as_ref()) {
        if let Some(status) = raw.exit_status {
            entry.set_exit_status(status);
        }
        entry.set_signal(raw.signal.clone().unwrap_or_default());
        entry.set_stopped(raw.stopped.clone().unwrap_or_default());
        entry.set_output_bytes(raw.output_bytes);
        entry.set_truncated(raw.truncated);
        entry.set_terminal_refused(raw.terminal_refused);
        use base64::Engine as _;
        if let Ok(preview) = base64::engine::general_purpose::STANDARD.decode(&raw.preview) {
            entry.set_preview(preview);
        }
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: api::ReplKind, input: &str) -> api::ReplRunRequest {
        let mut message = api::ReplRunRequest::new();
        message.set_session_id("s1");
        message.set_kind(kind);
        message.set_input(input);
        message.set_mode(api::Mode::Assess);
        message
    }

    #[test]
    fn raw_lines_run_as_apply_in_their_directory() {
        let mut raw = message(api::ReplKind::Raw, "ls -l");
        raw.set_cwd("/etc");
        raw.set_cols(132);
        let (request, mode) = request(&raw, "User::\"alice\"").unwrap();
        assert_eq!(mode, Mode::Apply, "a raw command may change anything");
        assert_eq!(request.info.cwd.as_deref(), Some("/etc"));
        let ReplAction::Raw { line, pty } = &request.action else {
            panic!("not raw");
        };
        assert_eq!(line, "ls -l");
        assert_eq!((pty.cols, pty.rows), (132, 24));
        assert!(super::request(&message(api::ReplKind::Raw, "  "), "a").is_err());
        assert!(super::request(&message(api::ReplKind::Raw, "a\0b"), "a").is_err());
    }

    #[test]
    fn sessions_cannot_forge_keys() {
        let mut raw = message(api::ReplKind::Raw, "ls");
        raw.set_session_id("s:other");
        assert!(request(&raw, "a").is_err());
        raw.set_session_id("");
        assert!(request(&raw, "a").is_err());
    }

    #[test]
    fn ansible_lines_and_yaml() {
        let (request, mode) = request(
            &message(api::ReplKind::Ansible, "apt name=htop state=present"),
            "a",
        )
        .unwrap();
        assert_eq!(mode, Mode::Assess);
        let ReplAction::Ansible(call) = &request.action else {
            panic!("not ansible");
        };
        assert_eq!(call.module, "ansible.builtin.apt");
        assert!(request.info.cwd.is_none());
        let call = ansible_call(
            "Module: ansible.builtin.copy\nArgs:\n  dest: /tmp/x\n  content: hi\n",
            false,
        )
        .unwrap();
        assert_eq!(call.module, "ansible.builtin.copy");
        assert!(ansible_call("Module: x\nArgs: [1]\n", false).is_err());
    }

    #[test]
    fn regent_needs_an_attribute() {
        let yaml = "Name: motd\nBecome: !None\nDetail: !LineInFile\n  FilePath: /etc/motd\n  State: !Present\n    Create: true\n  Line: !Raw hi\n";
        let (request, _) = request(&message(api::ReplKind::Regent, yaml), "a").unwrap();
        assert!(matches!(request.action, ReplAction::Regent(_)));
        assert!(super::request(&message(api::ReplKind::Regent, "Nope: 1"), "a").is_err());
    }
}
