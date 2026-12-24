//! End-to-end: the scheduler binary fires a schedule and expands a run command.
//! `cargo test -p scheduler -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).

use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use lapin::options::{BasicAckOptions, BasicConsumeOptions, QueueBindOptions, QueueDeclareOptions};
use lapin::types::FieldTable;
use regencylib::amqp::Publisher;
use regencylib::couch::Couch;
use regencylib::messages::*;
use regencylib::model::*;
use regencylib::recurrence::Recurrence;
use regencylib::selector::HostSelector;
use regencylib::testing::{infra, unique};
use regencylib::topology::{self, EX_COMMANDS, EX_TASKS};
use regent_sdk::DesiredState;
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::hosts::transports::{Connection, TargetUser};
use regent_sdk::task::Mode;

async fn put<T: serde::Serialize>(couch: &Couch, db: &str, id: &str, doc: T) {
    couch.put(db, &Stored::new(id, doc)).await.unwrap();
}

/// The hosts of `origin`'s tasks published within `seconds`.
async fn tasks_of(tasks: &mut lapin::Consumer, origin: &str, seconds: u64) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(delivery))) =
            tokio::time::timeout(Duration::from_secs(2), tasks.next()).await
        else {
            continue;
        };
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let envelope = TaskEnvelope::from_bytes(&delivery.data).unwrap();
        if envelope.header.origin == origin {
            seen.push(envelope.header.host_id.clone());
        }
    }
    seen
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs docker"]
async fn scheduler_fires_schedules_and_runs() {
    let infra = infra().await;
    let couch = Couch::from_config(&infra.couchdb, &infra.secrets)
        .await
        .unwrap();
    for db in regencylib::databases::STATIC {
        regencylib::databases::ensure(&couch, db).await.unwrap();
    }
    let source = unique("src");
    let pool = unique("pool");
    let host = unique("h");
    let item = |body| CatalogItem {
        body,
        revision: "r1".into(),
    };
    let source_item = item(CatalogBody::Source(SourceDef {
        source_id: source.clone(),
        kind: SourceKind::Api,
        repo: None,
        branch: None,
        path: None,
        poll_interval_sec: 300,
        credentials: None,
        sync: Default::default(),
        collector: None,
        ansible_inventory: None,
    }));
    let hostdef = item(CatalogBody::Hostdef(HostDef {
        source_id: source.clone(),
        host_id: host.clone(),
        builder: ManagedHostBuilder::new(
            &host,
            "localhost",
            Some(Connection::Localhost(TargetUser::current_user())),
        ),
        labels: BTreeMap::from([("role".to_string(), "web".to_string())]),
        pool: Some(pool.clone()),
        engine: regent_sdk::engine::EngineKind::Embedded,
        groups: Vec::new(),
        collected_sources: Vec::new(),
        credential: None,
    }));
    let state = item(CatalogBody::DesiredState(DesiredStateDef {
        source_id: source.clone(),
        name: "base".into(),
        state: DesiredState::new().into(),
    }));
    let assignment = item(CatalogBody::Assignment(AssignmentDef {
        source_id: source.clone(),
        name: "web".into(),
        // D29: the assignment selects its hosts by labels
        selector: regencylib::labels::LabelSelector::parse(r#"{role="web"}"#).unwrap(),
        priority: 0,
        desired_states: vec![format!("{source}/base")],
        exclude: Vec::new(),
    }));
    for doc in [&source_item, &hostdef, &state, &assignment] {
        put(&couch, DB_CATALOG, &doc.doc_id(), doc).await;
    }
    let schedule = |id: &str, author: &str| Schedule {
        schedule_id: id.to_string(),
        recurrence: Recurrence::Every { seconds: 2 },
        assignment: format!("{source}/web"),
        selector: None,
        runbook: None,
        mode: Mode::Assess,
        pool: None,
        author: author.to_string(),
        author_groups: vec![],
        enabled: true,
        source: None,
        waves: None,
    };
    let allowed = unique("o");
    let denied = unique("o");
    put(
        &couch,
        DB_ORDERS,
        &schedule_doc_id(&allowed),
        schedule(&allowed, "User::\"admin\""),
    )
    .await;
    put(
        &couch,
        DB_ORDERS,
        &schedule_doc_id(&denied),
        schedule(&denied, "User::\"nobody\""),
    )
    .await;

    // observe the pool's tasks
    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    topology::declare_exchanges(&channel).await.unwrap();
    // rollout events are published mandatory: recorder's queue takes them
    topology::declare_lifecycle_recorder(&channel, &topology::TopologyConfig::default())
        .await
        .unwrap();
    let queue = unique("test.scheduler.");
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
            EX_TASKS.into(),
            format!("{pool}.#").as_str().into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let mut tasks = channel
        .basic_consume(
            queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();

    let dir = std::env::temp_dir().join(unique("scheduler-test-"));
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
username = "regency"
password = {{ SecRef = "{rp}" }}
[couchdb]
url = "{couch}"
username = "admin"
password = {{ SecRef = "{cp}" }}
[health]
listen = "127.0.0.1:{health_port}"
[log]
format = "text"
[security]
internal = 1
external = 1
[scheduler]
shards = 4
lock_retry_sec = 1
[topology]
apply_partitions = 2
"#,
        amqp = infra.rabbitmq.url,
        couch = infra.couchdb.url,
        rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
        cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
    );
    let config_path = dir.join("scheduler.toml");
    std::fs::write(&config_path, config).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-scheduler"))
        .args(["--config", config_path.to_str().unwrap()])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // the allowed schedule fires (with a TTL), the denied one never does
    let delivery = tokio::time::timeout(Duration::from_secs(20), tasks.next())
        .await
        .expect("a task")
        .unwrap()
        .unwrap();
    delivery.ack(BasicAckOptions::default()).await.unwrap();
    let envelope = TaskEnvelope::from_bytes(&delivery.data).unwrap();
    let key = envelope.task.idempotency_key().to_string();
    assert!(key.starts_with(&format!("rec:{allowed}:")), "{key}");
    assert!(key.ends_with(&format!(":{host}")));
    assert_eq!(envelope.header.origin, allowed);
    assert!(
        envelope.header.state_revision.is_some() && !envelope.header.ad_hoc,
        "effective state (D23)"
    );
    // D30: the schedule's assignment only
    assert_eq!(
        envelope.header.assignment.as_deref(),
        Some(format!("{source}/web").as_str())
    );
    assert!(delivery.properties.expiration().is_some());
    assert!(
        envelope.task.managed_host_builder().connection.is_some(),
        "the host's connection"
    );

    // a run command
    let publisher = Publisher::new(&connection).await.unwrap();
    let command_id = unique("cmd");
    let command = Command::new(
        command_id.clone(),
        "User::\"admin\"",
        CommandBody::Run(RunCommand {
            selector: HostSelector::hosts([host.clone()]),
            ad_hoc: None,
            mode: Mode::Apply,
            pool: None,
            repl: None,
            runbook: None,
            runbooks: Vec::new(),
            runbook_versions: Vec::new(),
            ignore_pause: false,
            waves: None,
            author_groups: Vec::new(),
        }),
    );
    publisher
        .publish_json(EX_COMMANDS, "run", &command.to_bytes().unwrap())
        .await
        .unwrap();
    let mut saw_run = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(delivery))) =
            tokio::time::timeout(Duration::from_secs(5), tasks.next()).await
        else {
            continue;
        };
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let envelope = TaskEnvelope::from_bytes(&delivery.data).unwrap();
        let key = envelope.task.idempotency_key();
        assert!(
            !key.starts_with(&format!("rec:{denied}:")),
            "denied schedule fired"
        );
        // D30: one task per assignment of the host
        if key == run_key(&command_id, &host, Some(&format!("{source}/web"))) {
            assert_eq!(
                envelope.header.assignment.as_deref(),
                Some(format!("{source}/web").as_str())
            );
            assert_eq!(envelope.task.mode(), Mode::Apply);
            assert!(
                delivery
                    .routing_key
                    .as_str()
                    .starts_with(&format!("{pool}.2."))
            );
            saw_run = true;
            break;
        }
    }
    assert!(saw_run, "run command not expanded");

    // D59: a run in waves of one host: the second host only once the
    // first one's job completed
    let second = format!("{host}-b");
    let second_def = item(CatalogBody::Hostdef(HostDef {
        host_id: second.clone(),
        builder: ManagedHostBuilder::new(
            &second,
            "localhost",
            Some(Connection::Localhost(TargetUser::current_user())),
        ),
        ..match &hostdef.body {
            CatalogBody::Hostdef(def) => def.clone(),
            _ => unreachable!(),
        }
    }));
    put(&couch, DB_CATALOG, &second_def.doc_id(), &second_def).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let jobs = jobs_db(&month_of(chrono::Utc::now()));
    regencylib::databases::ensure(&couch, &jobs).await.unwrap();
    let rollout_id = unique("cmd");
    let command = Command::new(
        rollout_id.clone(),
        "User::\"admin\"",
        CommandBody::Run(RunCommand {
            selector: HostSelector::hosts([host.clone(), second.clone()]),
            ad_hoc: None,
            mode: Mode::Apply,
            pool: None,
            repl: None,
            runbook: None,
            runbooks: Vec::new(),
            runbook_versions: Vec::new(),
            ignore_pause: false,
            waves: Some(regencylib::rollout::WavePlan::with_sizes("1").unwrap()),
            author_groups: Vec::new(),
        }),
    );
    publisher
        .publish_json(EX_COMMANDS, "run", &command.to_bytes().unwrap())
        .await
        .unwrap();
    let first_wave = tasks_of(&mut tasks, &rollout_id, 15).await;
    assert_eq!(first_wave, vec![host.clone()], "one host first");
    let job_id = run_key(&rollout_id, &host, Some(&format!("{source}/web")));
    let mut job = JobDoc::from_event(&LifecycleEvent::new(
        &job_id,
        JobState::Completed,
        command.issued_at,
        &rollout_id,
        &host,
        Mode::Apply,
    ));
    job.result = Some(HostState {
        compliance: "remediated".to_string(),
        items: Vec::new(),
        error: None,
        notes: regencylib::model::StateNotes::default(),
    });
    put(&couch, &jobs, &job_doc_id(&job_id), &job).await;
    let second_wave = tasks_of(&mut tasks, &rollout_id, 30).await;
    assert_eq!(second_wave, vec![second.clone()], "then the next wave");

    // D65: a runbook schedule on a label selector, its input default
    // applied at fire time
    let runbook = item(CatalogBody::Runbook(RunbookDef {
        source_id: source.clone(),
        runbook: regent_sdk::Runbook::from_yaml(
            "Name: purge\nFrom: Host\nInputs:\n  Days: { Type: Number, Default: 7 }\nActions:\n  - Detail: !Command { Cmd: 'true' }\n",
        )
        .unwrap(),
    }));
    put(&couch, DB_CATALOG, &runbook.doc_id(), &runbook).await;
    let purge = unique("o");
    put(
        &couch,
        DB_ORDERS,
        &schedule_doc_id(&purge),
        Schedule {
            assignment: String::new(),
            selector: Some(regencylib::labels::LabelSelector::parse(r#"{role="web"}"#).unwrap()),
            runbook: Some(regent_sdk::RunbookCall::new("purge")),
            mode: Mode::Apply,
            ..schedule(&purge, "User::\"admin\"")
        },
    )
    .await;
    let mut purged = tasks_of(&mut tasks, &purge, 20).await;
    purged.sort();
    purged.dedup();
    let mut both = vec![host.clone(), second.clone()];
    both.sort();
    assert_eq!(purged, both, "every host the selector matches");

    // D66: a run uses the runbook as accepted, not the catalog's
    let accepted = regent_sdk::Runbook::from_yaml(
        "Name: purge\nFrom: Host\nActions:\n  - Detail: !Command { Cmd: 'echo approved' }\n",
    )
    .unwrap();
    let version = regencylib::runbooks::RunbookVersion {
        name: "purge".to_string(),
        revision: "approved".to_string(),
        scripts: Vec::new(),
    };
    let approved_id = unique("cmd");
    let command = Command::new(
        approved_id.clone(),
        "User::\"admin\"",
        CommandBody::Run(RunCommand {
            selector: HostSelector::hosts([host.clone()]),
            ad_hoc: None,
            mode: Mode::Apply,
            pool: None,
            repl: None,
            runbook: Some(regent_sdk::RunbookCall::new("purge")),
            runbooks: vec![accepted.clone()],
            runbook_versions: vec![version.clone()],
            ignore_pause: false,
            waves: None,
            author_groups: Vec::new(),
        }),
    );
    publisher
        .publish_json(EX_COMMANDS, "run", &command.to_bytes().unwrap())
        .await
        .unwrap();
    let mut ran = None;
    while let Ok(Some(Ok(delivery))) =
        tokio::time::timeout(Duration::from_secs(15), tasks.next()).await
    {
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let envelope = TaskEnvelope::from_bytes(&delivery.data).unwrap();
        if envelope.task.idempotency_key() == run_key(&approved_id, &host, None) {
            ran = Some((envelope.task.runbooks().to_vec(), envelope.header.runbooks));
            break;
        }
    }
    assert_eq!(
        ran,
        Some((vec![accepted], vec![version])),
        "the accepted version"
    );

    child.kill().await.unwrap();
    for q in [
        topology::assess_queue(&pool),
        topology::apply_queue(&pool, 2, 0),
        topology::apply_queue(&pool, 2, 1),
    ] {
        let _ = channel
            .queue_delete(q.as_str().into(), Default::default())
            .await;
    }
    for id in [
        schedule_doc_id(&allowed),
        schedule_doc_id(&denied),
        schedule_doc_id(&purge),
    ] {
        if let Some(stored) = couch
            .get::<serde_json::Value>(DB_ORDERS, &id)
            .await
            .unwrap()
        {
            couch
                .delete(DB_ORDERS, &id, stored.rev.as_deref().unwrap())
                .await
                .unwrap();
        }
    }
}
