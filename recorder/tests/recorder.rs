//! End-to-end: the recorder binary between RabbitMQ and CouchDB.
//! `cargo test -p recorder -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).

use std::time::Duration;

use chrono::Utc;
use lapin::BasicProperties;
use regencylib::amqp::Publisher;
use regencylib::couch::Couch;
use regencylib::messages::*;
use regencylib::model::*;
use regencylib::recurrence::Recurrence;
use regencylib::testing::{infra, unique};
use regencylib::topology::{
    self, EX_COMMANDS, EX_LIFECYCLE, EX_OUTCOMES, EX_TASKS, TopologyConfig,
};
use regent_sdk::DesiredState;
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use regent_sdk::state::compliance::ManagedHostStatus;
use regent_sdk::task::{Mode, RegentTask, RegentTaskReport};
use serde_json::Value;

async fn eventually<T, F, Fut>(what: &str, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    for _ in 0..100 {
        if let Some(value) = probe().await {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}");
}

fn result(key: &str, host: &str, offset_ms: i64) -> RegentTaskReport {
    let now = Utc::now();
    RegentTaskReport::from(
        key.to_string(),
        host.to_string(),
        Mode::Assess,
        now,
        now + chrono::Duration::milliseconds(offset_ms),
        Ok(ManagedHostStatus::compliant()),
    )
}

#[tokio::test]
#[ignore = "needs docker"]
async fn recorder_records_everything() {
    let infra = infra().await;
    let couch = Couch::from_config(&infra.couchdb, &infra.secrets)
        .await
        .unwrap();
    for db in regencylib::databases::STATIC {
        regencylib::databases::ensure(&couch, db).await.unwrap();
    }
    let dir = std::env::temp_dir().join(unique("recorder-test-"));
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
[recorder]
first_cleanup_delay_sec = 0
"#,
        amqp = infra.rabbitmq.url,
        couch = infra.couchdb.url,
        rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
        cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
    );
    let config_path = dir.join("recorder.toml");
    std::fs::write(&config_path, config).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-recorder"))
        .args(["--config", config_path.to_str().unwrap()])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let publisher = Publisher::new(&connection).await.unwrap();
    // wait for recorder's queues
    eventually("recorder queues", || async {
        let channel = connection.create_channel().await.ok()?;
        channel
            .queue_declare(
                topology::Q_COMMANDS_RECORDER.into(),
                lapin::options::QueueDeclareOptions {
                    passive: true,
                    ..Default::default()
                },
                Default::default(),
            )
            .await
            .ok()
            .filter(|q| q.consumer_count() > 0)
    })
    .await;

    let host = unique("host-");
    let key = unique("run:c1:");
    let created_at = Utc::now();
    let month = month_of(created_at);

    // lifecycle, out of schedule: RUNNING before PENDING
    for state in [JobState::Running, JobState::Pending] {
        let event = LifecycleEvent::new(&key, state, created_at, "c1", &host, Mode::Assess);
        publisher
            .publish_json(
                EX_LIFECYCLE,
                &event.routing_key(),
                &event.to_bytes().unwrap(),
            )
            .await
            .unwrap();
    }
    let job: Stored<JobDoc> = eventually("job RUNNING", || async {
        couch
            .get::<JobDoc>(&jobs_db(&month), &job_doc_id(&key))
            .await
            .ok()?
            .filter(|j| j.doc.states.len() == 2)
    })
    .await;
    assert_eq!(job.doc.state, JobState::Running);

    // report, then a duplicate with another finished_at: recorder handles
    // messages concurrently, so either may be recorded first; the other must
    // be dropped consistently (D4)
    let first = result(&key, &host, 100);
    let second = result(&key, &host, 5000);
    // D24: with the run's log, cropped by its producer
    let mut run_log = regent_sdk::hosts::live::RunLog::new(200);
    for seq in 1..=10 {
        run_log.push(regent_sdk::hosts::live::LiveUpdate {
            run_id: key.clone(),
            host_id: host.clone(),
            mode: regent_sdk::task::Mode::Assess,
            seq,
            at: chrono::Utc::now(),
            event: regent_sdk::hosts::live::LiveEvent::Output {
                exec_id: 1,
                stream: regent_sdk::hosts::live::OutputStream::Stdout,
                line: format!("line {seq}"),
            },
        });
    }
    assert!(run_log.omitted_updates() > 0);
    // D28: what an agent-based host's agent says about itself
    let reporter_bytes = {
        use regent_sdk::proto::runtime::Serialize;
        let mut reporter = regent_sdk::proto::ReporterInfo::new();
        reporter.set_agent("regops");
        reporter.set_agent_version("0.17.0");
        reporter.set_source_revision("abc123");
        reporter.set_source_repo("https://git.example/infra.git");
        reporter.set_source_branch("main");
        reporter.set_source_path("web.yaml");
        reporter.set_desired_state_json(r#"{"Attributes":[]}"#);
        reporter.labels_mut().insert("role", "web");
        reporter.labels_mut().insert("host", "spoofed");
        reporter.serialize().unwrap()
    };
    for r in [&first, &second] {
        let mut envelope = report_envelope(
            r.to_proto_bytes().unwrap(),
            reporter_bytes.clone(),
            created_at,
            "c1",
            "runner/test",
        );
        regencylib::messages::set_run_log(&mut envelope, &run_log).unwrap();
        publisher
            .publish(
                EX_OUTCOMES,
                "assess",
                &encode_report(&envelope).unwrap(),
                BasicProperties::default(),
            )
            .await
            .unwrap();
    }
    let job: Stored<JobDoc> = eventually("job COMPLETED", || async {
        couch
            .get::<JobDoc>(&jobs_db(&month), &job_doc_id(&key))
            .await
            .ok()?
            .filter(|j| j.doc.state == JobState::Completed)
    })
    .await;
    assert_eq!(job.doc.result.as_ref().unwrap().compliance, "compliant");
    let host_doc: Stored<HostDoc> = eventually("host doc", || async {
        couch
            .get::<HostDoc>(DB_STATE, &host_doc_id(&host))
            .await
            .ok()?
    })
    .await;
    assert_eq!(host_doc.doc.state.compliance, "compliant");
    let agent = host_doc
        .doc
        .agent
        .as_ref()
        .expect("agent report kept (D28)");
    assert_eq!(agent.agent, "regops");
    assert_eq!(agent.revision, "abc123");
    assert_eq!(agent.repo, "https://git.example/infra.git");
    assert_eq!(
        agent.labels,
        std::collections::BTreeMap::from([("role".to_string(), "web".to_string())]),
        "the built-in host label is refused"
    );
    assert!(agent.desired_state.is_some());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let report: Stored<ReportDoc> = couch
        .get(&outcomes_db(&month), &report_doc_id(&key))
        .await
        .unwrap()
        .unwrap();
    let recorded = [&first, &second]
        .into_iter()
        .find(|r| r.finished_at() == report.doc.finished_at)
        .expect("the stored report is one of the two");
    let attachment = couch
        .get_attachment(
            &outcomes_db(&month),
            &report_doc_id(&key),
            OUTCOME_ATTACHMENT,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(attachment, recorded.to_proto_bytes().unwrap());
    let summary = report.doc.run_log.as_ref().expect("run log summary");
    assert_eq!(summary, &regencylib::model::RunLogSummary::of(&run_log));
    assert!(summary.cropped());
    let stored_log = couch
        .get_attachment(
            &outcomes_db(&month),
            &report_doc_id(&key),
            regencylib::model::RUN_LOG_ATTACHMENT,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_log, run_log.to_proto_bytes().unwrap());
    assert_eq!(
        job.doc.report.as_ref().unwrap().finished_at,
        report.doc.finished_at,
        "job follows the recorded report"
    );

    // an expired task becomes EXPIRED
    let pool = unique("testpool");
    let topology_config = TopologyConfig {
        apply_partitions: 1,
        ..Default::default()
    };
    let channel = connection.create_channel().await.unwrap();
    topology::declare_pool(&channel, &topology_config, &pool)
        .await
        .unwrap();
    let dead_key = unique("rec:o1:1-a:");
    let task = RegentTask::from(
        ManagedHostBuilder::new(&host, "x:22", None),
        DesiredState::new(),
        Mode::Assess,
    )
    .with_idempotency_key(dead_key.clone());
    let envelope = TaskEnvelope::new(task, created_at, "o1");
    publisher
        .publish(
            EX_TASKS,
            &topology::assess_key(&pool),
            &envelope.to_bytes().unwrap(),
            BasicProperties::default().with_expiration("1".into()),
        )
        .await
        .unwrap();
    let dead: Stored<JobDoc> = eventually("job EXPIRED", || async {
        couch
            .get::<JobDoc>(&jobs_db(&month), &job_doc_id(&dead_key))
            .await
            .ok()?
    })
    .await;
    assert_eq!(dead.doc.state, JobState::Expired);
    for partition in 0..1 {
        let _ = channel
            .queue_delete(
                topology::apply_queue(&pool, 1, partition).as_str().into(),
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

    // commands
    let schedule_id = unique("schedule");
    let schedule = Schedule {
        schedule_id: schedule_id.clone(),
        recurrence: Recurrence::Every { seconds: 300 },
        assignment: "git/web".into(),
        selector: None,
        runbook: None,
        mode: Mode::Assess,
        pool: None,
        author: "User::\"admin\"".into(),
        author_groups: vec![],
        enabled: true,
        source: None,
        waves: None,
    };
    let refused_source = unique("nosource");
    let commands = [
        Command::new(
            unique("c"),
            "User::\"admin\"",
            CommandBody::ScheduleUpsert(schedule.clone()),
        ),
        Command::new(
            unique("c"),
            "User::\"admin\"",
            CommandBody::SettingsSet {
                key: "retention_months".into(),
                value: Value::from(5),
            },
        ),
        Command::new(
            unique("c"),
            "User::\"admin\"",
            CommandBody::CatalogUpsert(CatalogItem {
                body: CatalogBody::DesiredState(DesiredStateDef {
                    source_id: refused_source.clone(),
                    name: "x".into(),
                    state: DesiredState::new().into(),
                }),
                revision: "1".into(),
            }),
        ),
        // D28: a Git source's synchronized head
        Command::new(
            unique("c"),
            "sourcesync",
            CommandBody::CatalogSourceSynced(regencylib::model::SourceHeadDoc {
                source_id: refused_source.clone(),
                repo: "https://git.example/infra.git".into(),
                branch: "main".into(),
                revision: "def456".into(),
                at: chrono::Utc::now(),
            }),
        ),
    ];
    for command in &commands {
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().unwrap(),
            )
            .await
            .unwrap();
    }
    let stored: Stored<Schedule> = eventually("schedule", || async {
        couch
            .get::<Schedule>(DB_ORDERS, &schedule_doc_id(&schedule_id))
            .await
            .ok()?
    })
    .await;
    assert_eq!(stored.doc, schedule);
    let first_rev = stored.rev.clone();
    eventually("settings", || async {
        couch
            .get::<SettingsDoc>(DB_SETTINGS, SETTINGS_DOC_ID)
            .await
            .ok()?
            .filter(|s| s.doc.retention_months() == Some(5))
    })
    .await;
    let head: Stored<regencylib::model::SourceHeadDoc> = eventually("source head", || async {
        couch
            .get::<regencylib::model::SourceHeadDoc>(
                DB_STATE,
                &regencylib::model::source_head_doc_id(&refused_source),
            )
            .await
            .ok()?
    })
    .await;
    assert_eq!(head.doc.revision, "def456");
    // D66: editing a runbook's documentation keeps its revision
    let source_id = unique("ui");
    let source: CatalogItem = serde_json::from_value(serde_json::json!({
        "type": "source", "revision": "1", "source_id": source_id, "kind": "api",
    }))
    .unwrap();
    let runbook = |revision: &str, yaml: &str| CatalogItem {
        body: CatalogBody::Runbook(regencylib::model::RunbookDef {
            source_id: source_id.clone(),
            runbook: regent_sdk::Runbook::from_yaml(&format!("Name: purge\nFrom: Host\n{yaml}"))
                .unwrap(),
        }),
        revision: revision.into(),
    };
    let action = |cmd: &str| format!("Actions:\n  - Detail: !Command {{ Cmd: '{cmd}' }}\n");
    let documented = format!("Guide: careful\n{}", action("true"));
    for (item, revision, guide) in [
        (source.clone(), "1", false),
        (runbook("a", &action("true")), "a", false),
        (runbook("b", &documented), "a", true),
        (runbook("c", &action("false")), "c", false),
    ] {
        let command = Command::new(
            unique("c"),
            "User::\"admin\"",
            CommandBody::CatalogUpsert(item.clone()),
        );
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().unwrap(),
            )
            .await
            .unwrap();
        eventually("catalog item", || async {
            couch
                .get::<CatalogItem>(regencylib::model::DB_CATALOG, &item.doc_id())
                .await
                .ok()?
                .filter(|stored| {
                    stored.doc.revision == revision
                        && match &stored.doc.body {
                            CatalogBody::Runbook(def) => def.runbook.guide.is_some() == guide,
                            _ => true,
                        }
                })
        })
        .await;
    }
    // tokens created back to back are all kept, whatever a user.upsert built
    // from an older account carries
    let account = unique("ci");
    let send = async |issuer: &str, body: CommandBody| {
        let command = Command::new(unique("c"), issuer, body);
        publisher
            .publish_json(
                EX_COMMANDS,
                command.routing_key(),
                &command.to_bytes().unwrap(),
            )
            .await
            .unwrap();
    };
    let admin = "User::\"admin\"";
    let user: UserDoc = serde_json::from_value(serde_json::json!({
        "name": account, "account": "service_account",
    }))
    .unwrap();
    send(admin, CommandBody::UserUpsert(user.clone())).await;
    let tokens = |names: &'static [&'static str], disabled: bool| {
        let (couch, account) = (couch.clone(), account.clone());
        eventually("account with its tokens", move || {
            let (couch, account) = (couch.clone(), account.clone());
            async move {
                let stored = couch
                    .get::<UserDoc>(DB_USERS, &user_doc_id(&account))
                    .await
                    .ok()??;
                let mut kept: Vec<&str> = stored
                    .doc
                    .tokens
                    .iter()
                    .map(|t| t.token_id.as_str())
                    .collect();
                kept.sort();
                (kept == names && stored.doc.disabled == disabled).then_some(())
            }
        })
    };
    tokens(&[], false).await;
    for token_id in ["t1", "t2", "t3"] {
        let token: TokenHash =
            serde_json::from_value(serde_json::json!({ "token_id": token_id, "hash": "h" }))
                .unwrap();
        let name = account.clone();
        send(admin, CommandBody::UserTokenAdd { name, token }).await;
    }
    tokens(&["t1", "t2", "t3"], false).await;
    let disabled = UserDoc {
        disabled: true,
        ..user
    };
    send(admin, CommandBody::UserUpsert(disabled)).await;
    tokens(&["t1", "t2", "t3"], true).await;
    send(
        admin,
        CommandBody::UserTokenRevoke {
            name: account.clone(),
            token_id: "t2".into(),
        },
    )
    .await;
    tokens(&["t1", "t3"], true).await;

    // D50: a Git source's schedules and policies go with it
    let git = unique("git");
    let git_source: CatalogItem = serde_json::from_value(serde_json::json!({
        "type": "source", "revision": "1", "source_id": git, "kind": "git",
        "repo": "https://git.example/infra.git",
    }))
    .unwrap();
    let source_doc = git_source.doc_id();
    let owned = Schedule {
        schedule_id: format!("{git}.nightly"),
        source: Some(git.clone()),
        ..schedule.clone()
    };
    let policy: PolicyDoc = serde_json::from_value(serde_json::json!({
        "policy_id": format!("{git}.readers"),
        "text": "permit(principal, action, resource);",
        "source": git,
    }))
    .unwrap();
    send(admin, CommandBody::CatalogUpsert(git_source)).await;
    eventually("Git source", || async {
        couch
            .get::<Value>(regencylib::model::DB_CATALOG, &source_doc)
            .await
            .ok()?
    })
    .await;
    send(
        "service:sourcesync",
        CommandBody::ScheduleUpsert(owned.clone()),
    )
    .await;
    send(
        "service:sourcesync",
        CommandBody::PolicyUpsert(policy.clone()),
    )
    .await;
    let owned_ids = [
        (DB_ORDERS, schedule_doc_id(&owned.schedule_id)),
        (DB_POLICIES, policy_doc_id(&policy.policy_id)),
    ];
    for (db, id) in &owned_ids {
        eventually("owned by the source", || async {
            couch.get::<Value>(db, id).await.ok()?
        })
        .await;
    }
    send(
        admin,
        CommandBody::CatalogDelete {
            doc_id: source_doc.clone(),
            source_id: git.clone(),
        },
    )
    .await;
    for (db, id) in &owned_ids {
        eventually("deleted with its source", || async {
            couch
                .get::<Value>(db, id)
                .await
                .ok()?
                .is_none()
                .then_some(())
        })
        .await;
    }
    // a sync still under way does not bring it back
    send(
        "service:sourcesync",
        CommandBody::ScheduleUpsert(owned.clone()),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        couch
            .get::<Value>(DB_ORDERS, &owned_ids[0].1)
            .await
            .unwrap()
            .is_none()
    );

    // re-applying the same schedule keeps its revision (D3 keys stay stable)
    publisher
        .publish_json(
            EX_COMMANDS,
            commands[0].routing_key(),
            &commands[0].to_bytes().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let again: Stored<Schedule> = couch
        .get(DB_ORDERS, &schedule_doc_id(&schedule_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.rev, first_rev);
    assert!(
        couch
            .get::<Value>(DB_CATALOG, &format!("desired_state:{refused_source}:x"))
            .await
            .unwrap()
            .is_none()
    );

    // host deletion
    let delete = Command::new(
        unique("c"),
        "User::\"admin\"",
        CommandBody::HostDelete {
            host_id: host.clone(),
        },
    );
    publisher
        .publish_json(
            EX_COMMANDS,
            delete.routing_key(),
            &delete.to_bytes().unwrap(),
        )
        .await
        .unwrap();
    eventually("host deleted", || async {
        let gone = couch
            .get::<Value>(DB_STATE, &host_doc_id(&host))
            .await
            .ok()?
            .is_none()
            && couch
                .get::<Value>(&jobs_db(&month), &job_doc_id(&key))
                .await
                .ok()?
                .is_none()
            && couch
                .get::<Value>(&outcomes_db(&month), &report_doc_id(&key))
                .await
                .ok()?
                .is_none();
        gone.then_some(())
    })
    .await;

    // restore the default retention for other test runs
    let reset = Command::new(
        unique("c"),
        "User::\"admin\"",
        CommandBody::SettingsSet {
            key: "retention_months".into(),
            value: Value::from(3),
        },
    );
    publisher
        .publish_json(EX_COMMANDS, reset.routing_key(), &reset.to_bytes().unwrap())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    child.kill().await.unwrap();
}
