//! End-to-end: the runner binary executes localhost tasks from RabbitMQ.
//! `cargo test -p runner -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;
use lapin::options::{BasicAckOptions, BasicConsumeOptions, QueueBindOptions, QueueDeclareOptions};
use lapin::types::FieldTable;
use regencylib::amqp::Publisher;
use regencylib::control::{CancelPublisher, environment};
use regencylib::hashing::bucket;
use regencylib::messages::*;
use regencylib::testing::{infra, unique};
use regencylib::topology::{self, EX_LIFECYCLE, EX_OUTCOMES, EX_TASKS, TopologyConfig};
use regent_sdk::DesiredState;
use regent_sdk::hosts::live::{LiveEvent, LiveUpdate};
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::hosts::transports::{Connection, TargetUser};
use regent_sdk::task::{Mode, RegentTask};
use tokio::io::AsyncBufReadExt;

const PARTITIONS: u32 = 4;

fn task(host: &str, job: Mode, key: &str, user: TargetUser) -> TaskEnvelope {
    let builder = ManagedHostBuilder::new(host, "localhost", Some(Connection::Localhost(user)));
    let task = RegentTask::from(builder, DesiredState::new(), job).with_idempotency_key(key);
    TaskEnvelope::new(task, chrono::Utc::now(), "c-test")
}

/// A task printing a line, to watch it live (D24).
fn live_task(host: &str, key: &str) -> TaskEnvelope {
    let builder = ManagedHostBuilder::new(
        host,
        "localhost",
        Some(Connection::Localhost(TargetUser::current_user())),
    );
    let runbook = regent_sdk::Runbook::from_yaml(
        "Name: hello\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: \"echo 'hello from regency'\" }\n",
    )
    .unwrap();
    let task = RegentTask::runbook(
        builder,
        regent_sdk::RunbookCall::new("hello"),
        vec![runbook],
    )
    .with_idempotency_key(key);
    TaskEnvelope::new(task, chrono::Utc::now(), "c-test")
}

/// D51: a task for an agent-based host, reached through its agent's channel.
fn agent_task(host: &str, key: &str) -> TaskEnvelope {
    let builder = ManagedHostBuilder::new(host, host, None);
    let task =
        RegentTask::from(builder, DesiredState::new(), Mode::Assess).with_idempotency_key(key);
    TaskEnvelope::new(task, chrono::Utc::now(), "c-test").routed(Route::Agent)
}

// multi-thread: rabbitmq-stream-client stalls on a current-thread runtime
fn ssh_task(key: &str) -> TaskEnvelope {
    use regent_sdk::hosts::transports::ssh2::Ssh2Auth;
    let method = Connection::Ssh2(Ssh2Auth::key(
        "ops",
        regent_sdk::secrets::SecretReference::from("id_ed25519", None),
    ));
    let builder = ManagedHostBuilder::new("ssh-host", "127.0.0.1:1", Some(method));
    let task =
        RegentTask::from(builder, DesiredState::new(), Mode::Assess).with_idempotency_key(key);
    TaskEnvelope::new(task, chrono::Utc::now(), "c-test")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs docker"]
async fn runner_executes_and_honours_cancels() {
    let infra = infra().await;
    let pool = unique("p");
    let dir = std::env::temp_dir().join(unique("runner-test-"));
    std::fs::create_dir_all(&dir).unwrap();
    let health_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = format!(
        r#"
[rabbitmq]
url = "{amqp}"
stream_port = {stream_port}
username = "regency"
password = {{ SecRef = "{rp}" }}
[couchdb]
url = "{couch}"
username = "{cu}"
password = {{ SecRef = "{cp}" }}
[health]
listen = "127.0.0.1:{health_port}"
[log]
format = "text"
[security]
internal = 1
external = 2
[runner]
pool = "{pool}"
lock_retry_sec = 1
[topology]
apply_partitions = {PARTITIONS}
"#,
        amqp = infra.rabbitmq.url,
        stream_port = infra.rabbitmq.stream_port,
        rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
        couch = infra.couchdb.url,
        cu = infra.couchdb.username.as_deref().unwrap(),
        cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
    );
    let config_path = dir.join("runner.toml");
    std::fs::write(&config_path, config).unwrap();

    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    let topology_config = TopologyConfig {
        apply_partitions: PARTITIONS,
        ..Default::default()
    };
    topology::declare_exchanges(&channel).await.unwrap();
    topology::declare_pool(&channel, &topology_config, &pool)
        .await
        .unwrap();
    topology::declare_control_stream(&channel, &topology_config)
        .await
        .unwrap();
    topology::declare_live_stream(&channel, &topology_config)
        .await
        .unwrap();
    // D24: follow regency.live like api does
    let live_batches = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let live_cancel = tokio_util::sync::CancellationToken::new();
    {
        let batches = live_batches.clone();
        tokio::spawn(regencylib::live::follow(
            infra.rabbitmq.clone(),
            infra.secrets.clone(),
            Duration::from_secs(0),
            live_cancel.clone(),
            |_| {},
            move |batch| batches.lock().unwrap().push(batch.to_vec()),
        ));
    }
    let mut streams = Vec::new();
    for exchange in [EX_OUTCOMES, EX_LIFECYCLE] {
        let queue = unique("test.runner.");
        channel
            .queue_declare(
                queue.as_str().into(),
                QueueDeclareOptions {
                    exclusive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        channel
            .queue_bind(
                queue.as_str().into(),
                exchange.into(),
                "#".into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        streams.push(
            channel
                .basic_consume(
                    queue.as_str().into(),
                    "".into(),
                    BasicConsumeOptions::default(),
                    FieldTable::default(),
                )
                .await
                .unwrap(),
        );
    }
    let mut lifecycle = streams.pop().unwrap();
    let mut reports = streams.pop().unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-runner"))
        .args(["--config", config_path.to_str().unwrap()])
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (log_lines, mut seen) = tokio::sync::watch::channel(Vec::<String>::new());
    let mut runner_log = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    tokio::spawn(async move {
        while let Ok(Some(line)) = runner_log.next_line().await {
            println!("{line}");
            log_lines.send_modify(|lines| lines.push(line));
        }
    });
    // wait until ready (control stream followed, partitions owned)
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(r) = reqwest::get(format!("http://127.0.0.1:{health_port}/readyz")).await
            && r.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(ready, "runner not ready");
    tokio::time::sleep(Duration::from_secs(2)).await; // partitions acquired

    // a cancellation before the task is queued
    let cancelled_key = unique("run:c:");
    let environment = environment(&infra.rabbitmq, &infra.secrets).await.unwrap();
    let cancel_publisher =
        tokio::time::timeout(Duration::from_secs(10), CancelPublisher::new(&environment))
            .await
            .expect("producer timeout")
            .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        cancel_publisher.publish(&CancelRequest::new(&cancelled_key, "User::\"admin\"")),
    )
    .await
    .expect("cancel publish timeout")
    .unwrap();
    // the runner learns it through the regency.control stream: queue the task
    // only once it has
    tokio::time::timeout(
        Duration::from_secs(30),
        seen.wait_for(|lines| {
            lines.iter().any(|line| {
                line.contains("cancellation requested") && line.contains(cancelled_key.as_str())
            })
        }),
    )
    .await
    .expect("the runner never read the cancellation")
    .unwrap();

    let publisher = Publisher::new(&connection).await.unwrap();
    let assess_key = unique("run:c:");
    let apply_key = unique("run:c:");
    let raw_key = unique("run:c:");
    let ssh_key = unique("run:c:");
    let other_sdk_key = unique("run:c:");
    let live_key = unique("run:c:");
    let agent_key = unique("run:c:");
    let agent_host = unique("agent-");
    let live_host = unique("h");
    let live_route = topology::apply_key(&pool, PARTITIONS, bucket(&live_host, PARTITIONS));
    let host = unique("h");
    let apply_route = topology::apply_key(&pool, PARTITIONS, bucket(&host, PARTITIONS));
    let assess_route = topology::assess_key(&pool);
    for (envelope, route) in [
        (
            task(&host, Mode::Assess, &assess_key, TargetUser::current_user()),
            &assess_route,
        ),
        (
            task(&host, Mode::Apply, &apply_key, TargetUser::current_user()),
            &apply_route,
        ),
        (
            task(
                &host,
                Mode::Assess,
                &cancelled_key,
                TargetUser::current_user(),
            ),
            &assess_route,
        ),
        (
            task(
                &host,
                Mode::Assess,
                &raw_key,
                TargetUser::user_raw("u", "p"),
            ),
            &assess_route,
        ),
        (ssh_task(&ssh_key), &assess_route),
        (live_task(&live_host, &live_key), &live_route),
        (agent_task(&agent_host, &agent_key), &assess_route),
    ] {
        publisher
            .publish_json(EX_TASKS, route, &envelope.to_bytes().unwrap())
            .await
            .unwrap();
    }
    // D20: a task serialized by another regent-sdk is refused, not misread
    let mut other_sdk = serde_json::to_value(task(
        &host,
        Mode::Assess,
        &other_sdk_key,
        TargetUser::current_user(),
    ))
    .unwrap();
    other_sdk["sdk_version"] = "0.0.1".into();
    other_sdk["task"] = serde_json::json!({"layout": "unknown"});
    publisher
        .publish_json(
            EX_TASKS,
            &assess_route,
            &serde_json::to_vec(&other_sdk).unwrap(),
        )
        .await
        .unwrap();

    let expected = [
        &assess_key,
        &apply_key,
        &raw_key,
        &ssh_key,
        &other_sdk_key,
        &live_key,
        &agent_key,
    ];
    let mut results = HashMap::new();
    while !expected.iter().all(|key| results.contains_key(*key)) {
        let delivery = tokio::time::timeout(Duration::from_secs(30), reports.next())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "reports missing: {:?}",
                    expected
                        .iter()
                        .filter(|key| !results.contains_key(**key))
                        .collect::<Vec<_>>()
                )
            })
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let decoded = decode_report(&delivery.data).unwrap();
        assert_eq!(decoded.origin, "c-test");
        results.insert(decoded.result.idempotency_key().to_string(), decoded);
    }
    assert!(
        results[&assess_key]
            .result
            .host_status()
            .unwrap()
            .is_compliant()
    );
    assert!(
        results[&apply_key]
            .result
            .host_status()
            .unwrap()
            .is_compliant()
    );
    assert!(
        results[&raw_key]
            .result
            .error()
            .unwrap()
            .to_string()
            .contains("D9")
    );
    assert!(
        !results.contains_key(&cancelled_key),
        "the task cancelled before it was queued ran anyway"
    );
    // D19: external level 2 refuses SSH without a HostKey (unverified server)
    let refusal = results[&ssh_key].result.error().unwrap().to_string();
    assert!(refusal.contains("security level"), "{refusal}");
    let refusal = results[&other_sdk_key].result.error().unwrap().to_string();
    assert!(refusal.contains("regent-sdk 0.0.1"), "{refusal}");
    // D51: no agent gateway holds that host's channel
    assert!(
        matches!(
            results[&agent_key].result.error(),
            Some(regent_sdk::RegentError::HostUnreachable(_))
        ),
        "{:?}",
        results[&agent_key].result.error()
    );

    // D24: the run's log travels with its report…
    let log = regent_sdk::hosts::live::RunLog::from_proto_bytes(
        results[&live_key].run_log_bytes.as_ref().expect("run log"),
    )
    .unwrap();
    let says_hello = |update: &LiveUpdate| matches!(&update.event, LiveEvent::Output { line, .. } if line == "hello from regency");
    assert!(log.updates().iter().any(says_hello), "{:?}", log.updates());
    assert!(log.updates().iter().all(|u| u.run_id == live_key));
    assert!(!log.is_truncated());
    // …and its live view went through regency.live
    let mut streamed = Vec::new();
    for _ in 0..50 {
        streamed = live_batches
            .lock()
            .unwrap()
            .iter()
            .flat_map(|bytes| {
                regencylib::live::decode_batch(bytes)
                    .unwrap()
                    .updates()
                    .iter()
                    .map(|u| u.to_owned())
                    .collect::<Vec<_>>()
            })
            .filter_map(|u| LiveUpdate::from_proto(&u).ok())
            .filter(|u| u.run_id == live_key)
            .collect();
        if streamed.iter().any(says_hello) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(streamed.iter().any(says_hello), "live view: {streamed:?}");
    live_cancel.cancel();

    let mut states: HashMap<(String, JobState), ()> = HashMap::new();
    while !(states.contains_key(&(cancelled_key.clone(), JobState::Cancelled))
        && states.contains_key(&(assess_key.clone(), JobState::Running)))
    {
        let delivery = tokio::time::timeout(Duration::from_secs(10), lifecycle.next())
            .await
            .expect("lifecycle")
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let event = LifecycleEvent::from_bytes(&delivery.data).unwrap();
        states.insert((event.job_id, event.state), ());
    }

    child.kill().await.unwrap();
    for partition in 0..PARTITIONS {
        let _ = channel
            .queue_delete(
                topology::apply_queue(&pool, PARTITIONS, partition)
                    .as_str()
                    .into(),
                Default::default(),
            )
            .await;
    }
    let _ = channel
        .queue_delete(
            topology::assess_queue(&pool).as_str().into(),
            Default::default(),
        )
        .await;
}

/// An Apply that takes about a second (a runbook that sleeps).
fn slow_apply(host: &str, key: &str) -> TaskEnvelope {
    let builder = ManagedHostBuilder::new(
        host,
        "localhost",
        Some(Connection::Localhost(TargetUser::current_user())),
    );
    let runbook = regent_sdk::Runbook::from_yaml(
        "Name: nap\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'sleep 1' }\n",
    )
    .unwrap();
    let task = RegentTask::runbook(builder, regent_sdk::RunbookCall::new("nap"), vec![runbook])
        .with_idempotency_key(key);
    TaskEnvelope::new(task, chrono::Utc::now(), "c-test")
}

// `[runner] apply_concurrency` caps the Apply runs run at once, every partition
// together (an Apply of thousands of hosts would otherwise open
// apply_prefetch × partitions connections at once).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs docker"]
async fn apply_concurrency_caps_reaches_across_partitions() {
    const CAP: usize = 2;
    let infra = infra().await;
    let pool = unique("p");
    let dir = std::env::temp_dir().join(unique("runner-test-"));
    std::fs::create_dir_all(&dir).unwrap();
    let health_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = format!(
        r#"
[rabbitmq]
url = "{amqp}"
stream_port = {stream_port}
username = "regency"
password = {{ SecRef = "{rp}" }}
[couchdb]
url = "{couch}"
username = "{cu}"
password = {{ SecRef = "{cp}" }}
[health]
listen = "127.0.0.1:{health_port}"
[log]
format = "text"
[security]
internal = 1
external = 2
[runner]
pool = "{pool}"
lock_retry_sec = 1
apply_prefetch = 4
apply_concurrency = {CAP}
live = false
[topology]
apply_partitions = {PARTITIONS}
"#,
        amqp = infra.rabbitmq.url,
        stream_port = infra.rabbitmq.stream_port,
        rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
        couch = infra.couchdb.url,
        cu = infra.couchdb.username.as_deref().unwrap(),
        cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
    );
    let config_path = dir.join("runner.toml");
    std::fs::write(&config_path, config).unwrap();

    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    let topology_config = TopologyConfig {
        apply_partitions: PARTITIONS,
        ..Default::default()
    };
    topology::declare_exchanges(&channel).await.unwrap();
    topology::declare_pool(&channel, &topology_config, &pool)
        .await
        .unwrap();
    topology::declare_control_stream(&channel, &topology_config)
        .await
        .unwrap();
    topology::declare_live_stream(&channel, &topology_config)
        .await
        .unwrap();
    // reports read below; lifecycle events need a queue too (published
    // with `mandatory`: unroutable = refused)
    let queue = unique("test.runner.");
    let lifecycle_queue = unique("test.runner.");
    for (q, exchange) in [(&queue, EX_OUTCOMES), (&lifecycle_queue, EX_LIFECYCLE)] {
        channel
            .queue_declare(
                q.as_str().into(),
                QueueDeclareOptions {
                    exclusive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        channel
            .queue_bind(
                q.as_str().into(),
                exchange.into(),
                "#".into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
    }
    let mut reports = channel
        .basic_consume(
            queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();

    let _child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-runner"))
        .args(["--config", config_path.to_str().unwrap()])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(r) = reqwest::get(format!("http://127.0.0.1:{health_port}/readyz")).await
            && r.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(ready, "runner not ready");
    tokio::time::sleep(Duration::from_secs(2)).await; // partitions acquired

    // six hosts spread over the partitions: without the cap, all at once
    let publisher = Publisher::new(&connection).await.unwrap();
    let mut partitions = std::collections::BTreeSet::new();
    let total = 6;
    for _ in 0..total {
        let host = unique("h");
        let partition = bucket(&host, PARTITIONS);
        partitions.insert(partition);
        let route = topology::apply_key(&pool, PARTITIONS, partition);
        publisher
            .publish_json(
                EX_TASKS,
                &route,
                &slow_apply(&host, &unique("run:c:")).to_bytes().unwrap(),
            )
            .await
            .unwrap();
    }
    assert!(
        partitions.len() > 1,
        "hosts all in one partition: {partitions:?}"
    );

    let mut spans = Vec::new();
    while spans.len() < total {
        let delivery = tokio::time::timeout(Duration::from_secs(60), reports.next())
            .await
            .expect("report")
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let result = decode_report(&delivery.data).unwrap().result;
        assert!(result.task_ran_to_completion(), "{:?}", result.outcome());
        spans.push((result.started_at(), result.finished_at()));
    }
    // most Apply runs running at the same instant
    let most = spans
        .iter()
        .map(|(start, _)| {
            spans
                .iter()
                .filter(|(s, f)| s <= start && start < f)
                .count()
        })
        .max()
        .unwrap();
    assert!(
        most <= CAP,
        "{most} Apply runs at once (cap {CAP}): {spans:?}"
    );
    assert_eq!(most, CAP, "the cap is also the parallelism: {spans:?}");
}
