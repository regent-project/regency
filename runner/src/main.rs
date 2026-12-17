//! regency runner (D4, D7): consumes `RegentTask`s of its pool, runs them
//! against agentless hosts (SSH/SSHOQ, through regent-sdk), publishes reports.
//!
//! - Assess: shared queue `regency.tasks.<pool>.assess`, competing runners.
//! - Apply: partitions `regency.tasks.<pool>.<P>.<N>` owned through exclusive
//!   lock queues (`regencylib::shard`), at most `ceil(P / live)` each.
//! - Cancels and host pauses (D45): follows the stream `regency.control`.
//! - Secrets: its own `SecretProvidersPool` (D9), plus the providers
//!   declared for its pool (D62).

// the cloud secret providers' futures (D62) nest deeper than the default
#![recursion_limit = "256"]

mod agents;
mod config;
mod executor;
mod providers;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use lapin::{Channel, Connection};
use regencylib::amqp::{Handled, Publisher, closed, connect_retrying, consume, consume_on};
use regencylib::control::{self, Cancels, Pauses};
use regencylib::messages::{Route, TaskHeader};
use regencylib::shard::{self, ShardSpec, Watchdog};
use regencylib::telemetry::{Health, counter, gauge, shutdown_signal};
use regencylib::topology::{self, apply_queue, assess_queue, repl_queue};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::executor::{Executor, Metrics};

const SERVICE: &str = "runner";

/// Apply partitions consumed on one AMQP channel (see `apply_partitions`).
const PARTITIONS_PER_CHANNEL: u32 = 32;

#[derive(Parser)]
#[command(
    name = "regency-runner",
    version,
    about = "regency runner for agentless hosts"
)]
struct Args {
    #[arg(short, long, default_value_t = regencylib::config::default_path(SERVICE))]
    config: String,
    /// Run under the Windows Service Control Manager (D22; set by the MSI's
    /// service registration).
    #[arg(long, hide = true)]
    windows_service: bool,
}

fn main() {
    let args = Args::parse();
    let windows_service = args.windows_service;
    regencylib::process::launch(
        "regency-runner",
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
        false,
        |config| &config.common,
        regencylib::services::runner::external_checks,
    )
    .await;
    let (config, instance) = (central.config.clone(), central.instance.clone());
    if let Err(e) = run(config, instance, central).await {
        error!(error = %format!("{e:#}"), "runner stopped");
        return 1;
    }
    regencylib::central::exit_code()
}

async fn run(
    config: Config,
    instance: String,
    central: regencylib::central::Resolved<Config>,
) -> anyhow::Result<()> {
    let secrets = config.common.secrets.pool()?;
    let health = Health::new();
    health.spawn(config.common.health.clone());
    let mut central = central;
    if let Some(path) = &config.runner.ssh_key {
        advertise_ssh_key(&mut central, path, &config.runner.pool);
    }
    let level = config.common.security.external;
    let ansible = ansible_version(&config.ansible).await;
    if let Some(version) = &ansible {
        let violations: Vec<String> = config
            .ansible
            .checks(level)
            .into_iter()
            .filter_map(Result::err)
            .collect();
        if !violations.is_empty() {
            anyhow::bail!(
                "configuration weaker than the security levels: {}",
                violations.join("; ")
            );
        }
        info!(version = %version, "Ansible engine available");
        central
            .advertised
            .insert("ansible_version".into(), version.clone());
    }
    // D33: the engines this runner runs, shown with its pool in the UI
    let engines = if ansible.is_some() {
        "embedded,ansible"
    } else {
        "embedded"
    };
    central.advertised.insert("engines".into(), engines.into());
    // D62: the secret provider kinds it can use, its local providers
    central
        .advertised
        .insert("secret_provider_kinds".into(), providers::kinds().into());
    central.advertised.insert(
        "secret_providers".into(),
        config
            .common
            .secrets
            .providers
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(","),
    );
    central.spawn(&health);
    health.register("rabbitmq");
    health.register("control");
    let pool = config.runner.pool.clone();
    info!(pool = %pool, apply_partitions = config.topology.apply_partitions, "runner starting");

    // shutdown: stop consuming, then stop the tasks left after the grace
    let consuming = CancellationToken::new();
    let drain = CancellationToken::new();
    {
        let (consuming, drain) = (consuming.clone(), drain.clone());
        let grace = Duration::from_secs(config.runner.shutdown_grace_sec);
        tokio::spawn(async move {
            shutdown_signal().await;
            consuming.cancel();
            tokio::time::sleep(grace).await;
            warn!("shutdown grace over, stopping running tasks");
            drain.cancel();
        });
    }

    let lookback = Duration::from_secs(config.runner.control_lookback_sec);
    let cancels = Cancels::new(lookback + Duration::from_secs(3600));
    let pauses = Pauses::default();
    {
        let health = health.clone();
        tokio::spawn(control::follow(
            config.common.rabbitmq.clone(),
            secrets.clone(),
            cancels.clone(),
            pauses.clone(),
            lookback,
            drain.clone(),
            move |ok| {
                if ok {
                    health.ready("control")
                } else {
                    health.not_ready("control", "not subscribed")
                }
            },
        ));
    }
    // D24: live views (stream) and the run log limit (settings)
    let live = config.runner.live.then(|| {
        regencylib::live::LiveLink::spawn(
            config.common.rabbitmq.clone(),
            secrets.clone(),
            drain.clone(),
        )
    });
    // D62: plus the providers declared for this pool, followed
    let task_secrets = providers::Providers::new(config.common.secrets.clone(), secrets.clone());
    task_secrets.spawn_follower(
        regencylib::couch::Couch::from_config(&config.common.couchdb, &secrets).await?,
        config.runner.pool.clone(),
        drain.clone(),
    );
    let run_log_limit = regencylib::live::RunLogLimit::default();
    run_log_limit.spawn_follower(
        regencylib::couch::Couch::from_config(&config.common.couchdb, &secrets).await?,
        drain.clone(),
    );
    let metrics = Arc::new(Metrics {
        tasks: counter(
            &health,
            "regency_runner_tasks_total",
            "Tasks handled, by job and result",
            &["mode", "result"],
        ),
        running: gauge(&health, "regency_runner_running_tasks", "Tasks running now"),
    });
    let owned_gauge = gauge(
        &health,
        "regency_runner_apply_partitions",
        "Apply partitions owned",
    );

    let agent_waiters = Arc::new(agents::Waiters::default());
    let name = format!("{SERVICE}/{pool}/{instance}");
    while let Some(connection) =
        connect_retrying(&config.common.rabbitmq, &secrets, &name, &consuming).await
    {
        let connection = Arc::new(connection);
        let setup = async {
            let channel = connection.create_channel().await?;
            topology::declare_exchanges(&channel).await?;
            topology::declare_pool(&channel, &config.topology, &pool).await?;
            let _ = channel.close(200, "declared".into()).await;
            Publisher::new(&connection).await
        };
        let publisher = match setup.await {
            Ok(publisher) => publisher,
            Err(e) => {
                warn!(error = %e, "RabbitMQ setup failed");
                regencylib::amqp::close(&connection, 200, "retry").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        health.ready("rabbitmq");
        // D4: abort in-flight tasks on any connection error
        let stop_tasks = drain.child_token();
        {
            let (connection, stop_tasks) = (connection.clone(), stop_tasks.clone());
            let publisher = publisher.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = closed(&connection) => {}
                    _ = publisher.closed() => {}
                }
                stop_tasks.cancel();
            });
        }
        let executor = Arc::new(Executor::new(
            publisher,
            task_secrets.clone(),
            cancels.clone(),
            pauses.clone(),
            stop_tasks.clone(),
            instance.clone(),
            pool.clone(),
            metrics.clone(),
            config.common.security.external,
            live.clone(),
            run_log_limit.clone(),
            config.ansible.engine_settings(level),
            agent_waiters.clone(),
            Duration::from_secs(config.runner.agent_wait_sec),
        ));
        // D51: answers of agent-based hosts' agents
        let replies = {
            let (connection, waiters, instance) =
                (connection.clone(), agent_waiters.clone(), instance.clone());
            let session = consuming.child_token();
            async move {
                let setup = async {
                    let channel = connection.create_channel().await?;
                    let queue = topology::declare_runner_replies(&channel, &instance).await?;
                    Ok::<_, regencylib::amqp::AmqpError>((channel, queue))
                };
                let (channel, queue) = match setup.await {
                    Ok(ready) => ready,
                    Err(e) => {
                        // regular tasks keep running; agents' do not
                        // (`regencyctl init` grants the queue, D51)
                        warn!(error = %e, "no agent replies queue: tasks of agent-based hosts will be handed back");
                        std::future::pending::<()>().await;
                        unreachable!()
                    }
                };
                regencylib::amqp::consume_on(
                    &channel,
                    &queue,
                    &queue,
                    256,
                    &session,
                    move |delivery| {
                        waiters.deliver(&delivery);
                        async { Handled::Ack }
                    },
                )
                .await
                .err()
            }
        };
        let session = consuming.child_token();
        let (assess_name, assess_tag) = (assess_queue(&pool), format!("{name}/assess"));
        let assess = {
            let executor = executor.clone();
            consume(
                &connection,
                &assess_name,
                &assess_tag,
                config.runner.assess_concurrency,
                &session,
                move |delivery| {
                    let executor = executor.clone();
                    async move { executor.handle(delivery).await }
                },
            )
        };
        // D34: REPL commands, on their own queue and slots
        let (repl_name, repl_tag) = (repl_queue(&pool), format!("{name}/repl"));
        let repl = {
            let executor = executor.clone();
            consume(
                &connection,
                &repl_name,
                &repl_tag,
                config.runner.repl_concurrency.max(1),
                &session,
                move |delivery| {
                    let executor = executor.clone();
                    async move { executor.handle_repl(delivery).await }
                },
            )
        };
        let reach = apply_partitions(
            &config,
            &pool,
            connection.clone(),
            executor.clone(),
            &session,
            &name,
            &owned_gauge,
        );
        tokio::select! {
            result = replies => if let Some(e) = result { warn!(error = %e, "agent replies consumer stopped") },
            result = assess => if let Err(e) = result { warn!(error = %e, "assess consumer stopped") },
            result = repl => if let Err(e) = result { warn!(error = %e, "REPL consumer stopped") },
            _ = reach => {}
            _ = stop_tasks.cancelled() => {}
        }
        // stop intake everywhere; in-flight tasks finish (or are stopped)
        session.cancel();
        while metrics.running.get() > 0 && !stop_tasks.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        health.not_ready("rabbitmq", "disconnected");
        regencylib::amqp::close(&connection, 200, "bye").await;
        if consuming.is_cancelled() {
            break;
        }
        warn!("RabbitMQ connection lost, reconnecting");
    }
    drain.cancel();
    info!("runner stopped");
    Ok(())
}

/// Own Apply partitions (D3 machinery) and consume the owned ones.
async fn apply_partitions(
    config: &Config,
    pool: &str,
    connection: Arc<Connection>,
    executor: Arc<Executor>,
    session: &CancellationToken,
    name: &str,
    owned_gauge: &prometheus::IntGauge,
) {
    let partitions = config.topology.apply_partitions;
    let spec = ShardSpec {
        lock_prefix: format!("runner.lock.{pool}"),
        item: "part".to_string(),
        members_queue: format!("runner.members.{pool}"),
        count: partitions,
        retry: Duration::from_secs(config.runner.lock_retry_sec),
        watchdog_timeout: Duration::from_secs(60),
    };
    let watchdog = Watchdog::new();
    // shared by every owned partition: Apply runs running at once
    let slots = Arc::new(tokio::sync::Semaphore::new(usize::from(
        config.runner.apply_concurrency.max(1),
    )));
    // D51: agent-based hosts' Applies wait for their agent, not for a slot
    let agent_slots = Arc::new(tokio::sync::Semaphore::new(usize::from(
        config.runner.agent_concurrency.max(1),
    )));
    let (owned_tx, mut owned_rx) = watch::channel(BTreeSet::new());
    let ownership = shard::run(&spec, &connection, &watchdog, &owned_tx, session);
    let manage = async {
        let mut consumers: HashMap<u32, (CancellationToken, JoinHandle<()>)> = HashMap::new();
        // partitions share channels, PARTITIONS_PER_CHANNEL each: one channel
        // per partition would exceed the broker's channel limit per
        // connection (RabbitMQ 4.4: 256 by default, = the default P)
        let mut channels: HashMap<u32, Channel> = HashMap::new();
        loop {
            watchdog.tick();
            let owned = owned_rx.borrow_and_update().clone();
            owned_gauge.set(owned.len() as i64);
            // released partitions: stop intake, in-flight tasks finish;
            // stopped consumers of owned partitions: started again below
            consumers.retain(|partition, (token, task)| {
                if !owned.contains(partition) {
                    token.cancel();
                    info!(partition, "apply partition released");
                    return false;
                }
                !task.is_finished()
            });
            channels.retain(|_, channel| channel.status().connected());
            for partition in owned {
                if consumers.contains_key(&partition) {
                    continue;
                }
                let group = partition / PARTITIONS_PER_CHANNEL;
                let channel = match channels.get(&group) {
                    Some(channel) => channel.clone(),
                    None => match connection.create_channel().await {
                        Ok(channel) => {
                            channels.insert(group, channel.clone());
                            channel
                        }
                        Err(e) => {
                            warn!(partition, error = %e, "no channel for an apply partition, retrying");
                            continue;
                        }
                    },
                };
                let token = session.child_token();
                let executor = executor.clone();
                let queue = apply_queue(pool, partitions, partition);
                let tag = format!("{name}/part-{partition}");
                let prefetch = config.runner.apply_prefetch;
                let cancel = token.clone();
                let slots = slots.clone();
                let agent_slots = agent_slots.clone();
                let stop = token.clone();
                let task = tokio::spawn(async move {
                    let handler = move |delivery: lapin::message::Delivery| {
                        let executor = executor.clone();
                        let to_agent = TaskHeader::from_bytes(&delivery.data)
                            .is_ok_and(|header| header.route == Route::Agent);
                        let slots = if to_agent {
                            agent_slots.clone()
                        } else {
                            slots.clone()
                        };
                        let stop = stop.clone();
                        async move {
                            // at most apply_concurrency Apply runs at once (FIFO);
                            // given back if the partition stops meanwhile
                            let _slot = tokio::select! {
                                slot = slots.acquire_owned() => match slot {
                                    Ok(slot) => slot,
                                    Err(_) => return Handled::Requeue,
                                },
                                _ = stop.cancelled() => return Handled::Requeue,
                            };
                            executor.handle(delivery).await
                        }
                    };
                    if let Err(e) =
                        consume_on(&channel, &queue, &tag, prefetch, &cancel, handler).await
                    {
                        warn!(partition, error = %e, "apply consumer stopped, restarting it");
                    }
                });
                consumers.insert(partition, (token, task));
            }
            tokio::select! {
                _ = session.cancelled() => break,
                changed = owned_rx.changed() => if changed.is_err() { break },
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
        for (token, _) in consumers.values() {
            token.cancel();
        }
    };
    tokio::select! {
        result = ownership => if let Err(e) = result { warn!(error = %e, "partition ownership lost") },
        _ = manage => {}
    }
}

/// D33: the version line of `ansible-playbook` (`ansible-playbook [core
/// 2.19.2]`), `None` when it cannot be run: the runner runs embedded tasks
/// only, Ansible ones get regent-sdk's `EngineUnavailable` report.
async fn ansible_version(section: &regencylib::services::runner::AnsibleSection) -> Option<String> {
    let program = match &section.program_dir {
        Some(dir) => std::path::Path::new(dir).join("ansible-playbook"),
        None => "ansible-playbook".into(),
    };
    let output = tokio::process::Command::new(&program)
        .arg("--version")
        .env("LC_ALL", "C.UTF-8")
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(30), output).await {
        Ok(Ok(output)) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.lines().next().map(|line| line.trim().to_string())
        }
        Ok(Ok(output)) => {
            warn!(program = %program.display(), status = %output.status, "ansible-playbook fails: Ansible tasks are not run here");
            None
        }
        Ok(Err(e)) => {
            info!(program = %program.display(), error = %e, "ansible-playbook not found: embedded engine only");
            None
        }
        Err(_) => {
            warn!(program = %program.display(), "ansible-playbook --version timed out: Ansible tasks are not run here");
            None
        }
    }
}

/// D25: generate the runner's SSH key when missing and advertise its public
/// key. A key that cannot be written is logged: the runner still serves the
/// hosts whose definitions bring their own credentials.
fn advertise_ssh_key(central: &mut regencylib::central::Resolved<Config>, path: &str, pool: &str) {
    use regencylib::sshkey::{Ensured, ensure};
    match ensure(
        std::path::Path::new(path),
        &format!("regency-runner-{pool}"),
    ) {
        Ok(Ensured::Generated(line)) => {
            info!(path = %path, "SSH key generated for the runner");
            central.advertised.insert("ssh_public_key".into(), line);
        }
        Ok(Ensured::Existing(line)) => {
            central.advertised.insert("ssh_public_key".into(), line);
        }
        Ok(Ensured::NoPublicKey) => {
            warn!(path = %path, "SSH key without its .pub file: its public key is not advertised");
        }
        Err(e) => error!(path = %path, error = %e, "cannot create the runner's SSH key"),
    }
}
