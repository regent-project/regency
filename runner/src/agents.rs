//! D51: tasks of agent-based hosts, run by the host's agent through the
//! agent gateway. The runner sends the work on `regency.agents` and follows
//! the agent's answers on its replies queue.

use std::collections::HashMap;
use std::sync::Mutex;

use lapin::message::Delivery;
use regent_sdk::proto::AgentMessage;
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// Tasks waiting for their agent's answers, by job key.
#[derive(Default)]
pub struct Waiters(Mutex<HashMap<String, mpsc::UnboundedSender<AgentMessage>>>);

impl Waiters {
    pub fn register(&self, key: &str) -> mpsc::UnboundedReceiver<AgentMessage> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.0
            .lock()
            .expect("waiters lock")
            .insert(key.to_string(), tx);
        rx
    }

    pub fn unregister(&self, key: &str) {
        self.0.lock().expect("waiters lock").remove(key);
    }

    /// An answer from the replies queue: to the task waiting for it.
    pub fn deliver(&self, delivery: &Delivery) {
        let message: AgentMessage = match protobuf::Parse::parse(&delivery.data) {
            Ok(message) => message,
            Err(e) => {
                warn!(error = ?e, "unreadable agent answer dropped");
                return;
            }
        };
        let Some(key) = regencylib::agent::answer_key(&message) else {
            return;
        };
        let waiter = self.0.lock().expect("waiters lock").get(&key).cloned();
        match waiter {
            Some(waiter) => {
                let _ = waiter.send(message);
            }
            None => debug!(job_id = %key, "answer for a task not waited for here"),
        }
    }
}
