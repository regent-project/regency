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
            if state.steps.is_empty() {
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
        failed_actions: _,
    }) = state
    {
        entry.set_result(compliance.as_str());
        entry.set_error(error.clone().unwrap_or_default());
        if !items.is_empty() {
            entry.set_items_json(serde_json::to_string(items).unwrap_or_default());
        }
    }
    if let Some(raw) = report.and_then(|r| r.raw.as_ref()) {
        fill_raw(&mut entry, raw);
    }
    entry
}

/// D41: an entry from the report alone (search results).
pub fn report_entry(report: &ReportDoc) -> api::ReplEntry {
    let mut entry = api::ReplEntry::new();
    entry.set_job_id(report.job_id.as_str());
    entry.set_host_id(report.host_id.as_str());
    entry.set_state("COMPLETED");
    entry.set_created_at(report.created_at.timestamp_millis());
    entry.set_finished_at(report.finished_at.timestamp_millis());
    entry.set_mode(mode_to(report.mode));
    if let Some(info) = &report.repl {
        entry.set_repl(info_to(info));
    }
    entry.set_result(report.state.compliance.as_str());
    entry.set_error(report.state.error.clone().unwrap_or_default());
    if let Some(raw) = &report.raw {
        fill_raw(&mut entry, raw);
    }
    entry
}

fn fill_raw(entry: &mut api::ReplEntry, raw: &regencylib::model::RawSummary) {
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

/// D41: terminal output as text lines, escape sequences left out and each
/// line as last drawn (text after a carriage return replaces what was
/// before it).
pub fn output_lines(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parameters, then a final byte @ to ~
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\r' => plain.push(c),
            c if c.is_control() && c != '\t' => {}
            c => plain.push(c),
        }
    }
    plain
        .split('\n')
        .map(|line| {
            let line = line.trim_end_matches('\r');
            line.rsplit('\r').next().unwrap_or(line).to_string()
        })
        .collect()
}

pub const MATCH_LINES: usize = 5;
const MATCH_LINE_CHARS: usize = 300;

/// D41: the lines of `bytes` holding `query`, at most [`MATCH_LINES`], and
/// how many more there are.
pub fn matching_lines(bytes: &[u8], query: &str, match_case: bool) -> (Vec<String>, u32) {
    let needle = if match_case {
        query.to_string()
    } else {
        query.to_lowercase()
    };
    let mut lines = Vec::new();
    let mut more = 0u32;
    for line in output_lines(bytes) {
        let found = if match_case {
            line.contains(&needle)
        } else {
            line.to_lowercase().contains(&needle)
        };
        if !found {
            continue;
        }
        if lines.len() < MATCH_LINES {
            lines.push(line.chars().take(MATCH_LINE_CHARS).collect());
        } else {
            more += 1;
        }
    }
    (lines, more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_searched_as_drawn_on_the_terminal() {
        let bytes = b"\x1b[1;31mError\x1b[0m: disk full\r\n\x1b]0;title\x07ok\r\nprogress 10%\rprogress 100%\r\nERROR again\n";
        assert_eq!(
            output_lines(bytes),
            ["Error: disk full", "ok", "progress 100%", "ERROR again", ""]
        );
        let (lines, more) = matching_lines(bytes, "error", false);
        assert_eq!(lines, ["Error: disk full", "ERROR again"]);
        assert_eq!(more, 0);
        assert_eq!(matching_lines(bytes, "error", true).0, Vec::<String>::new());
        assert_eq!(matching_lines(bytes, "10%", false).0, Vec::<String>::new());
    }

    #[test]
    fn at_most_five_lines_are_listed() {
        let bytes = "x\n".repeat(8);
        let (lines, more) = matching_lines(bytes.as_bytes(), "x", true);
        assert_eq!(lines.len(), MATCH_LINES);
        assert_eq!(more, 3);
    }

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
