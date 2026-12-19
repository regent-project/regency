//! api client of the examples: `https://` URLs need the CA file in
//! `REGENCY_CA_FILE` (as `regencyctl` reads it), e.g. a copy of the
//! all-in-one's `/var/lib/regency/tls/ca.pem`.

use regencylib::api::regency_client::RegencyClient;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

pub async fn connect(url: &str) -> anyhow::Result<RegencyClient<Channel>> {
    let mut endpoint = Endpoint::from_shared(url.to_string())?;
    if url.starts_with("https://") {
        let path = std::env::var("REGENCY_CA_FILE")
            .ok()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("{url}: set REGENCY_CA_FILE to the server's CA (PEM)")
            })?;
        let pem = std::fs::read(&path).map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
        endpoint = endpoint
            .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(pem)))?;
    }
    Ok(RegencyClient::new(endpoint.connect().await?))
}
