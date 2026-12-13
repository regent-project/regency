//! D42: `regencyctl` as the remote CLI of a regency instance: a plain gRPC
//! client of api (its RPCs, Cedar decisions, audit entries and
//! confirmations), with kubectl-like contexts and verbs.

pub mod commands;
pub mod context;
pub mod mcp;
pub mod output;

use std::io::{BufRead, IsTerminal};

use anyhow::Context as _;
use regency_client::api;
use regency_client::api::regency_client::RegencyClient;
use tonic::Request;
use tonic::metadata::MetadataValue;
use tonic::transport::{Certificate, Channel, ClientTlsConfig};

use context::{Config, Context, Credentials, Overrides, Resolved};

/// A failure with its exit code (design section 6).
#[derive(Debug)]
pub struct Exit {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Exit {}

pub fn exit(code: i32, message: impl Into<String>) -> anyhow::Error {
    Exit {
        code,
        message: message.into(),
    }
    .into()
}

pub const EXIT_ERROR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_AUTH: i32 = 3;
pub const EXIT_NOT_FOUND: i32 = 4;
pub const EXIT_PRECONDITION: i32 = 5;
pub const EXIT_NON_COMPLIANT: i32 = 10;
pub const EXIT_JOBS_FAILED: i32 = 11;
pub const EXIT_TIMEOUT: i32 = 124;

/// The exit code and the message of an error.
pub fn outcome(error: &anyhow::Error) -> (i32, String) {
    if let Some(exit) = error.downcast_ref::<Exit>() {
        return (exit.code, exit.message.clone());
    }
    if let Some(status) = error.downcast_ref::<tonic::Status>() {
        let code = match status.code() {
            tonic::Code::Unauthenticated | tonic::Code::PermissionDenied => EXIT_AUTH,
            tonic::Code::NotFound => EXIT_NOT_FOUND,
            tonic::Code::FailedPrecondition | tonic::Code::ResourceExhausted => EXIT_PRECONDITION,
            tonic::Code::InvalidArgument => EXIT_USAGE,
            _ => EXIT_ERROR,
        };
        let mut message = if status.message().is_empty() {
            format!("{:?}", status.code())
        } else {
            status.message().to_string()
        };
        if status.code() == tonic::Code::Unavailable {
            let mut source = std::error::Error::source(status);
            while let Some(cause) = source {
                let text = cause.to_string();
                if !message.contains(&text) {
                    message = format!("{message}: {text}");
                }
                source = cause.source();
            }
            message = format!("api unreachable: {message}");
        }
        return (code, message);
    }
    (EXIT_ERROR, format!("{error:#}"))
}

/// Flags every remote command takes.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct Globals {
    /// Context to use (default: the current one, or REGENCY_CONTEXT).
    #[arg(long, global = true)]
    pub context: Option<String>,
    /// api's address, overriding the context's (REGENCY_SERVER).
    #[arg(long, global = true)]
    pub server: Option<String>,
    /// Read the token from this file (REGENCY_TOKEN_FILE).
    #[arg(long, global = true)]
    pub token_file: Option<String>,
    /// D44: change reference sent with every command.
    #[arg(long, global = true, env = "REGENCY_TICKET")]
    pub ticket: Option<String>,
    /// Output format.
    #[arg(short = 'o', long, global = true, value_enum, default_value_t)]
    pub output: output::Format,
    /// Do not ask before destructive commands.
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
}

pub struct Client {
    pub api: RegencyClient<Channel>,
    pub context: Context,
    token: Option<String>,
    ticket: Option<String>,
}

pub fn files() -> (std::path::PathBuf, std::path::PathBuf) {
    let config = context::config_path();
    let credentials = context::credentials_path(&config);
    (config, credentials)
}

pub fn resolve(globals: &Globals) -> anyhow::Result<Resolved> {
    let (config_path, credentials_path) = files();
    let config = Config::load(&config_path)?;
    let credentials = Credentials::load(&credentials_path)?;
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    context::resolve(
        &Overrides {
            context: globals.context.clone(),
            server: globals.server.clone(),
            token_file: globals.token_file.clone(),
        },
        &env,
        &config,
        &credentials,
    )
    .map_err(|e| exit(EXIT_USAGE, format!("{e:#}")))
}

impl Client {
    pub async fn connect(resolved: Resolved, ticket: Option<String>) -> anyhow::Result<Self> {
        context::check_plaintext(&resolved.context).map_err(|e| exit(EXIT_USAGE, e.to_string()))?;
        if let Some(ticket) = &ticket
            && (!ticket.is_ascii() || ticket.len() > 200)
        {
            return Err(exit(
                EXIT_USAGE,
                "the change reference must be ASCII, at most 200 characters",
            ));
        }
        let server = resolved.context.server.clone();
        let mut endpoint = Channel::from_shared(server.clone())
            .with_context(|| format!("server address {server}"))?;
        if server.starts_with("https://") {
            let mut tls = ClientTlsConfig::new().with_native_roots();
            if let Some(ca) = &resolved.context.ca_file {
                let pem = std::fs::read(context::expand_home(ca))
                    .with_context(|| format!("reading the CA file {ca}"))?;
                tls = tls.ca_certificate(Certificate::from_pem(pem));
            }
            if let Some(name) = &resolved.context.server_name {
                tls = tls.domain_name(name.clone());
            }
            endpoint = endpoint.tls_config(tls)?;
        }
        let channel = endpoint
            .connect_timeout(std::time::Duration::from_secs(10))
            .connect_lazy();
        Ok(Self {
            api: RegencyClient::new(channel).max_decoding_message_size(64 * 1024 * 1024),
            context: resolved.context,
            token: resolved.token,
            ticket,
        })
    }

    pub fn signed_in(&self) -> bool {
        self.token.is_some()
    }

    /// The request with the caller's token and change reference.
    pub fn req<T>(&self, message: T) -> Request<T> {
        let mut request = Request::new(message);
        if let Some(token) = &self.token
            && let Ok(value) = MetadataValue::try_from(format!("Bearer {token}"))
        {
            request.metadata_mut().insert("authorization", value);
        }
        if let Some(ticket) = &self.ticket
            && let Ok(value) = MetadataValue::try_from(ticket.as_str())
        {
            request.metadata_mut().insert("regency-ticket", value);
        }
        request
    }
}

/// Unique, without `:` (command ids are parts of job keys).
pub fn command_id(kind: &str) -> String {
    format!(
        "cli-{kind}-{}-{:08x}",
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u32>()
    )
}

pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// A line typed by the user (the question on stderr).
pub fn prompt(question: &str) -> anyhow::Result<String> {
    eprint!("{question}");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// `y` to go on; `--yes` or no terminal (then refused).
pub fn confirm(globals: &Globals, question: &str) -> anyhow::Result<()> {
    if globals.yes {
        return Ok(());
    }
    if !interactive() {
        return Err(exit(
            EXIT_PRECONDITION,
            format!("{question} (no terminal to ask: give --yes)"),
        ));
    }
    let answer = prompt(&format!("{question} [y/N] "))?;
    if matches!(answer.as_str(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        Err(exit(EXIT_PRECONDITION, "not confirmed"))
    }
}

/// `-l` accepts regency's selector (`{env="prod"}`) or kubectl-like pairs
/// (`env=prod,role!=db`, `name=~web.*`).
pub fn selector_text(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || text.starts_with('{') {
        return text.to_string();
    }
    let pairs: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|pair| {
            for op in ["!=", "=~", "!~", "=="] {
                if let Some((key, value)) = pair.split_once(op) {
                    let op = if op == "==" { "=" } else { op };
                    return format!("{}{op}\"{}\"", key.trim(), quote(value.trim()));
                }
            }
            match pair.split_once('=') {
                Some((key, value)) => format!("{}=\"{}\"", key.trim(), quote(value.trim())),
                None => format!("{pair}!=\"\""),
            }
        })
        .collect();
    format!("{{{}}}", pairs.join(", "))
}

fn quote(value: &str) -> String {
    value
        .trim_matches('"')
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

pub fn host_selector(
    hosts: &[String],
    assignments: &[String],
    selector: Option<&str>,
) -> api::HostSelector {
    api::HostSelector {
        hosts: hosts.to_vec(),
        labels: Default::default(),
        assignments: assignments.to_vec(),
        selector: selector.map(selector_text).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_pairs_become_a_selector() {
        assert_eq!(selector_text(r#"{env="prod"}"#), r#"{env="prod"}"#);
        assert_eq!(
            selector_text("env=prod, role!=db,name=~web.*"),
            r#"{env="prod", role!="db", name=~"web.*"}"#
        );
        assert_eq!(selector_text("canary"), r#"{canary!=""}"#);
        assert_eq!(selector_text(""), "");
    }

    #[test]
    fn errors_map_to_exit_codes() {
        let code = |status: tonic::Status| outcome(&anyhow::Error::from(status)).0;
        assert_eq!(code(tonic::Status::permission_denied("no")), EXIT_AUTH);
        assert_eq!(code(tonic::Status::unauthenticated("no")), EXIT_AUTH);
        assert_eq!(code(tonic::Status::not_found("no")), EXIT_NOT_FOUND);
        assert_eq!(
            code(tonic::Status::failed_precondition("no")),
            EXIT_PRECONDITION
        );
        assert_eq!(code(tonic::Status::unavailable("no")), EXIT_ERROR);
        assert_eq!(
            outcome(&exit(EXIT_TIMEOUT, "late")),
            (124, "late".to_string())
        );
        assert!(!command_id("run").contains(':'));
    }
}
