//! First-start preparation of the all-in-one image: random secrets (service
//! account passwords, session and enrollment keys, bootstrap admin password)
//! and the TLS material (a built-in CA and a server certificate signed by it,
//! served by the agent gateway and by api's HTTPS port). Existing files are never overwritten, so a volume on the
//! state directory keeps them across restarts.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use rand::Rng;
use serde::Deserialize;
use tracing::{info, warn};

/// `[prepare]` section of `aio.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    /// Directory of the secret files (one secret per file, mode 0600).
    pub secrets_dir: Option<String>,
    /// Secrets generated at random when missing.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Secrets taken from an environment variable when it is set (else
    /// generated at random): name → variable.
    #[serde(default)]
    pub from_env: BTreeMap<String, String>,
    /// Secrets whose generated value is logged once (e.g. the bootstrap
    /// admin's initial password).
    #[serde(default)]
    pub announce: Vec<String>,
    pub tls: Option<TlsPrepare>,
    pub web_tls: Option<WebTlsPrepare>,
}

/// `[prepare.web_tls]`: the certificate api serves, chosen at every start:
/// the user's own when `own_cert` / `own_key` exist, else the generated
/// server certificate of `[prepare.tls]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebTlsPrepare {
    /// Where api reads its certificate chain and key (written here).
    pub cert: String,
    pub key: String,
    /// The user's own certificate chain and key (PEM; `${VAR}` expanded).
    pub own_cert: String,
    pub own_key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsPrepare {
    pub dir: String,
    /// DNS names of the server certificate (agent gateway and api).
    pub names: Vec<String>,
    /// D25: also put this machine's hostname, FQDN and IP addresses in it,
    /// so that regops agents on other machines can reach it by any of them.
    #[serde(default)]
    pub local_names: bool,
    #[serde(default = "default_days")]
    pub days: u32,
}

fn default_days() -> u32 {
    825
}

fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(content)
}

fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn run(prepare: &Prepare) -> Result<(), String> {
    if let Some(dir) = &prepare.secrets_dir {
        let names = prepare.secrets.iter().chain(prepare.from_env.keys());
        for name in names {
            let path = PathBuf::from(dir).join(name);
            if path.exists() {
                continue;
            }
            let from_env = prepare
                .from_env
                .get(name)
                .and_then(|var| std::env::var(var).ok())
                .filter(|v| !v.is_empty());
            let generated = from_env.is_none();
            let value = from_env.unwrap_or_else(random_secret);
            write_private(&path, value.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            if generated && prepare.announce.contains(name) {
                warn!(
                    secret = %name,
                    file = %path.display(),
                    value = %value,
                    "generated at first start (shown once): change it after logging in"
                );
            } else {
                info!(secret = %name, file = %path.display(), from_env = !generated, "secret prepared");
            }
        }
    }
    if let Some(tls) = &prepare.tls {
        prepare_tls(tls)?;
    }
    if let (Some(web), Some(tls)) = (&prepare.web_tls, &prepare.tls) {
        prepare_web_tls(web, tls)?;
    }
    Ok(())
}

fn prepare_web_tls(web: &WebTlsPrepare, tls: &TlsPrepare) -> Result<(), String> {
    let (own_cert, own_key) = (
        PathBuf::from(expand(&web.own_cert)),
        PathBuf::from(expand(&web.own_key)),
    );
    let read = |path: &Path| {
        std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let (cert, key, own) = match (own_cert.exists(), own_key.exists()) {
        (true, true) => {
            let (cert, key) = (read(&own_cert)?, read(&own_key)?);
            if !String::from_utf8_lossy(&cert).contains("-----BEGIN CERTIFICATE-----") {
                return Err(format!("{}: no PEM certificate", own_cert.display()));
            }
            if !String::from_utf8_lossy(&key).contains("PRIVATE KEY-----") {
                return Err(format!(
                    "{}: no unencrypted PEM private key",
                    own_key.display()
                ));
            }
            (cert, key, true)
        }
        (false, false) => {
            let dir = PathBuf::from(&tls.dir);
            (
                read(&dir.join("agent-gateway.pem"))?,
                read(&dir.join("agent-gateway.key"))?,
                false,
            )
        }
        (true, false) => {
            return Err(format!(
                "{} exists without {}",
                own_cert.display(),
                own_key.display()
            ));
        }
        (false, true) => {
            return Err(format!(
                "{} exists without {}",
                own_key.display(),
                own_cert.display()
            ));
        }
    };
    let (dest_cert, dest_key) = (PathBuf::from(&web.cert), PathBuf::from(&web.key));
    for path in [&dest_cert, &dest_key] {
        if path.exists() {
            std::fs::remove_file(path)
                .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
        }
    }
    write_private(&dest_key, &key)
        .map_err(|e| format!("cannot write {}: {e}", dest_key.display()))?;
    std::fs::write(&dest_cert, &cert)
        .map_err(|e| format!("cannot write {}: {e}", dest_cert.display()))?;
    if own {
        info!(cert = %own_cert.display(), "web UI and API: your own certificate");
    } else {
        info!("web UI and API: the generated certificate (built-in CA)");
    }
    Ok(())
}

fn prepare_tls(tls: &TlsPrepare) -> Result<(), String> {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
    let dir = PathBuf::from(&tls.dir);
    let (ca_cert, ca_key) = (dir.join("ca.pem"), dir.join("ca.key"));
    let (cert, key) = (dir.join("agent-gateway.pem"), dir.join("agent-gateway.key"));
    if cert.exists() && key.exists() {
        return Ok(());
    }
    let err = |e: rcgen::Error| e.to_string();
    let read = |path: &Path| {
        std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let now = time::OffsetDateTime::now_utc();
    // an existing CA signs the new certificate: enrolled agents keep trusting it
    let (ca_pem, ca_keypair) = if ca_cert.exists() && ca_key.exists() {
        let keypair = KeyPair::from_pem(&read(&ca_key)?).map_err(err)?;
        (read(&ca_cert)?, keypair)
    } else {
        let ca_keypair = KeyPair::generate().map_err(err)?;
        let mut ca_params = CertificateParams::default();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "regency all-in-one CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca_params.not_before = now - time::Duration::hours(1);
        ca_params.not_after = now + time::Duration::days(i64::from(tls.days));
        let ca = ca_params.self_signed(&ca_keypair).map_err(err)?;
        for path in [&ca_cert, &ca_key] {
            if path.exists() {
                std::fs::remove_file(path)
                    .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
            }
        }
        write_private(&ca_key, ca_keypair.serialize_pem().as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", ca_key.display()))?;
        std::fs::write(&ca_cert, ca.pem())
            .map_err(|e| format!("cannot write {}: {e}", ca_cert.display()))?;
        info!(dir = %dir.display(), "built-in CA generated");
        (ca.pem(), ca_keypair)
    };

    let mut names = configured_names(&tls.names);
    if tls.local_names {
        for name in local_names() {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let server_keypair = KeyPair::generate().map_err(err)?;
    // names parsing as IP addresses become IP SANs
    let mut params = CertificateParams::new(names.clone()).map_err(err)?;
    params.distinguished_name.push(
        DnType::CommonName,
        names.first().cloned().unwrap_or_default(),
    );
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(i64::from(tls.days));
    let issuer = rcgen::Issuer::from_ca_cert_pem(&ca_pem, ca_keypair).map_err(err)?;
    let server = params.signed_by(&server_keypair, &issuer).map_err(err)?;
    for path in [&cert, &key] {
        if path.exists() {
            std::fs::remove_file(path)
                .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
        }
    }
    write_private(&key, server_keypair.serialize_pem().as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", key.display()))?;
    std::fs::write(&cert, server.pem())
        .map_err(|e| format!("cannot write {}: {e}", cert.display()))?;
    info!(dir = %dir.display(), names = ?names, "server certificate generated (agent gateway and api, built-in CA)");
    Ok(())
}

/// `names` with `${VAR}` expanded, a value holding several names (comma or
/// space separated) split, empty ones dropped.
fn configured_names(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names.iter().flat_map(|n| {
        expand(n)
            .split([',', ' '])
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    }) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// This machine's hostname, FQDN and IP addresses (best effort: what cannot
/// be found is left out).
fn local_names() -> Vec<String> {
    let mut names = Vec::new();
    let mut add = |name: &str| {
        let name = name.trim().trim_end_matches('.').to_lowercase();
        let valid = !name.is_empty()
            && name != "localhost"
            && !name.starts_with("127.")
            && name != "::1"
            && (name.parse::<std::net::IpAddr>().is_ok()
                || name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'));
        if valid && !names.contains(&name) {
            names.push(name);
        }
    };
    let command = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default()
    };
    if let Ok(hostname) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        add(&hostname);
    }
    add(&command("hostname", &[]));
    add(&command("hostname", &["--fqdn"]));
    // every address of the host (Linux), else the one of the default route
    let all = command("hostname", &["-I"]);
    if all.trim().is_empty() {
        if let Some(ip) = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|socket| {
                socket.connect("192.0.2.1:9")?;
                socket.local_addr()
            })
            .ok()
            .map(|address| address.ip())
            .filter(|ip| !ip.is_unspecified())
        {
            add(&ip.to_string());
        }
    } else {
        for ip in all.split_whitespace() {
            // skip link-local IPv6 (needs a zone, useless in a URL)
            if !ip.to_lowercase().starts_with("fe80") {
                add(ip);
            }
        }
    }
    names
}

/// `${NAME}` and `${NAME:-default}` from the supervisor's environment.
pub fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &rest[start + 2..start + end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        let value = std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| default.map(str::to_string))
            .unwrap_or_default();
        out.push_str(&value);
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_with_defaults() {
        // SAFETY: test-local variable names
        unsafe {
            std::env::set_var("AIO_TEST_SET", "x");
            std::env::remove_var("AIO_TEST_UNSET");
        }
        assert_eq!(expand("a${AIO_TEST_SET}b"), "axb");
        assert_eq!(expand("${AIO_TEST_UNSET:-d}"), "d");
        assert_eq!(expand("${AIO_TEST_UNSET}"), "");
        assert_eq!(expand("plain"), "plain");
        assert_eq!(expand("${broken"), "${broken");
    }

    #[test]
    fn configured_names_expand_and_split() {
        // SAFETY: test-local variable names
        unsafe {
            std::env::set_var("AIO_TEST_NAMES", "regency.example.com, 10.0.0.5 localhost");
            std::env::remove_var("AIO_TEST_NO_NAMES");
        }
        let names = configured_names(&[
            "localhost".into(),
            "${AIO_TEST_NAMES}".into(),
            "${AIO_TEST_NO_NAMES}".into(),
        ]);
        assert_eq!(names, ["localhost", "regency.example.com", "10.0.0.5"]);
    }

    #[test]
    fn the_web_certificate_is_the_users_own_when_given() {
        let dir = std::env::temp_dir().join(format!("aio-web-{}", random_secret()));
        let tls = TlsPrepare {
            dir: dir.join("tls").display().to_string(),
            names: vec!["localhost".into()],
            local_names: false,
            days: 30,
        };
        let web = WebTlsPrepare {
            cert: dir.join("tls/web.pem").display().to_string(),
            key: dir.join("tls/web.key").display().to_string(),
            own_cert: dir.join("own/web.pem").display().to_string(),
            own_key: dir.join("own/web.key").display().to_string(),
        };
        let prepare = Prepare {
            secrets_dir: None,
            secrets: vec![],
            from_env: BTreeMap::new(),
            announce: vec![],
            tls: Some(tls),
            web_tls: Some(web),
        };
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        run(&prepare).unwrap();
        assert_eq!(read("tls/web.pem"), read("tls/agent-gateway.pem"));
        assert_eq!(read("tls/web.key"), read("tls/agent-gateway.key"));

        std::fs::create_dir_all(dir.join("own")).unwrap();
        let own = "-----BEGIN CERTIFICATE-----\nown\n-----END CERTIFICATE-----\n";
        std::fs::write(dir.join("own/web.pem"), own).unwrap();
        assert!(run(&prepare).unwrap_err().contains("without"));
        std::fs::write(
            dir.join("own/web.key"),
            "-----BEGIN PRIVATE KEY-----\nk\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        run(&prepare).unwrap();
        assert_eq!(read("tls/web.pem"), own);
        assert!(read("tls/web.key").contains("BEGIN PRIVATE KEY"));

        // removed: back to the generated one
        std::fs::remove_dir_all(dir.join("own")).unwrap();
        run(&prepare).unwrap();
        assert_eq!(read("tls/web.pem"), read("tls/agent-gateway.pem"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn secrets_and_tls_are_generated_once() {
        let dir = std::env::temp_dir().join(format!("aio-prepare-{}", random_secret()));
        let prepare = Prepare {
            secrets_dir: Some(dir.join("secrets").display().to_string()),
            secrets: vec!["a".into()],
            from_env: BTreeMap::new(),
            announce: vec![],
            tls: Some(TlsPrepare {
                dir: dir.join("tls").display().to_string(),
                names: vec!["localhost".into(), "regency".into()],
                local_names: true,
                days: 30,
            }),
            web_tls: None,
        };
        run(&prepare).unwrap();
        let first = std::fs::read_to_string(dir.join("secrets/a")).unwrap();
        assert_eq!(first.len(), 64);
        run(&prepare).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("secrets/a")).unwrap(),
            first
        );
        let pem = std::fs::read_to_string(dir.join("tls/agent-gateway.pem")).unwrap();
        assert!(pem.contains("BEGIN CERTIFICATE"));
        // the configured names come first, then this machine's
        let (_, der) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = der.parse_x509().unwrap();
        let sans: Vec<String> = cert
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert!(
            sans[0].contains("localhost") && sans[1].contains("regency"),
            "{sans:?}"
        );
        assert!(sans.len() >= 2 + local_names().len().min(1), "{sans:?}");
        assert!(dir.join("tls/ca.key").exists());

        let ca = std::fs::read_to_string(dir.join("tls/ca.pem")).unwrap();
        let ca_key = std::fs::read_to_string(dir.join("tls/ca.key")).unwrap();
        std::fs::remove_file(dir.join("tls/agent-gateway.pem")).unwrap();
        std::fs::remove_file(dir.join("tls/agent-gateway.key")).unwrap();
        run(&prepare).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("tls/ca.pem")).unwrap(), ca);
        let renewed = std::fs::read_to_string(dir.join("tls/agent-gateway.pem")).unwrap();
        assert_ne!(renewed, pem);
        let (_, ca_der) = x509_parser::pem::parse_x509_pem(ca.as_bytes()).unwrap();
        let (_, renewed_der) = x509_parser::pem::parse_x509_pem(renewed.as_bytes()).unwrap();
        let (ca_cert, renewed_cert) = (
            ca_der.parse_x509().unwrap(),
            renewed_der.parse_x509().unwrap(),
        );
        assert_eq!(renewed_cert.issuer(), ca_cert.subject());
        assert_eq!(
            std::fs::read_to_string(dir.join("tls/ca.key")).unwrap(),
            ca_key
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
