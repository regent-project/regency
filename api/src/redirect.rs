//! Plain HTTP arriving on api's HTTPS port (a typed `http://`, an old
//! bookmark) is answered with a redirect to the same URL over HTTPS instead
//! of a failed TLS handshake.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TLS_HANDSHAKE: u8 = 0x16;
const MAX_REQUEST: usize = 8 * 1024;

/// Whether the client starts with a TLS handshake record. Undecided
/// (nothing sent in time, error) counts as TLS: the handshake then fails or
/// times out as before.
pub async fn is_tls(tcp: &TcpStream) -> bool {
    let mut first = [0u8; 1];
    match tokio::time::timeout(Duration::from_secs(10), tcp.peek(&mut first)).await {
        Ok(Ok(1)) => first[0] == TLS_HANDSHAKE,
        _ => true,
    }
}

pub async fn to_https(mut tcp: TcpStream) {
    let mut request = Vec::with_capacity(1024);
    let read = async {
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < MAX_REQUEST {
            match tcp.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => request.extend_from_slice(&chunk[..n]),
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .is_err()
    {
        return;
    }
    let Some(location) = location(&request) else {
        return;
    };
    let body = "This server speaks HTTPS only.\n";
    let response = format!(
        "HTTP/1.1 308 Permanent Redirect\r\nLocation: {location}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tcp.write_all(response.as_bytes()).await;
    let _ = tcp.shutdown().await;
}

/// `https://<Host><path>` of an HTTP/1.x request; `None` for anything else
/// (HTTP/2 prior knowledge, garbage, no usable `Host`).
fn location(request: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(request).ok()?;
    let mut lines = text.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let (method, target, version) = (
        request_line.next()?,
        request_line.next()?,
        request_line.next()?,
    );
    if !version.starts_with("HTTP/1.")
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
    {
        return None;
    }
    let host = lines.take_while(|line| !line.is_empty()).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("host").then(|| value.trim())
    })?;
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b));
    if !host_ok {
        return None;
    }
    let path = if target.starts_with('/')
        && !target.starts_with("//")
        && target.bytes().all(|b| b.is_ascii_graphic())
    {
        target
    } else {
        "/"
    };
    Some(format!("https://{host}{path}"))
}

#[cfg(test)]
mod tests {
    use super::location;

    #[test]
    fn redirects_http1_to_the_same_url() {
        let request = b"GET /hosts?state=failed HTTP/1.1\r\nUser-Agent: x\r\nhost: regency-server:8080\r\n\r\n";
        assert_eq!(
            location(request).as_deref(),
            Some("https://regency-server:8080/hosts?state=failed")
        );
        assert_eq!(
            location(b"GET / HTTP/1.0\r\nHost: [::1]:8080\r\n\r\n").as_deref(),
            Some("https://[::1]:8080/")
        );
    }

    #[test]
    fn refuses_what_it_cannot_redirect_safely() {
        assert_eq!(location(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"), None);
        assert_eq!(location(b"GET / HTTP/1.1\r\n\r\n"), None);
        assert_eq!(
            location(b"GET / HTTP/1.1\r\nHost: evil.example/x\r\n\r\n"),
            None
        );
        assert_eq!(location(b"\x00\x01garbage"), None);
        assert_eq!(
            location(b"GET //evil.example/ HTTP/1.1\r\nHost: regency:8080\r\n\r\n").as_deref(),
            Some("https://regency:8080/")
        );
    }
}
