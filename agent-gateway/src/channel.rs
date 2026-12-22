//! D51: agent channels. Each connected host has one open `Channel` stream on
//! one replica; that replica's delivery queue (`agent-gateway.<instance>`,
//! exclusive) is bound to the host id on `regency.agents`, so the broker
//! routes a runner's work to it. Answers go back on
//! `regency.agents.replies` to the runner instance that sent the work.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regencylib::agent::{self, HEADER_TASK};
use regencylib::amqp::{
    ConsumeError, Handled, PublisherLink, close, closed, connect_retrying, consume_on,
};
use regencylib::config::RabbitMqConfig;
use regencylib::messages::TaskHeader;
use regencylib::topology::{self, EX_AGENT_REPLIES};
use regent_sdk::proto::{AgentMessage, GatewayMessage};
use regent_sdk::secrets::SecretProvidersPool;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tonic::Status;
use tracing::{debug, info, warn};

/// How long the agent gateway remembers work it forwarded (to answer a
/// reconnecting host's `Hello` and to fill its reports' envelopes).
const WORK_MEMORY: Duration = Duration::from_secs(24 * 3600);

type Sink = mpsc::Sender<Result<GatewayMessage, Status>>;

struct Connected {
    id: u64,
    tx: Sink,
}

/// Work sent to a host: who to answer, what the task was.
struct Work {
    reply_to: String,
    header: Option<TaskHeader>,
    at: Instant,
}

pub struct Agents {
    instance: String,
    queue: String,
    connected: Mutex<HashMap<String, Connected>>,
    /// host id → work key → work (kept across reconnections to this replica)
    work: Mutex<HashMap<String, HashMap<String, Work>>>,
    next_id: AtomicU64,
    /// The channel bindings are made on (`None` while disconnected).
    binder: watch::Receiver<Option<lapin::Channel>>,
    binder_tx: watch::Sender<Option<lapin::Channel>>,
    publisher: PublisherLink,
    publish_wait: Duration,
}

impl Agents {
    pub fn new(instance: &str, publisher: PublisherLink, publish_wait: Duration) -> Arc<Self> {
        let (binder_tx, binder) = watch::channel(None);
        Arc::new(Self {
            instance: instance.to_string(),
            queue: topology::agent_gateway_queue(instance),
            connected: Mutex::default(),
            work: Mutex::default(),
            next_id: AtomicU64::new(1),
            binder,
            binder_tx,
            publisher,
            publish_wait,
        })
    }

    /// Keep the delivery queue declared, bound to every connected host and
    /// consumed, reconnecting as needed.
    pub fn spawn(
        self: &Arc<Self>,
        config: RabbitMqConfig,
        secrets: SecretProvidersPool,
        name: String,
        cancel: CancellationToken,
    ) {
        let agents = self.clone();
        tokio::spawn(async move {
            while let Some(connection) = connect_retrying(&config, &secrets, &name, &cancel).await {
                if let Err(e) = agents.serve(&connection, &cancel).await {
                    warn!(error = %e, "agent delivery queue lost");
                }
                agents.binder_tx.send_replace(None);
                close(&connection, 200, "bye").await;
                if cancel.is_cancelled() {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        let agents = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(600));
            loop {
                tick.tick().await;
                agents.forget_old_work();
            }
        });
    }

    async fn serve(
        self: &Arc<Self>,
        connection: &lapin::Connection,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let binder = connection
            .create_channel()
            .await
            .map_err(|e| e.to_string())?;
        topology::declare_agent_gateway_queue(&binder, &self.instance)
            .await
            .map_err(|e| e.to_string())?;
        let hosts: Vec<String> = self
            .connected
            .lock()
            .expect("agents lock")
            .keys()
            .cloned()
            .collect();
        for host in &hosts {
            topology::bind_agent(&binder, &self.queue, host)
                .await
                .map_err(|e| e.to_string())?;
        }
        self.binder_tx.send_replace(Some(binder));
        info!(queue = %self.queue, hosts = hosts.len(), "agent delivery queue ready");
        let consumer = connection
            .create_channel()
            .await
            .map_err(|e| e.to_string())?;
        let stop = cancel.child_token();
        let consumed = consume_on(&consumer, &self.queue, &self.queue, 64, &stop, |delivery| {
            let agents = self.clone();
            async move {
                agents.deliver(delivery).await;
                Handled::Ack
            }
        });
        tokio::select! {
            result = consumed => match result {
                Ok(()) | Err(ConsumeError::Ended) => {}
                Err(ConsumeError::Amqp(e)) => return Err(e.to_string()),
            },
            _ = closed(connection) => {}
        }
        Ok(())
    }

    /// A runner's work for a host: forward it on the host's channel, or
    /// answer that the host is not here.
    async fn deliver(&self, delivery: lapin::message::Delivery) {
        let host_id = delivery.routing_key.as_str().to_string();
        let reply_to = delivery
            .properties
            .reply_to()
            .as_ref()
            .map(|r| r.as_str().to_string());
        let message = match protobuf::Parse::parse(&delivery.data) {
            Ok(message) => message,
            Err(e) => {
                warn!(host_id, error = ?e, "unreadable work for an agent dropped");
                return;
            }
        };
        let message: GatewayMessage = message;
        let Some(key) = agent::work_key(&message) else {
            return;
        };
        let header = agent::header(&delivery.properties, HEADER_TASK)
            .and_then(|json| serde_json::from_slice::<TaskHeader>(&json).ok());
        let tx = self
            .connected
            .lock()
            .expect("agents lock")
            .get(&host_id)
            .map(|c| c.tx.clone());
        // D65: the runner's answer to a `From: Runner` runbook of a task
        // already here; the task's record (who to answer, its header) stays
        let answers_runbook = message.has_runner_runbook_done();
        let sent = match tx {
            Some(tx) => tx.send(Ok(message)).await.is_ok(),
            None => false,
        };
        if answers_runbook {
            if !sent {
                debug!(host_id, job_id = %key, "runbook answer for a host no longer connected here");
            }
            return;
        }
        let Some(reply_to) = reply_to else {
            return;
        };
        if sent {
            debug!(host_id, job_id = %key, "work forwarded to the agent");
            self.work
                .lock()
                .expect("work lock")
                .entry(host_id)
                .or_default()
                .insert(
                    key,
                    Work {
                        reply_to,
                        header,
                        at: Instant::now(),
                    },
                );
        } else {
            debug!(host_id, job_id = %key, "work for a host no longer connected here");
            self.reply(&host_id, &reply_to, &agent::not_connected(&key))
                .await;
        }
    }

    async fn reply(&self, host_id: &str, reply_to: &str, message: &AgentMessage) {
        let result = async {
            let bytes = agent::encode(message)?;
            let properties = agent::properties(host_id, None, None)?;
            let publisher = self
                .publisher
                .wait(self.publish_wait)
                .await
                .ok_or("RabbitMQ unavailable")?;
            publisher
                .publish(EX_AGENT_REPLIES, reply_to, &bytes, properties)
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        if let Err(e) = result {
            // the runner waits for it; it hands the task back after its
            // timeout and the host answers the redelivery from its memory
            warn!(host_id, reply_to, error = %e, "cannot answer a runner");
        }
    }

    /// The header of a task forwarded to `host_id` (its report's envelope).
    pub fn task_header(&self, host_id: &str, key: &str) -> Option<TaskHeader> {
        self.work
            .lock()
            .expect("work lock")
            .get(host_id)?
            .get(key)?
            .header
            .clone()
    }

    fn forget_old_work(&self) {
        let mut work = self.work.lock().expect("work lock");
        for keys in work.values_mut() {
            keys.retain(|_, w| w.at.elapsed() < WORK_MEMORY);
        }
        work.retain(|_, keys| !keys.is_empty());
    }

    /// A host opened its channel: route its work here. Returns the
    /// connection id and the stream of work for it.
    pub async fn connect(
        &self,
        host_id: &str,
        hello: &regent_sdk::proto::Hello,
    ) -> Result<(u64, mpsc::Receiver<Result<GatewayMessage, Status>>), Status> {
        let (tx, rx) = mpsc::channel(64);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // a newer connection replaces an older one (its stream ends)
        self.connected
            .lock()
            .expect("agents lock")
            .insert(host_id.to_string(), Connected { id, tx });
        let mut binder = self.binder.clone();
        let channel = tokio::time::timeout(self.publish_wait, async {
            loop {
                if let Some(channel) = binder.borrow_and_update().clone() {
                    return Some(channel);
                }
                if binder.changed().await.is_err() {
                    return None;
                }
            }
        })
        .await
        .ok()
        .flatten();
        let bound = match channel {
            Some(channel) => topology::bind_agent(&channel, &self.queue, host_id)
                .await
                .map_err(|e| e.to_string()),
            None => Err("RabbitMQ unavailable".to_string()),
        };
        if let Err(e) = bound {
            self.disconnect(host_id, id).await;
            return Err(Status::unavailable(format!(
                "cannot route work to this host now: {e}"
            )));
        }
        // a reconnecting host settles work this replica forwarded before
        let settled: Vec<(String, AgentMessage)> = {
            let work = self.work.lock().expect("work lock");
            let known = work.get(host_id);
            let mut out = Vec::new();
            for key in hello.recently_done() {
                let key = key.to_string();
                if let Some(w) = known.and_then(|k| k.get(&key)) {
                    let mut done = regent_sdk::proto::Done::new();
                    done.set_key(key.as_str());
                    let mut message = AgentMessage::new();
                    message.set_done(done);
                    out.push((w.reply_to.clone(), message));
                }
            }
            out
        };
        for (reply_to, message) in settled {
            self.reply(host_id, &reply_to, &message).await;
        }
        Ok((id, rx))
    }

    /// The channel `id` of `host_id` closed.
    pub async fn disconnect(&self, host_id: &str, id: u64) {
        let current = {
            let mut connected = self.connected.lock().expect("agents lock");
            if connected.get(host_id).is_some_and(|c| c.id == id) {
                connected.remove(host_id);
                true
            } else {
                false
            }
        };
        if !current {
            return;
        }
        let channel = self.binder.borrow().clone();
        if let Some(channel) = channel
            && let Err(e) = topology::unbind_agent(&channel, &self.queue, host_id).await
        {
            warn!(host_id, error = %e, "cannot unbind a disconnected host");
        }
    }

    /// An answer of `host_id`: to the runner that sent the work. Answers
    /// about work this replica did not send to the host are dropped.
    pub async fn answer(&self, host_id: &str, message: &AgentMessage) {
        let Some(key) = agent::answer_key(message) else {
            return;
        };
        let reply_to = {
            let mut work = self.work.lock().expect("work lock");
            let Some(keys) = work.get_mut(host_id) else {
                debug!(host_id, job_id = %key, "answer about unknown work dropped");
                return;
            };
            let Some(entry) = keys.get_mut(&key) else {
                debug!(host_id, job_id = %key, "answer about unknown work dropped");
                return;
            };
            entry.at = Instant::now();
            entry.reply_to.clone()
        };
        self.reply(host_id, &reply_to, message).await;
    }
}
