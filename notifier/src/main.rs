//! regency notifier (D38): sends job failures, hosts turning non-compliant,
//! failed or silent, pending certificates, Applies starting, Applies
//! awaiting approval and host pauses set or expiring (D45) by e-mail,
//! Slack, PagerDuty or webhook, as the fleet-wide notification rules
//! (`regency_collab`) say.
//!
//! Every replica follows the same CouchDB feeds (like api, D1) and detects
//! the same events; an event is sent by the owner of its shard only
//! (`notifier.lock.<count>.shard-N`, D3 machinery), so it goes out once.
//! Events of a subscription are grouped over `batch_sec`. Best effort: a
//! shard changing hands may lose or repeat a batch.

mod deliver;
mod fleet;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use clap::Parser;
use regencylib::amqp::connect_retrying;
use regencylib::couch::{Change, Couch, Since, follow};
use regencylib::hashing::bucket;
use regencylib::model::{
    DB_CATALOG, DB_COLLAB, DB_ORDERS, DB_STATE, JobDoc, jobs_db, month_offset,
};
use regencylib::services::notifier::Config;
use regencylib::shard::{self, ShardSpec, Watchdog};
use regencylib::telemetry::{Health, counter, shutdown_signal};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::deliver::{Outbox, Sender};
use crate::fleet::{Event, Fleet};

const SERVICE: &str = "notifier";

#[derive(Parser)]
#[command(name = "regency-notifier", version, about = "regency notifications")]
struct Args {
    #[arg(short, long, default_value_t = regencylib::config::default_path(SERVICE))]
    config: String,
    /// Run under the Windows Service Control Manager (D22).
    #[arg(long, hide = true)]
    windows_service: bool,
}

fn main() {
    let args = Args::parse();
    let windows_service = args.windows_service;
    regencylib::process::launch(
        "regency-notifier",
        windows_service,
        Box::new(move || {
            tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(async_main(args))
        }),
    );
}

async fn async_main(args: Args) -> i32 {
    let central = regencylib::central::startup::<Config>(
        SERVICE,
        env!("CARGO_PKG_VERSION"),
        &args.config,
        true,
        true,
        |config| &config.common,
        regencylib::services::notifier::external_checks,
    )
    .await;
    if let Err(e) = run(central).await {
        error!(error = %format!("{e:#}"), "notifier stopped");
        return 1;
    }
    regencylib::central::exit_code()
}

fn parse<T: serde::de::DeserializeOwned>(change: &Change) -> Option<T> {
    if change.deleted {
        return None;
    }
    let doc = change.doc.as_ref()?;
    serde_json::from_value(doc.clone())
        .map_err(|e| warn!(doc_id = %change.id, error = %e, "unreadable document ignored"))
        .ok()
}

/// Follow one database from its start for the process's life; changes are
/// `live` once it has caught up.
fn spawn_follow(
    couch: &Couch,
    db: &'static str,
    cancel: &CancellationToken,
    health: &Health,
    mut on_change: impl FnMut(Change, bool) + Send + 'static,
    mut on_batch: impl FnMut() + Send + 'static,
) {
    health.register(db);
    let (couch, cancel, health) = (couch.clone(), cancel.clone(), health.clone());
    let live = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        let flag = live.clone();
        follow(
            &couch,
            db,
            Since::Start,
            &cancel,
            |change| {
                if !change.id.starts_with("_design/") {
                    on_change(change, flag.load(Ordering::Relaxed));
                }
            },
            || {
                on_batch();
                live.store(true, Ordering::Relaxed);
                health.ready(db);
            },
        )
        .await;
    });
}

async fn run(mut central: regencylib::central::Resolved<Config>) -> anyhow::Result<()> {
    let config = central.config.clone();
    let instance = central.instance.clone();
    let section = config.notifier.clone();
    let secrets = config.common.secrets.pool()?;
    let health = Health::new();
    health.spawn(config.common.health.clone());
    let sender = Arc::new(Sender::new(&section, &secrets, config.common.security.external).await?);
    // D25: what users can subscribe to
    let (channels, email) = sender.advertised();
    central.advertised.insert("channels".into(), channels);
    central.advertised.insert("email".into(), email.to_string());
    central.spawn(&health);
    health.register("rabbitmq");
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            cancel.cancel();
        });
    }
    let couch = Couch::from_config(&config.common.couchdb, &secrets).await?;
    let fleet = Arc::new(Mutex::new(Fleet::default()));
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<Event>();

    let emit = |tx: &mpsc::UnboundedSender<Event>, events: Vec<Event>| {
        for event in events {
            let _ = tx.send(event);
        }
    };
    {
        let (fleet, tx) = (fleet.clone(), events_tx.clone());
        spawn_follow(
            &couch,
            DB_STATE,
            &cancel,
            &health,
            move |change, live| {
                let Some(host_id) = change.id.strip_prefix("host:") else {
                    return;
                };
                let events =
                    fleet
                        .lock()
                        .expect("fleet")
                        .host_changed(host_id, parse(&change), live);
                emit(&tx, events);
            },
            || {},
        );
    }
    {
        let (fleet, tx) = (fleet.clone(), events_tx.clone());
        spawn_follow(
            &couch,
            DB_ORDERS,
            &cancel,
            &health,
            move |change, live| {
                let Some(host_id) = change.id.strip_prefix("pause:") else {
                    return;
                };
                let events =
                    fleet
                        .lock()
                        .expect("fleet")
                        .pause_changed(host_id, parse(&change), live);
                emit(&tx, events);
            },
            || {},
        );
    }
    {
        let (follower, batch, ticking) = (fleet.clone(), fleet.clone(), fleet.clone());
        spawn_follow(
            &couch,
            DB_CATALOG,
            &cancel,
            &health,
            move |change, _| {
                follower
                    .lock()
                    .expect("fleet")
                    .set_catalog_item(&change.id, parse(&change))
            },
            move || batch.lock().expect("fleet").catalog_applied(),
        );
        let (fleet, stop) = (ticking, cancel.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tick.tick() => fleet.lock().expect("fleet").refresh_collected(),
                }
            }
        });
    }
    {
        let (fleet, tx) = (fleet.clone(), events_tx.clone());
        spawn_follow(
            &couch,
            DB_COLLAB,
            &cancel,
            &health,
            move |change, live| {
                let Some((kind, id)) = change.id.split_once(':') else {
                    return;
                };
                let mut fleet = fleet.lock().expect("fleet");
                match kind {
                    "subscription" => fleet.set_subscription(id, parse(&change)),
                    "subscription_test" => {
                        let events = fleet.test_requested(parse(&change), live);
                        emit(&tx, events);
                    }
                    "approval" => {
                        let events = fleet.approval_changed(id, parse(&change), live);
                        emit(&tx, events);
                    }
                    _ => {}
                }
            },
            || {},
        );
    }
    // jobs: current and previous month, from now on
    {
        let (fleet, tx, couch, cancel) = (
            fleet.clone(),
            events_tx.clone(),
            couch.clone(),
            cancel.clone(),
        );
        tokio::spawn(async move {
            let mut followed: HashMap<String, CancellationToken> = HashMap::new();
            loop {
                let now = Utc::now();
                let wanted: HashSet<String> = [month_offset(now, 0), month_offset(now, -1)]
                    .iter()
                    .map(|m| jobs_db(m))
                    .collect();
                followed.retain(|db, token| {
                    let keep = wanted.contains(db);
                    if !keep {
                        token.cancel();
                    }
                    keep
                });
                for db in wanted {
                    if followed.contains_key(&db) {
                        continue;
                    }
                    let token = cancel.child_token();
                    followed.insert(db.clone(), token.clone());
                    let (fleet, tx, couch) = (fleet.clone(), tx.clone(), couch.clone());
                    tokio::spawn(async move {
                        info!(db, "following jobs");
                        follow(
                            &couch,
                            &db,
                            Since::Now,
                            &token,
                            |change| {
                                if change.id.starts_with("job:")
                                    && let Some(job) = parse::<JobDoc>(&change)
                                {
                                    let events = fleet.lock().expect("fleet").job_changed(&job);
                                    emit(&tx, events);
                                }
                                if change.id.starts_with("rollout:")
                                    && let Some(doc) =
                                        parse::<regencylib::rollout::RolloutDoc>(&change)
                                {
                                    let events = fleet.lock().expect("fleet").rollout_changed(&doc);
                                    emit(&tx, events);
                                }
                            },
                            || {},
                        )
                        .await;
                    });
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        });
    }

    let (owned_tx, owned_rx) = watch::channel(BTreeSet::<u32>::new());
    let shards = section.shards;
    let sent = counter(
        &health,
        "regency_notifier_batches_total",
        "Notification batches, by result",
        &["result"],
    );
    // events → recipients (only the shard's owner) → batches → senders
    {
        let (fleet, cancel, sender, sent) =
            (fleet.clone(), cancel.clone(), sender.clone(), sent.clone());
        let window = Duration::from_secs(section.batch_sec.max(1));
        let offline_after = chrono::Duration::seconds(section.offline_after_sec.max(60) as i64);
        tokio::spawn(async move {
            let mut outbox = Outbox::default();
            let mut flush = tokio::time::interval(Duration::from_secs(1));
            let mut scan = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    event = events_rx.recv() => {
                        let Some(event) = event else { return };
                        if !owned_rx.borrow().contains(&bucket(&event.shard_key, shards)) {
                            continue;
                        }
                        let recipients = fleet.lock().expect("fleet").recipients(&event);
                        for subscription in recipients {
                            // D39: a test goes out at once, not batched
                            if event.kind == regencylib::collab::EventKind::Test {
                                let (sender, event) = (sender.clone(), event.clone());
                                tokio::spawn(async move {
                                    let errors = sender.send(&subscription, &[event]).await;
                                    if errors.is_empty() {
                                        info!(subscription_id = %subscription.subscription_id, "test message sent");
                                    } else {
                                        warn!(subscription_id = %subscription.subscription_id, errors = %errors.join("; "), "test message not delivered");
                                    }
                                });
                                continue;
                            }
                            outbox.push(subscription, event.clone());
                        }
                    }
                    _ = scan.tick() => {
                        let events = {
                            let mut fleet = fleet.lock().expect("fleet");
                            let mut events = fleet.offline_scan(Utc::now(), offline_after);
                            events.extend(fleet.pause_scan(Utc::now()));
                            events
                        };
                        let owned = owned_rx.borrow().clone();
                        for event in events {
                            if !owned.contains(&bucket(&event.shard_key, shards)) {
                                continue;
                            }
                            let recipients = fleet.lock().expect("fleet").recipients(&event);
                            for subscription in recipients {
                                outbox.push(subscription, event.clone());
                            }
                        }
                    }
                    _ = flush.tick() => {
                        for (subscription, events) in outbox.due(window) {
                            let (sender, sent) = (sender.clone(), sent.clone());
                            tokio::spawn(async move {
                                let errors = sender.send(&subscription, &events).await;
                                if errors.is_empty() {
                                    sent.with_label_values(&["ok"]).inc();
                                } else {
                                    sent.with_label_values(&["failed"]).inc();
                                    warn!(
                                        subscription_id = %subscription.subscription_id,
                                        errors = %errors.join("; "),
                                        "notification not delivered"
                                    );
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    let spec = ShardSpec {
        lock_prefix: "notifier.lock".to_string(),
        item: "shard".to_string(),
        members_queue: "notifier.members".to_string(),
        count: shards,
        retry: Duration::from_secs(section.lock_retry_sec),
        watchdog_timeout: Duration::from_secs(600),
    };
    let name = format!("{SERVICE}/{instance}");
    while let Some(connection) =
        connect_retrying(&config.common.rabbitmq, &secrets, &name, &cancel).await
    {
        health.ready("rabbitmq");
        let session = cancel.child_token();
        let watchdog = Watchdog::new();
        let ticking = async {
            loop {
                watchdog.tick();
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        };
        tokio::select! {
            result = shard::run(&spec, &connection, &watchdog, &owned_tx, &session) => {
                if let Err(e) = result {
                    warn!(error = %e, "shard ownership ended");
                }
            }
            _ = ticking => {}
            _ = cancel.cancelled() => {}
        }
        session.cancel();
        owned_tx.send_replace(BTreeSet::new());
        health.not_ready("rabbitmq", "disconnected");
        regencylib::amqp::close(&connection, 200, "bye").await;
        if cancel.is_cancelled() {
            break;
        }
        warn!("RabbitMQ connection lost, reconnecting");
    }
    info!("notifier stopped");
    Ok(())
}
