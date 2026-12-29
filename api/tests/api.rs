//! End-to-end: the api binary with CouchDB and RabbitMQ (documents are
//! written directly, standing in for recorder).
//! `cargo test -p api -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use futures::StreamExt;
use lapin::options::{BasicAckOptions, BasicConsumeOptions, QueueBindOptions, QueueDeclareOptions};
use lapin::types::FieldTable;
use regencylib::api::regency_client::RegencyClient;
use regencylib::couch::Couch;
use regencylib::messages::{Command, CommandBody};
use regencylib::model::*;
use regencylib::proto as api;
use regencylib::testing::{infra, unique};
use regencylib::topology::{self, EX_COMMANDS};
use regent_sdk::DesiredState;
use regent_sdk::hosts::managed_host::ManagedHostBuilder;
use tonic::Request;
use tonic::transport::Channel;

/// RFC 6238 code of `secret` at `step` (30 s steps, 6 digits).
fn totp(secret: &[u8], step: i64) -> String {
    use hmac::{KeyInit, Mac};
    let mut mac = hmac::Hmac::<sha1::Sha1>::new_from_slice(secret).unwrap();
    mac.update(&(step as u64).to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let value = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    format!("{:06}", value % 1_000_000)
}

fn authed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs docker"]
async fn backend_authenticates_authorizes_and_streams() {
    let infra = infra().await;
    let couch = Couch::from_config(&infra.couchdb, &infra.secrets)
        .await
        .unwrap();
    for db in regencylib::databases::STATIC {
        regencylib::databases::ensure(&couch, db).await.unwrap();
    }
    let source = unique("src");
    let host = unique("h");
    let alice = unique("alice");
    let env = unique("test");
    let hash = argon2::Argon2::default()
        .hash_password(b"alice-password-123")
        .unwrap()
        .to_string();
    couch
        .put(
            DB_USERS,
            &Stored::new(
                user_doc_id(&alice),
                UserDoc {
                    name: alice.clone(),
                    account: AccountKind::User,
                    password_hash: Some(hash),
                    tokens: vec![],
                    groups: BTreeSet::from(["operators".to_string()]),
                    disabled: false,
                    bootstrap: false,
                    sessions_after: None,
                    mfa: None,
                    password_changed_at: None,
                    password_history: Vec::new(),
                    must_change_password: false,
                    kind: None,
                    scim: None,
                },
            ),
        )
        .await
        .unwrap();
    let items = [
        CatalogBody::Source(SourceDef {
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
        }),
        CatalogBody::Hostdef(HostDef {
            source_id: source.clone(),
            host_id: host.clone(),
            builder: ManagedHostBuilder::new(&host, "10.0.0.1:22", None),
            labels: BTreeMap::from([("env".to_string(), env.clone())]),
            pool: None,
            engine: regent_sdk::engine::EngineKind::Embedded,
            groups: Vec::new(),
            collected_sources: Vec::new(),
            credential: None,
        }),
        CatalogBody::DesiredState(DesiredStateDef {
            source_id: source.clone(),
            name: "base".into(),
            state: DesiredState::new().into(),
        }),
        // D29: an assignment selects by labels, here the built-in host label
        CatalogBody::Assignment(AssignmentDef {
            source_id: source.clone(),
            name: "base".into(),
            selector: regencylib::labels::LabelSelector::parse(&format!("{{host=\"{host}\"}}"))
                .unwrap(),
            priority: 0,
            desired_states: vec![format!("{source}/base")],
            exclude: Vec::new(),
        }),
    ];
    for body in items {
        let item = CatalogItem {
            body,
            revision: "1".into(),
        };
        couch
            .put(DB_CATALOG, &Stored::new(item.doc_id(), item))
            .await
            .unwrap();
    }
    // D28: an agent-based host, known only by its agent's report: its labels
    // put it in two assignments (D29), ordered by priority before name
    let pro = unique("pro");
    let role = unique("role");
    let role_selector =
        regencylib::labels::LabelSelector::parse(&format!("{{role=\"{role}\"}}")).unwrap();
    for (name, priority) in [("pro", 5), ("zearly", 1)] {
        let body = CatalogBody::Assignment(AssignmentDef {
            source_id: source.clone(),
            name: name.into(),
            selector: role_selector.clone(),
            priority,
            desired_states: vec![format!("{source}/base")],
            exclude: Vec::new(),
        });
        let item = CatalogItem {
            body,
            revision: "1".into(),
        };
        couch
            .put(DB_CATALOG, &Stored::new(item.doc_id(), item))
            .await
            .unwrap();
    }
    let mut pro_doc = HostDoc::empty(&pro, chrono::Utc::now());
    pro_doc.state.compliance = "non_compliant".into();
    pro_doc.agent = Some(regencylib::model::AgentReport {
        agent: "regops".into(),
        agent_version: "0.17.0".into(),
        at: chrono::Utc::now(),
        labels: BTreeMap::from([("role".to_string(), role.clone())]),
        repo: format!("https://git.example/{pro}.git"),
        branch: "main".into(),
        path: "state.yaml".into(),
        revision: "old".into(),
        desired_state: Some(serde_json::json!({"Attributes": [{
            "Name": "motd", "Become": "None",
            "Detail": {"Debug": {"Msg": "hello"}}
        }]})),
        engine: regent_sdk::engine::EngineKind::Embedded,
    });
    couch
        .put(DB_STATE, &Stored::new(host_doc_id(&pro), pro_doc))
        .await
        .unwrap();
    couch
        .put(
            DB_STATE,
            &Stored::new(
                regencylib::model::source_head_doc_id(&source),
                regencylib::model::SourceHeadDoc {
                    source_id: source.clone(),
                    repo: format!("git@git.example:{pro}"),
                    branch: "main".into(),
                    revision: "new".into(),
                    at: chrono::Utc::now(),
                },
            ),
        )
        .await
        .unwrap();
    let mut host_doc = HostDoc::empty(&host, chrono::Utc::now());
    host_doc.state.compliance = "non_compliant".into();
    let rev = couch
        .put(DB_STATE, &Stored::new(host_doc_id(&host), host_doc.clone()))
        .await
        .unwrap();

    // commands published by api
    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    topology::declare_exchanges(&channel).await.unwrap();
    topology::declare_live_stream(&channel, &Default::default())
        .await
        .unwrap();
    topology::declare_auth_stream(&channel, &Default::default())
        .await
        .unwrap();
    let queue = unique("test.api.");
    // D37: audit entries apart from the commands checked one by one
    let audit_queue = unique("test.api.audit.");
    // D60: session records, apart too
    let session_queue = unique("test.api.sessions.");
    for (name, keys) in [
        (
            &queue,
            &[
                "run",
                "source.*",
                "schedule.*",
                "settings.*",
                "host.*",
                "catalog.*",
                "user.upsert",
                "user.delete",
                "user.credentials",
                "user.profile",
                "user.mfa",
                "user.token_used",
                "user.token_add",
                "user.token_revoke",
                "policy.*",
                "config.*",
                "approval.*",
                "hook.called",
            ][..],
        ),
        (&audit_queue, &["audit.*"][..]),
        (
            &session_queue,
            &["user.session", "user.session_used", "user.session_revoke"][..],
        ),
    ] {
        channel
            .queue_declare(
                name.as_str().into(),
                QueueDeclareOptions {
                    exclusive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        for key in keys {
            channel
                .queue_bind(
                    name.as_str().into(),
                    EX_COMMANDS.into(),
                    (*key).into(),
                    QueueBindOptions::default(),
                    FieldTable::default(),
                )
                .await
                .unwrap();
        }
    }
    let mut commands = channel
        .basic_consume(
            queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let mut audits = channel
        .basic_consume(
            audit_queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();

    let dir = std::env::temp_dir().join(unique("api-test-"));
    std::fs::create_dir_all(&dir).unwrap();
    let key_path = dir.join("session.key");
    std::fs::write(&key_path, "0123456789abcdef0123456789abcdef-test").unwrap();
    let admin_password = dir.join("admin.password");
    std::fs::write(&admin_password, "bootstrap-password-123\n").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let health_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let admin = unique("admin");
    let config = format!(
        r#"
[api]
listen = "127.0.0.1:{port}"
session_key = {{ SecRef = "{key}" }}
mfa_seal_key = {{ SecRef = "{key}" }}
bootstrap_admin = "{admin}"
bootstrap_password = {{ SecRef = "{admin_password}" }}
[rabbitmq]
url = "{amqp}"
stream_port = {stream_port}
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
"#,
        key = key_path.display(),
        admin_password = admin_password.display(),
        amqp = infra.rabbitmq.url,
        stream_port = infra.rabbitmq.stream_port,
        couch = infra.couchdb.url,
        rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
        cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
    );
    let config_path = dir.join("api.toml");
    std::fs::write(&config_path, config).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-api"))
        .args(["--config", config_path.to_str().unwrap()])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let mut client: Option<RegencyClient<Channel>> = None;
    for _ in 0..100 {
        if let Ok(c) = RegencyClient::connect(format!("http://127.0.0.1:{port}")).await {
            client = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut client = client.expect("api up");
    for _ in 0..100 {
        if reqwest::get(format!("http://127.0.0.1:{health_port}/readyz"))
            .await
            .unwrap()
            .status()
            .is_success()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // bootstrap admin creation (D12)
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .expect("bootstrap")
        .unwrap()
        .unwrap();
    delivery.ack(BasicAckOptions::default()).await.unwrap();
    match Command::from_bytes(&delivery.data).unwrap().body {
        CommandBody::UserUpsert(user) => {
            assert_eq!(user.name, admin);
            assert!(user.bootstrap);
            assert!(user.password_hash.unwrap().starts_with("$argon2id$"));
        }
        other => panic!("unexpected {other:?}"),
    }

    // login
    let mut login = api::LoginRequest::new();
    login.set_username(alice.as_str());
    login.set_password("wrong");
    assert_eq!(
        client.login(login.clone()).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    login.set_password("alice-password-123");
    let token = client
        .login(login)
        .await
        .unwrap()
        .into_inner()
        .token()
        .to_string();
    let me = client
        .who_am_i(authed(api::WhoAmIRequest::new(), &token))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(me.principal().to_string(), format!("User::\"{alice}\""));

    // D23 ad hoc builder: the SDK's attribute schema, and YAML <-> JSON
    let schema = client
        .get_attribute_schema(authed(api::GetAttributeSchemaRequest::new(), &token))
        .await
        .unwrap()
        .into_inner();
    let schema: serde_json::Value =
        serde_json::from_str(&schema.schema_json().to_string()).unwrap();
    assert!(schema["properties"]["Detail"].is_object(), "{schema}");
    assert!(schema["$defs"]["LineInFileDesiredState"].is_object());
    let mut convert = api::ConvertAttributesRequest::new();
    convert.set_yaml(
        "Name: motd\nBecome: !None\nDetail: !LineInFile\n  FilePath: /etc/motd\n  State: !Present\n    Create: true\n  Line: !Raw hello\n",
    );
    let converted = client
        .convert_attributes(authed(convert, &token))
        .await
        .unwrap()
        .into_inner();
    assert!(
        converted.error().to_string().is_empty(),
        "{}",
        converted.error()
    );
    let json: serde_json::Value = serde_json::from_str(&converted.json().to_string()).unwrap();
    assert_eq!(json[0]["Detail"]["LineInFile"]["FilePath"], "/etc/motd");
    let mut back = api::ConvertAttributesRequest::new();
    back.set_json(converted.json().to_string().as_str());
    let yaml = client
        .convert_attributes(authed(back, &token))
        .await
        .unwrap()
        .into_inner();
    assert!(yaml.yaml().to_string().contains("!LineInFile"));
    // D27: the final state of a stack being edited
    let mut compose = api::ComposeStatesRequest::new();
    compose
        .desired_states_mut()
        .push(format!("{source}/base").as_str());
    let composed = client
        .compose_states(authed(compose, &token))
        .await
        .unwrap()
        .into_inner();
    assert!(
        composed.error().to_string().is_empty(),
        "{}",
        composed.error()
    );
    assert!(composed.state_json().to_string().contains("Attributes"));
    let mut unknown = api::ComposeStatesRequest::new();
    unknown
        .desired_states_mut()
        .push(format!("{source}/nope").as_str());
    let refused = client
        .compose_states(authed(unknown, &token))
        .await
        .unwrap()
        .into_inner();
    assert!(
        refused
            .error()
            .to_string()
            .contains("unknown desired state")
    );
    assert_eq!(
        client
            .who_am_i(Request::new(api::WhoAmIRequest::new()))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Unauthenticated
    );

    // D28: the agent-based host, in its assignment, behind its repository
    let mut watch = api::WatchHostsRequest::new();
    let mut selector = api::HostSelector::new();
    selector
        .assignments_mut()
        .push(format!("{source}/pro").as_str());
    watch.set_selector(selector);
    let mut stream = client
        .watch_hosts(authed(watch, &token))
        .await
        .unwrap()
        .into_inner();
    let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let summary = event.upsert();
    assert_eq!(summary.host_id().to_string(), pro);
    assert_eq!(summary.agent().to_string(), "regops");
    assert_eq!(
        summary
            .assignments()
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>(),
        [format!("{source}/zearly"), format!("{source}/pro")]
    );
    assert_eq!(summary.repo_status().to_string(), "behind");
    assert_eq!(summary.repo_head().to_string(), "new");
    assert!(
        summary.state_drift().to_string().contains("motd"),
        "{}",
        summary.state_drift()
    );
    assert_eq!(
        summary.labels().get("role").map(|v| v.to_string()),
        Some(role.clone())
    );
    drop(stream);

    // D29: same priority and name as an existing assignment: refused
    let ambiguous = CatalogItem {
        body: CatalogBody::Assignment(AssignmentDef {
            source_id: unique("other"),
            name: "pro".into(),
            selector: role_selector.clone(),
            priority: 5,
            desired_states: vec![format!("{source}/base")],
            exclude: Vec::new(),
        }),
        revision: "1".into(),
    };
    let mut upsert = api::UpsertCatalogItemRequest::new();
    upsert.set_command_id(unique("cmd").as_str());
    upsert.set_item_json(serde_json::to_string(&ambiguous).unwrap().as_str());
    let refused = client
        .upsert_catalog_item(authed(upsert, &token))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
    assert!(
        refused.message().contains("ambiguous"),
        "{}",
        refused.message()
    );
    // and by a label selector
    let mut watch = api::WatchHostsRequest::new();
    let mut selector = api::HostSelector::new();
    selector.set_selector(format!("{{role=\"{role}\", host=~\"pro.*\"}}").as_str());
    watch.set_selector(selector);
    let mut stream = client
        .watch_hosts(authed(watch, &token))
        .await
        .unwrap()
        .into_inner();
    let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event.upsert().host_id().to_string(), pro);
    drop(stream);

    // live view: snapshot then update
    let mut watch = api::WatchHostsRequest::new();
    let mut selector = api::HostSelector::new();
    selector.labels_mut().insert("env", env.as_str());
    watch.set_selector(selector);
    let mut stream = client
        .watch_hosts(authed(watch, &token))
        .await
        .unwrap()
        .into_inner();
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if event.has_snapshot_done() {
            break;
        }
        seen.push(event.upsert().host_id().to_string());
    }
    assert_eq!(seen, std::slice::from_ref(&host));
    host_doc.state.compliance = "compliant".into();
    let mut updated = Stored::new(host_doc_id(&host), host_doc);
    updated.rev = Some(rev);
    couch.put(DB_STATE, &updated).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event.upsert().compliance().to_string(), "compliant");
    assert_eq!(
        event
            .upsert()
            .assignments()
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>(),
        [format!("{source}/base")]
    );
    assert!(!event.upsert().effective_revision().is_empty());
    assert_eq!(
        event.upsert().labels().get("env").map(|v| v.to_string()),
        Some(env.clone())
    );

    // D24: live view of a host's jobs, from regency.live
    let mut watch = api::WatchLiveRequest::new();
    watch.set_host_id(host.as_str());
    let mut live = client
        .watch_live(authed(watch, &token))
        .await
        .unwrap()
        .into_inner();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), live.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if event.has_snapshot_done() {
            break;
        }
    }
    let job_id = unique("run:live:");
    let update = |seq: u64, line: &str| regent_sdk::hosts::live::LiveUpdate {
        run_id: job_id.clone(),
        host_id: host.clone(),
        mode: regent_sdk::task::Mode::Apply,
        seq,
        at: chrono::Utc::now(),
        event: regent_sdk::hosts::live::LiveEvent::Output {
            exec_id: 1,
            stream: regent_sdk::hosts::live::OutputStream::Stdout,
            line: line.to_string(),
        },
    };
    let link = regencylib::live::LiveLink::spawn(
        infra.rabbitmq.clone(),
        infra.secrets.clone(),
        tokio_util::sync::CancellationToken::new(),
    );
    let mut batch = regent_sdk::proto::ReportLiveRequest::new();
    batch.updates_mut().push(update(1, "hello live").to_proto());
    use protobuf::Serialize as _;
    link.send(batch.serialize().unwrap());
    let entry = loop {
        let event = tokio::time::timeout(Duration::from_secs(20), live.next())
            .await
            .expect("live entry")
            .unwrap()
            .unwrap();
        if event.has_entry() {
            break event.entry().to_owned();
        }
    };
    assert_eq!(entry.job_id().to_string(), job_id);
    assert_eq!(
        (entry.kind().to_string(), entry.text().to_string()),
        ("output".to_string(), "hello live".to_string())
    );
    drop(live);

    // D24: the log kept with a finished job's report, cropped
    let now = chrono::Utc::now();
    let month = month_of(now);
    regencylib::databases::ensure(&couch, &outcomes_db(&month))
        .await
        .unwrap();
    let result = regent_sdk::task::RegentTaskReport::from(
        job_id.clone(),
        host.clone(),
        regent_sdk::task::Mode::Apply,
        now,
        now,
        Ok(regent_sdk::state::compliance::ManagedHostStatus::compliant()),
    );
    let mut run_log =
        regent_sdk::hosts::live::RunLog::new(3 * update(1, "a line").approx_size() as u64);
    for seq in 1..=5 {
        run_log.push(update(seq, "a line"));
    }
    let mut doc = ReportDoc::from_result(&result, now, "c-live", "runner/test");
    doc.run_log = Some(RunLogSummary::of(&run_log));
    let log_bytes = run_log.to_proto_bytes().unwrap();
    couch
        .create_with_attachments(
            &outcomes_db(&month),
            &Stored::new(report_doc_id(&job_id), doc),
            &[(RUN_LOG_ATTACHMENT, "application/x-protobuf", &log_bytes)],
        )
        .await
        .unwrap();
    let mut request = api::GetRunLogRequest::new();
    request.set_job_id(job_id.as_str());
    request.set_month(month.as_str());
    let log = client
        .get_run_log(authed(request, &token))
        .await
        .unwrap()
        .into_inner();
    assert!(log.found());
    assert_eq!(log.entries().len(), 3);
    assert_eq!(
        (log.info().omitted_updates(), log.info().updates()),
        (2, 3),
        "the UI warns about a cropped log"
    );

    // D49: a day's failures, each with the check to blame
    let trended = unique("ui/trended");
    let history = regencylib::evidence::compliance_db(&month);
    regencylib::databases::ensure(&couch, &history)
        .await
        .unwrap();
    for (failing_job, host_id, compliance) in [
        ("j-bad", host.as_str(), "non_compliant"),
        ("j-good", "another-host", "compliant"),
    ] {
        let day = regencylib::evidence::ComplianceDay::new(
            host_id,
            &trended,
            None,
            regencylib::evidence::Check {
                job_id: failing_job.into(),
                at: now,
                mode: regent_sdk::task::Mode::Assess,
                compliance: compliance.into(),
                items: 1,
            },
        );
        couch
            .put(&history, &Stored::new(day.doc_id(), day))
            .await
            .unwrap();
    }
    let trend = |failing_on: &str| {
        let mut request = api::GetComplianceHistoryRequest::new();
        request.set_assignment(trended.as_str());
        request.set_failing_on(failing_on);
        request
    };
    let today = regencylib::evidence::day_of(now);
    let answer = client
        .get_compliance_history(authed(trend(&today), &token))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(answer.failing_total(), 1);
    let failure = answer.failing().get(0).unwrap();
    assert_eq!(
        (failure.job_id().to_string(), failure.host_id().to_string()),
        ("j-bad".to_string(), host.clone())
    );
    let answer = client
        .get_compliance_history(authed(trend(""), &token))
        .await
        .unwrap()
        .into_inner();
    assert!(answer.failing().is_empty(), "only when asked");
    let refused = client
        .get_compliance_history(authed(trend("2001-01-01"), &token))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::InvalidArgument);

    // commands: operators may assess, not apply, nor change settings
    let run = |job: api::Mode| {
        let mut run = api::RunNowRequest::new();
        run.set_command_id(unique("c"));
        let mut selector = api::HostSelector::new();
        selector.hosts_mut().push(host.as_str());
        run.set_selector(selector);
        run.set_mode(job);
        run
    };
    let assess = run(api::Mode::Assess);
    let command_id = assess.command_id().to_string();
    client.run_now(authed(assess, &token)).await.unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let command = Command::from_bytes(&delivery.data).unwrap();
    assert_eq!(command.command_id, command_id);
    assert_eq!(command.issued_by, format!("User::\"{alice}\""));
    assert!(matches!(command.body, CommandBody::Run(_)));
    assert_eq!(command.ticket, None);
    // D44: a change reference given as metadata goes with the command
    let mut with_ticket = authed(run(api::Mode::Assess), &token);
    with_ticket
        .metadata_mut()
        .insert("regency-ticket", " CHG-42 ".parse().unwrap());
    client.run_now(with_ticket).await.unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let command = Command::from_bytes(&delivery.data).unwrap();
    assert_eq!(command.ticket.as_deref(), Some("CHG-42"));
    assert_eq!(
        client
            .run_now(authed(run(api::Mode::Apply), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    // D47: with `apply.request`, an Apply becomes an approval request
    couch
        .put(
            DB_POLICIES,
            &Stored::new(
                policy_doc_id(&format!("{alice}-request")),
                PolicyDoc {
                    policy_id: format!("{alice}-request"),
                    text: format!(
                        r#"permit(principal == User::"{alice}", action == Action::"apply.request", resource);"#
                    ),
                    description: String::new(),
                    source: None,
                },
            ),
        )
        .await
        .unwrap();
    let mut requested = None;
    for _ in 0..50 {
        match client.run_now(authed(run(api::Mode::Apply), &token)).await {
            Ok(accepted) => {
                requested = Some(accepted.into_inner());
                break;
            }
            Err(status) => assert_eq!(status.code(), tonic::Code::PermissionDenied),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let requested = requested.expect("the policy reached api");
    assert!(requested.pending_approval());
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let command = Command::from_bytes(&delivery.data).unwrap();
    assert_eq!(command.command_id, requested.command_id().to_string());
    assert!(matches!(command.body, CommandBody::ApprovalRequest(_)));

    // D45: an Apply on a paused host needs the caller's confirmation
    couch
        .put(
            DB_ORDERS,
            &Stored::new(
                pause_doc_id(&host),
                HostPause {
                    kind: HostPause::KIND.to_string(),
                    host_id: host.clone(),
                    reason: "emergency fix".to_string(),
                    by: "User::\"admin\"".to_string(),
                    since: chrono::Utc::now(),
                    until: None,
                },
            ),
        )
        .await
        .unwrap();
    let mut refused = None;
    for _ in 0..50 {
        match client.run_now(authed(run(api::Mode::Apply), &token)).await {
            Err(status) if status.code() == tonic::Code::FailedPrecondition => {
                refused = Some(status);
                break;
            }
            Ok(_) => {
                commands.next().await;
            }
            Err(status) => panic!("{status:?}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let refused = refused.expect("the pause reached api");
    assert!(
        refused.message().starts_with("host paused: ")
            && refused.message().contains("emergency fix"),
        "{refused:?}"
    );
    let pauses = client
        .list_pauses(authed(api::ListPausesRequest::new(), &token))
        .await
        .unwrap()
        .into_inner();
    assert!(
        pauses
            .pauses()
            .iter()
            .any(|p| p.host_id().to_string() == host)
    );
    let mut confirmed = run(api::Mode::Apply);
    confirmed.set_confirm_paused(true);
    client.run_now(authed(confirmed, &token)).await.unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match Command::from_bytes(&delivery.data).unwrap().body {
        CommandBody::ApprovalRequest(approval) => assert!(approval.run.ignore_pause),
        other => panic!("{other:?}"),
    }
    // an Assess is never paused
    client
        .run_now(authed(run(api::Mode::Assess), &token))
        .await
        .unwrap();
    commands.next().await;

    let mut settings = api::SetSettingsRequest::new();
    settings.set_command_id("c-settings");
    settings.set_key("retention_months");
    settings.set_value_json("6");
    assert_eq!(
        client
            .set_settings(authed(settings, &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );

    // D36: the caller's own profile, preferences and password
    let profile = client
        .get_profile(authed(api::GetProfileRequest::new(), &token))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(profile.name().to_string(), alice);
    assert_eq!(profile.authenticated_by().to_string(), "session");
    assert!(profile.local_account() && profile.password_change());
    assert!(profile.preferences().theme().to_string().is_empty());
    let set = |theme: &str| {
        let mut request = api::SetPreferencesRequest::new();
        request.set_command_id(unique("c"));
        let mut preferences = api::Preferences::new();
        preferences.set_theme(theme);
        preferences.set_start_page("hosts");
        request.set_preferences(preferences);
        request
    };
    assert_eq!(
        client
            .set_preferences(authed(set("pink"), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    client
        .set_preferences(authed(set("dark"), &token))
        .await
        .unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let principal = format!("User::\"{alice}\"");
    let written = match Command::from_bytes(&delivery.data).unwrap().body {
        CommandBody::UserProfile(profile) => profile,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(written.principal, principal);
    assert_eq!(written.preferences.theme, "dark");
    couch
        .put(DB_USERS, &Stored::new(profile_doc_id(&principal), written))
        .await
        .unwrap();
    let mut seen = String::new();
    for _ in 0..50 {
        seen = client
            .get_profile(authed(api::GetProfileRequest::new(), &token))
            .await
            .unwrap()
            .into_inner()
            .preferences()
            .start_page()
            .to_string();
        if seen == "hosts" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(seen, "hosts");
    // sessions_after has a one-second resolution
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let change = |current: &str, new: &str| {
        let mut request = api::ChangePasswordRequest::new();
        request.set_command_id(unique("c"));
        request.set_current_password(current);
        request.set_new_password(new);
        request
    };
    assert_eq!(
        client
            .change_password(authed(change("wrong", "alice-password-456"), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        client
            .change_password(authed(change("alice-password-123", "short"), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let new_token = client
        .change_password(authed(
            change("alice-password-123", "alice-password-456"),
            &token,
        ))
        .await
        .unwrap()
        .into_inner()
        .token()
        .to_string();
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let (hash, after) = match Command::from_bytes(&delivery.data).unwrap().body {
        CommandBody::UserCredentials {
            name,
            password_hash,
            sessions_after,
        } => {
            assert_eq!(name, alice);
            (password_hash.expect("new hash"), sessions_after)
        }
        other => panic!("unexpected {other:?}"),
    };
    let mut account = couch
        .get::<UserDoc>(DB_USERS, &user_doc_id(&alice))
        .await
        .unwrap()
        .unwrap();
    account.doc.password_hash = Some(hash);
    account.doc.sessions_after = Some(after);
    couch.put(DB_USERS, &account).await.unwrap();
    let mut old_refused = false;
    for _ in 0..50 {
        if client
            .who_am_i(authed(api::WhoAmIRequest::new(), &token))
            .await
            .is_err_and(|e| e.code() == tonic::Code::Unauthenticated)
        {
            old_refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(old_refused, "sessions before the change end");
    let token = new_token;
    client
        .who_am_i(authed(api::WhoAmIRequest::new(), &token))
        .await
        .unwrap();
    let mut login = api::LoginRequest::new();
    login.set_username(alice.as_str());
    login.set_password("alice-password-456");
    client.login(login.clone()).await.unwrap();

    // D37: a second factor, asked for at the next login
    let enrollment = client
        .begin_mfa_enrollment(authed(api::BeginMfaEnrollmentRequest::new(), &token))
        .await
        .unwrap()
        .into_inner();
    assert!(
        enrollment
            .otpauth_uri()
            .to_string()
            .starts_with("otpauth://totp/regency%3A")
    );
    let secret = data_encoding::BASE32_NOPAD
        .decode(enrollment.secret().to_string().as_bytes())
        .unwrap();
    let confirm = |code: String, password: &str| {
        let mut request = api::ConfirmMfaEnrollmentRequest::new();
        request.set_command_id(unique("c"));
        request.set_enrollment(enrollment.enrollment().to_string());
        request.set_code(code);
        request.set_current_password(password);
        request
    };
    let step = chrono::Utc::now().timestamp() / 30;
    assert_eq!(
        client
            .confirm_mfa_enrollment(authed(confirm(totp(&secret, step), "wrong"), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        client
            .confirm_mfa_enrollment(authed(
                confirm(totp(&secret, step + 5), "alice-password-456"),
                &token
            ))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let codes = client
        .confirm_mfa_enrollment(authed(
            confirm(totp(&secret, step), "alice-password-456"),
            &token,
        ))
        .await
        .unwrap()
        .into_inner()
        .codes()
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>();
    assert_eq!(codes.len(), 10);
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let factor = match Command::from_bytes(&delivery.data).unwrap().body {
        CommandBody::UserMfa {
            name,
            change: MfaChange::Enable(factor),
        } => {
            assert_eq!(name, alice);
            factor
        }
        other => panic!("unexpected {other:?}"),
    };
    assert!(factor.totp_secret.starts_with("v2:"), "stored sealed");
    assert_eq!(factor.recovery_codes.len(), 10);
    let mut account = couch
        .get::<UserDoc>(DB_USERS, &user_doc_id(&alice))
        .await
        .unwrap()
        .unwrap();
    account.doc.mfa = Some(factor);
    couch.put(DB_USERS, &account).await.unwrap();
    let mut ticket = String::new();
    for _ in 0..50 {
        let answer = client.login(login.clone()).await.unwrap().into_inner();
        if answer.mfa_required() {
            assert!(answer.token().to_string().is_empty());
            ticket = answer.mfa_ticket().to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!ticket.is_empty(), "the login asks for the second factor");
    let second = |code: &str| {
        let mut request = api::LoginMfaRequest::new();
        request.set_ticket(ticket.as_str());
        request.set_code(code);
        request
    };
    assert_eq!(
        client.login_mfa(second("000000")).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    // the enrollment's step is spent: the next one signs in
    client
        .login_mfa(second(&totp(&secret, step + 1)))
        .await
        .unwrap();
    let by_recovery = client
        .login_mfa(second(&codes[0].to_uppercase()))
        .await
        .unwrap()
        .into_inner();
    assert!(!by_recovery.token().to_string().is_empty());
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        Command::from_bytes(&delivery.data).unwrap().body,
        CommandBody::UserMfa {
            name: _,
            change: MfaChange::UseRecoveryCode { code_hash: _ },
        }
    ));

    // D37: what was audited meanwhile
    let mut seen = Vec::new();
    while let Ok(Some(Ok(delivery))) =
        tokio::time::timeout(Duration::from_secs(2), audits.next()).await
    {
        if let CommandBody::AuditRecord(event) = Command::from_bytes(&delivery.data).unwrap().body {
            seen.push((event.action, event.outcome, event.principal));
        }
    }
    let principal = format!("User::\"{alice}\"");
    for (action, outcome) in [
        ("login", AuditOutcome::Denied),
        ("login", AuditOutcome::Ok),
        ("run", AuditOutcome::Ok),
        ("apply.request", AuditOutcome::Denied),
        ("user.mfa", AuditOutcome::Denied),
        ("user.mfa", AuditOutcome::Ok),
        ("login.mfa", AuditOutcome::Denied),
        ("login.mfa", AuditOutcome::Ok),
    ] {
        assert!(
            seen.iter()
                .any(|(a, o, p)| a == action && *o == outcome && *p == principal),
            "{action} {outcome:?} in {seen:?}"
        );
    }
    // the log is the admins': alice (an operator) cannot read it
    assert_eq!(
        client
            .list_audit_events(authed(api::ListAuditEventsRequest::new(), &token))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );

    // D39: a password set by an admin is changed first; lockout; token scopes
    let bob = unique("bob");
    let now = chrono::Utc::now().timestamp();
    let token_hash = |token_id: &str, secret: &str, expires_at, scope| TokenHash {
        token_id: token_id.to_string(),
        hash: regencylib::passwords::hash(secret).unwrap(),
        name: "ci".to_string(),
        created_at: Some(now - 100),
        expires_at,
        scope,
        last_used: None,
    };
    couch
        .put(
            DB_USERS,
            &Stored::new(
                user_doc_id(&bob),
                UserDoc {
                    name: bob.clone(),
                    account: AccountKind::User,
                    password_hash: Some(regencylib::passwords::hash("bob-password-123").unwrap()),
                    tokens: vec![
                        token_hash(
                            "ro",
                            "read-only-secret",
                            None,
                            regencylib::identity::TokenScope::Read,
                        ),
                        token_hash(
                            "old",
                            "expired-secret",
                            Some(now - 10),
                            regencylib::identity::TokenScope::Full,
                        ),
                    ],
                    groups: BTreeSet::from(["operators".to_string()]),
                    disabled: false,
                    bootstrap: false,
                    sessions_after: None,
                    mfa: None,
                    password_changed_at: Some(now),
                    password_history: Vec::new(),
                    must_change_password: true,
                    kind: None,
                    scim: None,
                },
            ),
        )
        .await
        .unwrap();
    let mut login = api::LoginRequest::new();
    login.set_username(bob.as_str());
    login.set_password("bob-password-123");
    let mut signed_in = None;
    for _ in 0..50 {
        if let Ok(response) = client.login(login.clone()).await {
            signed_in = Some(response.into_inner());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let signed_in = signed_in.expect("bob signs in");
    assert_eq!(signed_in.pending_step().to_string(), "change_password");
    let bob_session = signed_in.token().to_string();
    let refused = client
        .get_settings(authed(api::GetSettingsRequest::new(), &bob_session))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::PermissionDenied);
    assert!(refused.message().contains("pending step"), "{refused:?}");
    let profile = client
        .get_profile(authed(api::GetProfileRequest::new(), &bob_session))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(profile.pending_step().to_string(), "change_password");
    let me = client
        .who_am_i(authed(api::WhoAmIRequest::new(), &bob_session))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(me.pending_step().to_string(), "change_password");

    let read_only = format!("rgt_{bob}.ro.read-only-secret");
    client
        .who_am_i(authed(api::WhoAmIRequest::new(), &read_only))
        .await
        .unwrap();
    let mut request = api::SetPreferencesRequest::new();
    request.set_command_id(unique("c"));
    request.set_preferences(api::Preferences::new());
    assert_eq!(
        client
            .set_preferences(authed(request, &read_only))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        client
            .who_am_i(authed(
                api::WhoAmIRequest::new(),
                &format!("rgt_{bob}.old.expired-secret")
            ))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Unauthenticated
    );

    let mut wrong = api::LoginRequest::new();
    wrong.set_username(bob.as_str());
    wrong.set_password("not-bob-password");
    for _ in 0..regencylib::identity::DEFAULT_LOCKOUT_FAILURES {
        assert_eq!(
            client.login(wrong.clone()).await.unwrap_err().code(),
            tonic::Code::Unauthenticated
        );
    }
    assert_eq!(
        client.login(login.clone()).await.unwrap_err().code(),
        tonic::Code::ResourceExhausted,
        "locked even with the right password"
    );

    // D60: a web session in an HttpOnly cookie, its CSRF header, the
    // session list, ending a session, signing out
    let carol = unique("carol");
    couch
        .put(
            DB_USERS,
            &Stored::new(
                user_doc_id(&carol),
                UserDoc {
                    name: carol.clone(),
                    account: AccountKind::User,
                    password_hash: Some(regencylib::passwords::hash("carol-password-123").unwrap()),
                    tokens: vec![],
                    groups: BTreeSet::from(["operators".to_string()]),
                    disabled: false,
                    bootstrap: false,
                    sessions_after: None,
                    mfa: None,
                    password_changed_at: None,
                    password_history: Vec::new(),
                    must_change_password: false,
                    kind: None,
                    scim: None,
                },
            ),
        )
        .await
        .unwrap();
    let mut login = api::LoginRequest::new();
    login.set_username(carol.as_str());
    login.set_password("carol-password-123");
    let mut answered = None;
    for _ in 0..50 {
        let mut request = tonic::Request::new(login.clone());
        request
            .metadata_mut()
            .insert("regency-session-cookie", "1".parse().unwrap());
        request
            .metadata_mut()
            .insert("user-agent", "test-browser/1.0".parse().unwrap());
        if let Ok(response) = client.login(request).await {
            answered = Some(response);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let answered = answered.expect("carol signs in");
    let set_cookie = answered
        .metadata()
        .get("set-cookie")
        .expect("a session cookie")
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let answered = answered.into_inner();
    assert!(
        answered.token().to_string().is_empty(),
        "no token for scripts to read"
    );
    let csrf = answered.csrf().to_string();
    assert!(!csrf.is_empty());
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let with_cookie = |csrf: Option<&str>| {
        let mut request = tonic::Request::new(api::WhoAmIRequest::new());
        request
            .metadata_mut()
            .insert("cookie", cookie.parse().unwrap());
        if let Some(csrf) = csrf {
            request
                .metadata_mut()
                .insert("x-regency-csrf", csrf.parse().unwrap());
        }
        request
    };
    assert_eq!(
        client.who_am_i(with_cookie(None)).await.unwrap_err().code(),
        tonic::Code::Unauthenticated,
        "a cookie without its CSRF header is refused"
    );
    assert_eq!(
        client
            .who_am_i(with_cookie(Some("not-the-value")))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Unauthenticated
    );
    let me = client
        .who_am_i(with_cookie(Some(&csrf)))
        .await
        .unwrap()
        .into_inner();
    assert!(me.principal().to_string().contains(&carol));

    let mut sessions = channel
        .basic_consume(
            session_queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let recorded = loop {
        let delivery = tokio::time::timeout(Duration::from_secs(10), sessions.next())
            .await
            .expect("session record")
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        if let CommandBody::UserSession(session) = Command::from_bytes(&delivery.data).unwrap().body
            && session.principal.contains(&carol)
        {
            break session;
        }
    };
    assert!(
        recorded.agent.starts_with("test-browser/1.0"),
        "{}",
        recorded.agent
    );
    // as recorder would write it
    let session_id = regencylib::model::session_doc_id(&recorded.principal, &recorded.id);
    couch
        .put(DB_USERS, &Stored::new(session_id.clone(), recorded.clone()))
        .await
        .unwrap();
    let mut listed = None;
    for _ in 0..50 {
        let mut request = tonic::Request::new(api::ListSessionsRequest::new());
        request
            .metadata_mut()
            .insert("cookie", cookie.parse().unwrap());
        request
            .metadata_mut()
            .insert("x-regency-csrf", csrf.parse().unwrap());
        let list = client.list_sessions(request).await.unwrap().into_inner();
        if !list.sessions().is_empty() {
            listed = Some(list);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let listed = listed.expect("the session is listed");
    assert_eq!(listed.sessions().len(), 1);
    assert!(listed.sessions().get(0).unwrap().current());

    let mut revoke = api::RevokeSessionRequest::new();
    revoke.set_command_id(unique("c"));
    revoke.set_session_id(recorded.id.as_str());
    let mut request = tonic::Request::new(revoke);
    request
        .metadata_mut()
        .insert("cookie", cookie.parse().unwrap());
    request
        .metadata_mut()
        .insert("x-regency-csrf", csrf.parse().unwrap());
    client.revoke_session(request).await.unwrap();
    let revoked = loop {
        let delivery = tokio::time::timeout(Duration::from_secs(10), sessions.next())
            .await
            .expect("session revocation")
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        if let CommandBody::UserSessionRevoke {
            principal: _,
            session_id,
        } = Command::from_bytes(&delivery.data).unwrap().body
        {
            break session_id;
        }
    };
    assert_eq!(revoked, recorded.id);
    let mut ended = recorded.clone();
    ended.revoked_at = Some(chrono::Utc::now().timestamp());
    let stored = couch
        .get::<regencylib::model::SessionDoc>(DB_USERS, &session_id)
        .await
        .unwrap()
        .unwrap();
    couch
        .put(
            DB_USERS,
            &Stored {
                rev: stored.rev,
                ..Stored::new(session_id.clone(), ended)
            },
        )
        .await
        .unwrap();
    let mut refused = false;
    for _ in 0..50 {
        if client.who_am_i(with_cookie(Some(&csrf))).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(refused, "an ended session is refused");
    let mut logout = tonic::Request::new(api::LogoutRequest::new());
    logout
        .metadata_mut()
        .insert("cookie", cookie.parse().unwrap());
    let cleared = client.logout(logout).await.unwrap();
    assert!(
        cleared
            .metadata()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );

    // WatchJobs on a busy fleet: the fleet's list keeps the newest jobs and
    // says it was cut; a host filter reads every job of its hosts
    let now = chrono::Utc::now();
    let job = |id: String, host_id: &str, created_at: chrono::DateTime<chrono::Utc>| JobDoc {
        kind: "job".into(),
        job_id: id,
        host_id: host_id.to_string(),
        mode: regent_sdk::task::Mode::Assess,
        origin: "busy-fleet".into(),
        created_at,
        state: regencylib::messages::JobState::Completed,
        states: BTreeMap::new(),
        report: None,
        result: None,
        details: BTreeMap::new(),
        repl: None,
        runbook: None,
        runbooks: Vec::new(),
        terminal_refused: false,
    };
    let mut docs: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
    let mut put = |doc: JobDoc| {
        let db = jobs_db(&month_offset(doc.created_at, 0));
        let mut value = serde_json::to_value(&doc).unwrap();
        value["_id"] = job_doc_id(&doc.job_id).into();
        docs.entry(db).or_default().push(value);
    };
    put(job(unique("old"), &host, now - chrono::Duration::hours(2)));
    for n in 0..5001 {
        put(job(
            format!("busy-{n}"),
            &format!("busy-{}", n % 20),
            now - chrono::Duration::minutes(60) + chrono::Duration::milliseconds(n),
        ));
    }
    for (db, docs) in docs {
        regencylib::databases::ensure(&couch, &db).await.unwrap();
        for chunk in docs.chunks(1000) {
            couch.bulk_docs(&db, chunk.to_vec()).await.unwrap();
        }
    }
    let snapshot = |filter: Option<api::HostSelector>| {
        let mut client = client.clone();
        let token = token.clone();
        async move {
            let mut request = api::WatchJobsRequest::new();
            if let Some(selector) = filter {
                request.set_hosts(selector);
            }
            let mut stream = client
                .watch_jobs(authed(request, &token))
                .await
                .unwrap()
                .into_inner();
            let (mut hosts, mut truncated) = (BTreeSet::new(), false);
            while let Some(event) = stream.next().await {
                let event = event.unwrap();
                if event.has_snapshot_done() {
                    break;
                }
                truncated |= event.has_snapshot_truncated();
                if event.has_upsert() {
                    hosts.insert(event.upsert().host_id().to_string());
                }
            }
            (hosts, truncated)
        }
    };
    let (hosts, truncated) = snapshot(None).await;
    assert!(truncated, "the fleet's list says it was cut");
    assert!(
        !hosts.contains(&host),
        "an older job falls out of the fleet's list"
    );
    let mut selector = api::HostSelector::new();
    selector.set_selector(format!("{{host=~\"(?i).*{}.*\"}}", host.to_uppercase()));
    let (hosts, truncated) = snapshot(Some(selector)).await;
    assert!(!truncated);
    assert_eq!(
        hosts,
        BTreeSet::from([host.clone()]),
        "a host filter finds it"
    );

    // D66: scripts linked to a Git source
    let dana = unique("dana");
    couch
        .put(
            DB_USERS,
            &Stored::new(
                user_doc_id(&dana),
                UserDoc {
                    name: dana.clone(),
                    account: AccountKind::User,
                    password_hash: Some(regencylib::passwords::hash("dana-password-123").unwrap()),
                    tokens: vec![regencylib::model::TokenHash {
                        token_id: "stored".to_string(),
                        hash: "unused".to_string(),
                        name: String::new(),
                        created_at: None,
                        expires_at: None,
                        scope: Default::default(),
                        last_used: None,
                    }],
                    groups: BTreeSet::from(["admins".to_string()]),
                    disabled: false,
                    bootstrap: false,
                    sessions_after: None,
                    mfa: None,
                    password_changed_at: None,
                    password_history: Vec::new(),
                    must_change_password: false,
                    kind: None,
                    scim: None,
                },
            ),
        )
        .await
        .unwrap();
    let mut login = api::LoginRequest::new();
    login.set_username(dana.as_str());
    login.set_password("dana-password-123");
    let mut signed_in = client.login(login.clone()).await;
    for _ in 0..8 {
        if signed_in.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        signed_in = client.login(login.clone()).await;
    }
    let admin_token = signed_in
        .expect("an admin signs in")
        .into_inner()
        .token()
        .to_string();

    // tokens created back to back are added one by one: a whole account built
    // from the replica's view would drop the first
    let mut wanted = Vec::new();
    for name in ["ci-a", "ci-b"] {
        let mut create = api::CreateApiTokenRequest::new();
        create.set_command_id(unique("cmd").as_str());
        create.set_account(dana.as_str());
        create.set_name(name);
        let created = client
            .create_api_token(authed(create, &admin_token))
            .await
            .unwrap()
            .into_inner();
        wanted.push(format!("add {name} {}", created.token_id()));
    }
    let mut revoke = api::RevokeApiTokenRequest::new();
    revoke.set_command_id(unique("cmd").as_str());
    revoke.set_account(dana.as_str());
    revoke.set_token_id("stored");
    client
        .revoke_api_token(authed(revoke, &admin_token))
        .await
        .unwrap();
    wanted.push("revoke stored".to_string());
    let mut seen = Vec::new();
    while seen.len() < wanted.len() {
        let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
            .await
            .expect("the token commands")
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        match Command::from_bytes(&delivery.data).unwrap().body {
            CommandBody::UserTokenAdd { name, token } if name == dana => {
                seen.push(format!("add {} {}", token.name, token.token_id));
            }
            CommandBody::UserTokenRevoke { name, token_id } if name == dana => {
                seen.push(format!("revoke {token_id}"));
            }
            _ => {}
        }
    }
    assert_eq!(seen, wanted);

    let tools = unique("tools");
    let git_source: CatalogItem = serde_json::from_value(serde_json::json!({
        "type": "source", "revision": "1", "source_id": tools, "kind": "git",
        "repo": "https://git.example/tools.git",
    }))
    .unwrap();
    let linked = |from: &str| {
        CatalogItem {
        body: CatalogBody::Runbook(RunbookDef {
            source_id: source.clone(),
            runbook: regent_sdk::Runbook::from_yaml(&format!(
                "Name: linked-{tools}\nFrom: Host\nActions:\n  - Detail: !Script {{ Interpreter: Sh, Source: {from}, Entrypoint: a.sh }}\n"
            ))
            .unwrap(),
        }),
        revision: "1".into(),
    }
    };
    let files = regencylib::model::RunbookFiles {
        source_id: tools.clone(),
        runbook: format!("{source}/linked-{tools}"),
        scripts: vec![regencylib::model::LinkedScript {
            link: regencylib::model::ScriptLink {
                r#ref: None,
                entrypoint: "a.sh".to_string(),
                include: Vec::new(),
                exclude: Vec::new(),
            },
            commit: "c1".to_string(),
            files: BTreeMap::from([(
                "a.sh".to_string(),
                regent_sdk::runbook::ScriptFile::new(b"echo hi".to_vec(), true),
            )]),
            error: None,
        }],
    }
    .into_item();
    let mut ran = job(unique("run"), &host, chrono::Utc::now());
    ran.runbook = Some(format!("linked-{tools}"));
    ran.runbooks = vec![regencylib::runbooks::RunbookVersion {
        name: format!("linked-{tools}"),
        revision: "former".to_string(),
        scripts: Vec::new(),
    }];
    let month = regencylib::model::month_of(ran.created_at);
    couch
        .put(
            &regencylib::model::jobs_db(&month),
            &Stored::new(regencylib::model::job_doc_id(&ran.job_id), &ran),
        )
        .await
        .unwrap();
    for item in [&git_source, &linked(&tools), &files] {
        couch
            .put(DB_CATALOG, &Stored::new(item.doc_id(), item))
            .await
            .unwrap();
    }
    let upsert = |item: &CatalogItem| {
        let mut request = api::UpsertCatalogItemRequest::new();
        request.set_command_id(unique("cmd").as_str());
        request.set_item_json(serde_json::to_string(item).unwrap().as_str());
        authed(request, &admin_token)
    };
    let mut saved = client.upsert_catalog_item(upsert(&linked(&tools))).await;
    for _ in 0..50 {
        if saved.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        saved = client.upsert_catalog_item(upsert(&linked(&tools))).await;
    }
    saved.expect("a runbook linked to a Git source is saved");
    let mut describe = api::DescribeRunbookRequest::new();
    describe.set_source_id(source.as_str());
    describe.set_name(format!("linked-{tools}"));
    let mut described = client
        .describe_runbook(authed(describe.clone(), &admin_token))
        .await
        .unwrap()
        .into_inner();
    for _ in 0..50 {
        if described.has_current() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        described = client
            .describe_runbook(authed(describe.clone(), &admin_token))
            .await
            .unwrap()
            .into_inner();
    }
    assert_eq!(described.error().to_string(), "");
    let script = described.scripts().get(0).unwrap();
    assert_eq!(script.version().commit().to_string(), "c1");
    let file = script.files().get(0).unwrap();
    assert_eq!(file.text().to_string(), "echo hi");
    assert!(file.executable());
    assert_eq!(described.last_run().job_id().to_string(), ran.job_id);
    assert!(described.changed_since(), "another version ran last");
    for (item, code, why) in [
        (
            linked("nowhere"),
            tonic::Code::FailedPrecondition,
            "not a Git source",
        ),
        (files.clone(), tonic::Code::InvalidArgument, "D66"),
    ] {
        let refused = client.upsert_catalog_item(upsert(&item)).await.unwrap_err();
        assert_eq!(refused.code(), code, "{}", refused.message());
        assert!(refused.message().contains(why), "{}", refused.message());
    }
    for (doc_id, why) in [
        (git_source.doc_id(), "holds scripts of 1 runbook"),
        (files.doc_id(), "go with its runbook"),
    ] {
        let mut request = api::DeleteCatalogItemRequest::new();
        request.set_command_id(unique("cmd").as_str());
        request.set_doc_id(doc_id.as_str());
        let mut refused = client
            .delete_catalog_item(authed(request.clone(), &admin_token))
            .await;
        for _ in 0..50 {
            if !matches!(&refused, Err(status) if status.code() == tonic::Code::NotFound) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            refused = client
                .delete_catalog_item(authed(request.clone(), &admin_token))
                .await;
        }
        let refused = refused.unwrap_err();
        assert!(refused.message().contains(why), "{}", refused.message());
    }
    for (value, valid) in [("524288", true), ("0", false), ("1048577", false)] {
        let mut request = api::SetSettingsRequest::new();
        request.set_command_id(unique("cmd").as_str());
        request.set_key("runbook_files_max_bytes");
        request.set_value_json(value);
        let answer = client.set_settings(authed(request, &admin_token)).await;
        assert_eq!(answer.is_ok(), valid, "{value}");
    }

    // D65: an incoming webhook runs its runbook on the alerting host, once
    // per cooldown window
    let runbook_name = unique("purge");
    let runbook = CatalogItem {
        body: CatalogBody::Runbook(RunbookDef {
            source_id: source.clone(),
            runbook: regent_sdk::Runbook::from_yaml(&format!(
                "Name: {runbook_name}\nFrom: Host\nInputs:\n  Mount: {{ Type: String }}\nActions:\n  - Detail: !Command {{ Cmd: 'true' }}\n"
            ))
            .unwrap(),
        }),
        revision: "1".into(),
    };
    couch
        .put(DB_CATALOG, &Stored::new(runbook.doc_id(), runbook))
        .await
        .unwrap();
    let hooked = unique("hooked");
    let hooked_def = CatalogItem {
        body: CatalogBody::Hostdef(HostDef {
            source_id: source.clone(),
            host_id: hooked.clone(),
            builder: ManagedHostBuilder::new(&hooked, "10.0.0.2:22", None),
            labels: BTreeMap::from([("env".to_string(), env.clone())]),
            pool: None,
            engine: regent_sdk::engine::EngineKind::Embedded,
            groups: Vec::new(),
            collected_sources: Vec::new(),
            credential: None,
        }),
        revision: "1".into(),
    };
    couch
        .put(DB_CATALOG, &Stored::new(hooked_def.doc_id(), hooked_def))
        .await
        .unwrap();
    let hook_id = unique("disk");
    let hook_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let hook = regencylib::hooks::HookDef {
        hook_id: hook_id.clone(),
        runbook: runbook_name.clone(),
        inputs: BTreeMap::from([(
            "Mount".to_string(),
            regencylib::hooks::HookValue::Field("labels.mountpoint".into()),
        )]),
        format: regencylib::hooks::HookFormat::Alertmanager,
        host_from: regencylib::hooks::DEFAULT_HOST_FROM.into(),
        selector: regencylib::labels::LabelSelector::parse(&format!("{{env=\"{env}\"}}")).unwrap(),
        cooldown_sec: 3600,
        run_as: format!("User::{:?}", unique("hook-admin")),
        run_as_groups: vec!["admins".into()],
        enabled: true,
        description: String::new(),
        token_hash: hex::encode(<sha2::Sha256 as sha2::Digest>::digest(hook_token)),
        stats: Default::default(),
    };
    couch
        .put(
            DB_ORDERS,
            &Stored::new(regencylib::hooks::hook_doc_id(&hook_id), hook),
        )
        .await
        .unwrap();
    let post = |id: &str, token: &str| {
        let alerts = serde_json::json!({
            "status": "firing",
            "alerts": [
                { "status": "firing", "labels": { "instance": format!("{hooked}:9100"), "mountpoint": "/var" } },
                { "status": "firing", "labels": { "instance": "elsewhere:9100" } },
                { "status": "resolved", "labels": { "instance": format!("{hooked}:9100") } },
            ]
        });
        reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/hooks/v1/{id}"))
            .bearer_auth(token)
            .json(&alerts)
            .send()
    };
    assert_eq!(post(&hook_id, "wrong").await.unwrap().status(), 401);
    assert_eq!(post("nope", hook_token).await.unwrap().status(), 404);
    let mut answer = serde_json::Value::Null;
    for _ in 0..30 {
        let response = post(&hook_id, hook_token).await.unwrap();
        assert_eq!(response.status(), 202);
        answer = response.json().await.unwrap();
        if answer["accepted"] == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(answer["accepted"], 1, "{answer}");
    assert_eq!(answer["ignored"], 2, "an unknown host and a resolved alert");
    let (mut ran, mut called) = (None, None);
    while let Ok(Some(Ok(delivery))) =
        tokio::time::timeout(Duration::from_secs(10), commands.next()).await
    {
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let command = Command::from_bytes(&delivery.data).unwrap();
        if command.command_id.starts_with(&format!("hook.{hook_id}.")) {
            ran = Some(command);
        } else if let CommandBody::HookCalled {
            hook_id: id,
            at: _,
            accepted: 1,
            ignored,
            ignored_by,
        } = command.body
            && id == hook_id
        {
            called = Some((ignored, ignored_by));
        }
        if ran.is_some() && called.is_some() {
            break;
        }
    }
    let (ignored, ignored_by) = called.expect("the call's counts");
    assert_eq!(ignored, 2);
    let unknown = &ignored_by.0[&regencylib::hooks::IgnoreReason::UnknownHost];
    assert_eq!(
        (unknown.count, unknown.hosts.as_slice()),
        (1, ["elsewhere".to_string()].as_slice())
    );
    assert_eq!(
        ignored_by.0[&regencylib::hooks::IgnoreReason::Resolved].count,
        1
    );
    let ran = ran.expect("the hook's run");
    assert_eq!(
        ran.ticket.as_deref(),
        Some(format!("hook:{hook_id}").as_str())
    );
    match ran.body {
        CommandBody::Run(run) => {
            let call = run.runbook.unwrap();
            assert_eq!(call.name, runbook_name);
            assert_eq!(
                call.inputs["Mount"],
                regent_sdk::runbook::InputValue::Text("/var".into())
            );
            assert_eq!(run.selector.hosts, BTreeSet::from([hooked.clone()]));
            // D66: the run carries the definition it was accepted with
            assert_eq!(run.runbooks.len(), 1);
            assert_eq!(run.runbooks[0].name, runbook_name);
        }
        other => panic!("unexpected {other:?}"),
    }
    let again: serde_json::Value = post(&hook_id, hook_token)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        again["deduplicated"], 1,
        "the same window runs once: {again}"
    );

    // gRPC-Web over HTTP/1.1 (browsers, D14)
    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/regency.v1.Regency/WhoAmI"))
        .header("content-type", "application/grpc-web+proto")
        .header("x-grpc-web", "1")
        .header("authorization", format!("Bearer {token}"))
        .body(vec![0u8, 0, 0, 0, 0])
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.bytes().await.unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains(&alice),
        "grpc-web answer names the caller"
    );

    child.kill().await.unwrap();
}
