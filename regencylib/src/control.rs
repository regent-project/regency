//! The cancellation stream `regency.control` (D7), over the RabbitMQ stream
//! protocol: api appends [`CancelRequest`]s and [`PauseNotice`]s (D45),
//! runners follow it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use rabbitmq_stream_client::types::{Message, OffsetSpecification};
use rabbitmq_stream_client::{Environment, NoDedup, Producer};
use regent_sdk::secrets::SecretProvidersPool;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config::{RabbitMqConfig, resolve_secret};
use crate::messages::{CancelRequest, PauseNotice};
use crate::topology::STREAM_CONTROL;

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("RabbitMQ stream: {0}")]
    Stream(String),
    #[error("configuration: {0}")]
    Config(String),
}

/// Stream-protocol environment from the `[rabbitmq]` section.
pub async fn environment(
    config: &RabbitMqConfig,
    secrets: &SecretProvidersPool,
) -> Result<Environment, ControlError> {
    let mut builder = Environment::builder()
        .host(&config.stream_host)
        .port(config.stream_port)
        .virtual_host(&config.vhost);
    if let Some(username) = &config.username {
        builder = builder.username(username);
    }
    // TLS follows the AMQP URL (D19): without a CA the stream client does
    // not verify the broker, which the level checks forbid from level 2
    if config.uses_tls() {
        let material = config
            .tls(secrets)
            .await
            .map_err(|e| ControlError::Config(e.to_string()))?;
        let mut tls = rabbitmq_stream_client::TlsConfiguration::builder().enable(true);
        if let Some(ca_file) = &config.ca_file {
            tls = tls.add_root_certificates(ca_file);
        }
        if let (Some(cert_file), Some(key_file)) = (
            &config.cert_file,
            material
                .key_file("stream-client.key")
                .map_err(|e| ControlError::Config(e.to_string()))?,
        ) {
            tls = tls.add_client_certificates_keys(cert_file, key_file);
        }
        builder = builder.tls(
            tls.build()
                .map_err(|e| ControlError::Config(e.to_string()))?,
        );
    }
    let password;
    if let Some(reference) = &config.password {
        password = resolve_secret(secrets, reference)
            .await
            .map_err(|e| ControlError::Config(e.to_string()))?;
        builder = builder.password(&password);
    }
    builder
        .build()
        .await
        .map_err(|e| ControlError::Stream(e.to_string()))
}

/// Appends cancel request (api).
pub struct CancelPublisher {
    producer: Producer<NoDedup>,
}

impl CancelPublisher {
    pub async fn new(environment: &Environment) -> Result<Self, ControlError> {
        let producer = environment
            .producer()
            .build(STREAM_CONTROL)
            .await
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        Ok(Self { producer })
    }

    pub async fn publish(&self, request: &CancelRequest) -> Result<(), ControlError> {
        let body = request
            .to_bytes()
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        self.send(body).await
    }

    /// D45
    pub async fn publish_pause(&self, notice: &PauseNotice) -> Result<(), ControlError> {
        let body = notice
            .to_bytes()
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        self.send(body).await
    }

    pub async fn send(&self, body: Vec<u8>) -> Result<(), ControlError> {
        let status = self
            .producer
            .send_with_confirm(Message::builder().body(body).build())
            .await
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        if status.confirmed() {
            Ok(())
        } else {
            Err(ControlError::Stream(
                "control message not confirmed".to_string(),
            ))
        }
    }
}

/// Appends messages to a stream (D60: `regency.auth`).
pub struct StreamPublisher {
    producer: Producer<NoDedup>,
}

impl StreamPublisher {
    pub async fn new(environment: &Environment, stream: &str) -> Result<Self, ControlError> {
        let producer = environment
            .producer()
            .build(stream)
            .await
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        Ok(Self { producer })
    }

    pub async fn send(&self, body: Vec<u8>) -> Result<(), ControlError> {
        let status = self
            .producer
            .send_with_confirm(Message::builder().body(body).build())
            .await
            .map_err(|e| ControlError::Stream(e.to_string()))?;
        if status.confirmed() {
            Ok(())
        } else {
            Err(ControlError::Stream("message not confirmed".to_string()))
        }
    }
}

/// Follow `stream` from `now - lookback` until `cancel`, calling
/// `on_message` with each message's bytes; resubscribes on errors.
/// `on_ready(true)` once subscribed.
pub async fn follow_stream(
    stream: &'static str,
    config: RabbitMqConfig,
    secrets: SecretProvidersPool,
    lookback: Duration,
    cancel: CancellationToken,
    on_ready: impl Fn(bool),
    mut on_message: impl FnMut(&[u8]),
) {
    let mut delay = Duration::from_millis(500);
    while !cancel.is_cancelled() {
        let subscribed = async {
            let environment = environment(&config, &secrets).await?;
            let start = chrono::Utc::now().timestamp_millis() - lookback.as_millis() as i64;
            environment
                .consumer()
                .offset(OffsetSpecification::Timestamp(start))
                .build(stream)
                .await
                .map_err(|e| ControlError::Stream(e.to_string()))
        }
        .await;
        let mut consumer = match subscribed {
            Ok(consumer) => consumer,
            Err(e) => {
                on_ready(false);
                warn!(stream, error = %e, retry_in_ms = delay.as_millis() as u64, "cannot follow stream");
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        info!(
            stream,
            lookback_sec = lookback.as_secs(),
            "following stream"
        );
        on_ready(true);
        delay = Duration::from_millis(500);
        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => return,
                next = consumer.next() => next,
            };
            match next {
                Some(Ok(delivery)) => {
                    if let Some(data) = delivery.message().data() {
                        on_message(data);
                    }
                }
                Some(Err(e)) => warn!(stream, error = %e, "stream delivery error"),
                None => {
                    warn!(stream, "stream consumer ended, resubscribing");
                    on_ready(false);
                    break;
                }
            }
        }
    }
}

/// What a runner knows about cancels: an expiring set of cancelled job ids,
/// plus the cancellation tokens of its running tasks.
#[derive(Clone)]
pub struct Cancels {
    inner: Arc<Mutex<CancelsInner>>,
    retention: Duration,
    ids: Arc<AtomicU64>,
}

struct CancelsInner {
    cancelled: HashMap<String, Instant>,
    running: HashMap<String, Vec<(u64, CancellationToken)>>,
}

impl Cancels {
    /// `retention`: how long a cancellation is remembered (the look-back window).
    pub fn new(retention: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CancelsInner {
                cancelled: HashMap::new(),
                running: HashMap::new(),
            })),
            retention,
            ids: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Record a cancellation; cancels the task if it runs here. Returns whether it
    /// was running.
    pub fn cancel(&self, job_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("cancels lock");
        let now = Instant::now();
        let retention = self.retention;
        inner
            .cancelled
            .retain(|_, at| now.duration_since(*at) < retention);
        inner.cancelled.insert(job_id.to_string(), now);
        match inner.running.get(job_id) {
            Some(tokens) => {
                for (_, token) in tokens {
                    token.cancel();
                }
                true
            }
            None => false,
        }
    }

    pub fn is_cancelled(&self, job_id: &str) -> bool {
        self.inner
            .lock()
            .expect("cancels lock")
            .cancelled
            .contains_key(job_id)
    }

    /// Register a running task; its token is cancelled by a later cancellation.
    /// `None` if the job is already cancelled.
    pub fn start(&self, job_id: &str, token: CancellationToken) -> Option<RunningGuard> {
        let mut inner = self.inner.lock().expect("cancels lock");
        if inner.cancelled.contains_key(job_id) {
            return None;
        }
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        inner
            .running
            .entry(job_id.to_string())
            .or_default()
            .push((id, token));
        Some(RunningGuard {
            cancels: self.clone(),
            job_id: job_id.to_string(),
            id,
        })
    }
}

/// Unregisters a running task when dropped.
pub struct RunningGuard {
    cancels: Cancels,
    job_id: String,
    id: u64,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        let mut inner = self.cancels.inner.lock().expect("cancels lock");
        if let Some(tokens) = inner.running.get_mut(&self.job_id) {
            tokens.retain(|(id, _)| *id != self.id);
            if tokens.is_empty() {
                inner.running.remove(&self.job_id);
            }
        }
    }
}

/// D45: what a runner knows about paused hosts, from the stream's
/// [`PauseNotice`]s (the newest per host wins).
#[derive(Clone, Default)]
pub struct Pauses {
    inner: Arc<Mutex<HashMap<String, PauseNotice>>>,
}

impl Pauses {
    pub fn note(&self, notice: PauseNotice) {
        let mut inner = self.inner.lock().expect("pauses lock");
        if inner
            .get(&notice.host_id)
            .is_some_and(|known| known.at > notice.at)
        {
            return;
        }
        inner.insert(notice.host_id.clone(), notice);
    }

    /// The pause of a host, if it holds now.
    pub fn paused(&self, host_id: &str) -> Option<crate::model::HostPause> {
        let now = chrono::Utc::now();
        let mut inner = self.inner.lock().expect("pauses lock");
        inner.retain(|_, notice| notice.pause.as_ref().is_some_and(|p| p.is_active(now)));
        inner.get(host_id).and_then(|notice| notice.pause.clone())
    }
}

/// Follow `regency.control` from `now - lookback`, feeding `cancels` and `pauses`, until
/// `cancel`; resubscribes on errors. `on_ready(true)` once subscribed.
pub async fn follow(
    config: RabbitMqConfig,
    secrets: SecretProvidersPool,
    cancels: Cancels,
    pauses: Pauses,
    lookback: Duration,
    cancel: CancellationToken,
    on_ready: impl Fn(bool),
) {
    let mut delay = Duration::from_millis(500);
    while !cancel.is_cancelled() {
        let subscribed = async {
            let environment = environment(&config, &secrets).await?;
            let start = chrono::Utc::now().timestamp_millis() - lookback.as_millis() as i64;
            environment
                .consumer()
                .offset(OffsetSpecification::Timestamp(start))
                .build(STREAM_CONTROL)
                .await
                .map_err(|e| ControlError::Stream(e.to_string()))
        }
        .await;
        let mut consumer = match subscribed {
            Ok(consumer) => consumer,
            Err(e) => {
                on_ready(false);
                warn!(error = %e, retry_in_ms = delay.as_millis() as u64, "cannot follow regency.control");
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        info!(
            lookback_sec = lookback.as_secs(),
            "following regency.control"
        );
        on_ready(true);
        delay = Duration::from_millis(500);
        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => return,
                next = consumer.next() => next,
            };
            match next {
                Some(Ok(delivery)) => {
                    let Some(data) = delivery.message().data() else {
                        continue;
                    };
                    match CancelRequest::from_bytes(data) {
                        Ok(request) => {
                            let running = cancels.cancel(&request.job_id);
                            info!(job_id = %request.job_id, principal = %request.requested_by, running, "cancellation requested");
                        }
                        Err(cancel_error) => match PauseNotice::from_bytes(data) {
                            Ok(notice) => {
                                info!(host_id = %notice.host_id, paused = notice.pause.is_some(), "host pause changed");
                                pauses.note(notice);
                            }
                            Err(_) => {
                                warn!(error = %cancel_error, "unreadable control message skipped")
                            }
                        },
                    }
                }
                Some(Err(e)) => warn!(error = %e, "regency.control delivery error"),
                None => {
                    warn!("regency.control consumer ended, resubscribing");
                    on_ready(false);
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_stops_running_and_blocks_queued() {
        let cancels = Cancels::new(Duration::from_secs(60));
        let token = CancellationToken::new();
        let guard = cancels.start("k1", token.clone()).unwrap();
        assert!(cancels.cancel("k1"));
        assert!(token.is_cancelled());
        drop(guard);
        assert!(cancels.start("k1", CancellationToken::new()).is_none());
        assert!(!cancels.cancel("k2"));
        assert!(cancels.is_cancelled("k2"));
    }

    #[test]
    fn the_newest_pause_notice_wins_and_expires() {
        let pause = |until: Option<chrono::DateTime<chrono::Utc>>| crate::model::HostPause {
            kind: crate::model::HostPause::KIND.to_string(),
            host_id: "web-01".to_string(),
            reason: "hotfix".to_string(),
            by: "User::\"alice\"".to_string(),
            since: chrono::Utc::now(),
            until,
        };
        let pauses = Pauses::default();
        let paused = PauseNotice::new("web-01", Some(pause(None)));
        let mut resumed = PauseNotice::new("web-01", None);
        resumed.at = paused.at - chrono::Duration::seconds(5);
        pauses.note(paused);
        pauses.note(resumed.clone());
        assert!(pauses.paused("web-01").is_some());
        resumed.at = chrono::Utc::now() + chrono::Duration::seconds(1);
        pauses.note(resumed);
        assert!(pauses.paused("web-01").is_none());
        let past = chrono::Utc::now() - chrono::Duration::minutes(1);
        pauses.note(PauseNotice::new("web-02", Some(pause(Some(past)))));
        assert!(pauses.paused("web-02").is_none());
        let wire = PauseNotice::new("web-03", Some(pause(None)))
            .to_bytes()
            .unwrap();
        assert!(CancelRequest::from_bytes(&wire).is_err());
        assert!(PauseNotice::from_bytes(&wire).is_ok());
    }
}
