//! End-to-end: the agent gateway binary between a regops-like client and RabbitMQ.
//! `cargo test -p agent-gateway -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).

use std::time::Duration;

use futures::StreamExt;
use lapin::options::{BasicAckOptions, BasicConsumeOptions, QueueBindOptions, QueueDeclareOptions};
use lapin::types::FieldTable;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use regencylib::messages::{Command, CommandBody, decode_report};
use regencylib::testing::{infra, unique};
use regencylib::topology::{EX_COMMANDS, EX_OUTCOMES, declare_exchanges};
use regent_sdk::proto::grpc::reporting::reporting_client::ReportingClient;
use regent_sdk::proto::{ReportLiveRequest, ReportRunRequest};
use regent_sdk::state::compliance::ManagedHostStatus;
use regent_sdk::task::{Mode, RegentTaskReport};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

struct Pki {
    ca_pem: String,
    issuer: Issuer<'static, KeyPair>,
}

impl Pki {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "test CA");
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let cert = params.self_signed(&key).unwrap();
        let ca_pem = cert.pem();
        Self {
            issuer: Issuer::from_ca_cert_pem(&ca_pem, key).unwrap(),
            ca_pem,
        }
    }

    /// (cert PEM, key PEM) for `name`.
    fn issue(&self, name: &str) -> (String, String) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        (
            params.signed_by(&key, &self.issuer).unwrap().pem(),
            key.serialize_pem(),
        )
    }
}

fn self_signed(name: &str) -> (String, String) {
    let key = KeyPair::generate().unwrap();
    let params = CertificateParams::new(vec![name.to_string()]).unwrap();
    (params.self_signed(&key).unwrap().pem(), key.serialize_pem())
}

fn write(dir: &std::path::Path, name: &str, content: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path.to_str().unwrap().to_string()
}

fn report(host: &str) -> ReportRunRequest {
    let now = chrono::Utc::now();
    let result = RegentTaskReport::from(
        unique("pass-"),
        host.to_string(),
        Mode::Assess,
        now,
        now,
        Ok(ManagedHostStatus::compliant()),
    );
    let mut request = ReportRunRequest::new();
    request.set_report(result.to_proto());
    request
}

fn live_update(host: &str, run: &str, seq: u64) -> regent_sdk::hosts::live::LiveUpdate {
    regent_sdk::hosts::live::LiveUpdate {
        run_id: run.to_string(),
        host_id: host.to_string(),
        mode: Mode::Assess,
        seq,
        at: chrono::Utc::now(),
        event: regent_sdk::hosts::live::LiveEvent::Output {
            exec_id: 1,
            stream: regent_sdk::hosts::live::OutputStream::Stdout,
            line: format!("line {seq} of a rather verbose command output"),
        },
    }
}

fn live_batch(host: &str, run: &str, seqs: std::ops::RangeInclusive<u64>) -> ReportLiveRequest {
    let mut batch = ReportLiveRequest::new();
    for seq in seqs {
        batch
            .updates_mut()
            .push(live_update(host, run, seq).to_proto());
    }
    batch
}

async fn client(port: u16, ca_pem: &str, identity: (String, String)) -> ReportingClient<Channel> {
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca_pem))
        .domain_name("localhost")
        .identity(Identity::from_pem(identity.0, identity.1));
    for _ in 0..100 {
        if let Ok(channel) = Endpoint::from_shared(format!("https://127.0.0.1:{port}"))
            .unwrap()
            .tls_config(tls.clone())
            .unwrap()
            .connect()
            .await
        {
            return ReportingClient::new(channel);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("agent gateway did not come up");
}

#[tokio::test]
#[ignore = "needs docker"]
async fn outcomes_flow_through_the_endpoint() {
    let infra = infra().await;
    let dir = std::env::temp_dir().join(unique("agent-gateway-test-"));
    std::fs::create_dir_all(&dir).unwrap();
    let pki = Pki::new();
    let (server_cert, server_key) = pki.issue("localhost");
    let ca_path = write(&dir, "ca.pem", &pki.ca_pem);
    let cert_path = write(&dir, "server.pem", &server_cert);
    let key_path = write(&dir, "server.key", &server_key);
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
    let rabbit_password = infra
        .rabbitmq
        .password
        .as_ref()
        .unwrap()
        .sec_ref()
        .to_string();
    let couch_password = infra
        .couchdb
        .password
        .as_ref()
        .unwrap()
        .sec_ref()
        .to_string();
    let config = format!(
        r#"
[agent_gateway]
listen = "127.0.0.1:{port}"
cert = "{cert_path}"
key = {{ SecRef = "{key_path}" }}
external_ca_bundle = "{ca_path}"
[pinning]
enabled = true
trust_on_first_use = true
[rabbitmq]
url = "{amqp}"
stream_port = {stream_port}
username = "regency"
password = {{ SecRef = "{rabbit_password}" }}
[couchdb]
url = "{couch}"
username = "admin"
password = {{ SecRef = "{couch_password}" }}
[health]
listen = "127.0.0.1:{health_port}"
[log]
format = "text"
[security]
internal = 1
external = 1
"#,
        amqp = infra.rabbitmq.url,
        stream_port = infra.rabbitmq.stream_port,
        couch = infra.couchdb.url,
    );
    let config_path = write(&dir, "agent-gateway.toml", &config);

    // databases normally created by `regencyctl init`
    let couch = regencylib::couch::Couch::from_config(&infra.couchdb, &infra.secrets)
        .await
        .unwrap();
    for db in [
        regencylib::model::DB_STATE,
        regencylib::model::DB_SETTINGS,
        regencylib::model::DB_CATALOG,
        regencylib::model::DB_ORDERS,
    ] {
        couch.create_db(db).await.unwrap();
    }

    // observe what the agent gateway publishes
    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    channel
        .confirm_select(lapin::options::ConfirmSelectOptions::default())
        .await
        .unwrap();
    declare_exchanges(&channel).await.unwrap();
    regencylib::topology::declare_live_stream(&channel, &Default::default())
        .await
        .unwrap();
    let mut consumers = Vec::new();
    for (exchange, key) in [(EX_OUTCOMES, "#"), (EX_COMMANDS, "host.*")] {
        let queue = unique("test.agent-gateway.");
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
                key.into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        consumers.push(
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
    let mut commands = consumers.pop().unwrap();
    let mut reports = consumers.pop().unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-agent-gateway"))
        .args(["--config", &config_path])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // CA-issued identity
    let mut web01 = client(port, &pki.ca_pem, pki.issue("web-01")).await;
    let request = report("web-01");
    let sent = request.report().to_owned();
    web01.report_run(request).await.expect("accepted");
    let delivery = tokio::time::timeout(Duration::from_secs(10), reports.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    delivery.ack(BasicAckOptions::default()).await.unwrap();
    let decoded = decode_report(&delivery.data).unwrap();
    assert_eq!(decoded.result.host_id(), "web-01");
    assert_eq!(decoded.origin, "regops");
    assert_eq!(delivery.routing_key.as_str(), "assess");
    use protobuf::Serialize;
    assert_eq!(decoded.result_bytes, sent.serialize().unwrap());

    // D5: a report for another host is refused
    let refused = web01.report_run(report("web-02")).await.unwrap_err();
    assert_eq!(refused.code(), tonic::Code::InvalidArgument);

    // D24: live updates go to regency.live, only for the host's own identity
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
    tokio::time::sleep(Duration::from_secs(1)).await; // subscribed
    let pass = unique("pass-");
    let accepted = web01
        .report_live(tokio_stream::iter(vec![live_batch("web-01", &pass, 1..=3)]))
        .await
        .expect("live accepted");
    assert_eq!(accepted.get_ref().accepted(), 3);
    let mut streamed = 0;
    for _ in 0..50 {
        streamed = live_batches
            .lock()
            .unwrap()
            .iter()
            .flat_map(|b| {
                regencylib::live::decode_batch(b)
                    .unwrap()
                    .updates()
                    .iter()
                    .map(|u| u.run_id().to_string())
                    .collect::<Vec<_>>()
            })
            .filter(|run| run == &pass)
            .count();
        if streamed == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(streamed, 3, "forwarded to regency.live");
    live_cancel.cancel();
    let refused = web01
        .report_live(tokio_stream::iter(vec![live_batch("web-02", &pass, 4..=4)]))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::InvalidArgument);

    // D24: a run log larger than the run_log_max_bytes setting is cropped
    let limit = couch
        .get::<regencylib::model::SettingsDoc>(
            regencylib::model::DB_SETTINGS,
            regencylib::model::SETTINGS_DOC_ID,
        )
        .await
        .unwrap()
        .map(|s| s.doc.run_log_max_bytes())
        .unwrap_or(regencylib::model::DEFAULT_RUN_LOG_MAX_BYTES);
    if (1..=8 * 1024 * 1024).contains(&limit) {
        let mut request = report("web-01");
        let job = request.report().idempotency_key().to_string();
        let mut log = regent_sdk::hosts::live::RunLog::new(0);
        let mut seq = 0;
        while log.size_bytes() <= limit + 1000 {
            seq += 1;
            log.push(live_update("web-01", &job, seq));
        }
        request.set_run_log(log.to_proto());
        web01.report_run(request).await.expect("accepted");
        let delivery = tokio::time::timeout(Duration::from_secs(10), reports.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let decoded = decode_report(&delivery.data).unwrap();
        let kept = regent_sdk::hosts::live::RunLog::from_proto_bytes(
            decoded.run_log_bytes.as_ref().expect("run log kept"),
        )
        .unwrap();
        assert!(kept.size_bytes() <= limit, "cropped to {limit}");
        assert!(kept.omitted_updates() > 0 && kept.is_truncated());
        assert_eq!(kept.limit_bytes(), limit);
    }

    // self-signed + trust on first use: accepted and announced
    let edge_id = unique("edge-");
    let (ss_cert, ss_key) = self_signed(&edge_id);
    let mut edge = client(port, &pki.ca_pem, (ss_cert.clone(), ss_key)).await;
    edge.report_run(report(&edge_id))
        .await
        .expect("TOFU accepted");
    let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let command = Command::from_bytes(&delivery.data).unwrap();
    match command.body {
        CommandBody::HostCertPending {
            host_id,
            auto_approve,
            ..
        } => {
            assert_eq!(host_id, edge_id);
            assert!(auto_approve);
        }
        other => panic!("unexpected command {other:?}"),
    }
    // another self-signed cert for the same host is now refused
    let mut impostor = client(port, &pki.ca_pem, self_signed(&edge_id)).await;
    let refused = impostor.report_run(report(&edge_id)).await.unwrap_err();
    assert_eq!(refused.code(), tonic::Code::PermissionDenied);

    // D51: the state stream answers at once (no assignment selects web-01)
    let mut watch = web01
        .watch_desired_state(regent_sdk::proto::WatchDesiredStateRequest::new())
        .await
        .expect("watch accepted")
        .into_inner();
    let update = tokio::time::timeout(Duration::from_secs(30), watch.next())
        .await
        .expect("a first update")
        .unwrap()
        .unwrap();
    assert!(!update.effective_revision().is_empty());
    assert_eq!(update.assignments().len(), 0);
    drop(watch);

    // D51: a runner's task reaches the host through its channel, and the
    // agent's answers come back to that runner
    let runner = unique("runner-");
    let replies_queue = unique("test.agent-replies.");
    channel
        .queue_declare(
            replies_queue.as_str().into(),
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
            replies_queue.as_str().into(),
            regencylib::topology::EX_AGENT_REPLIES.into(),
            runner.as_str().into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let mut replies = channel
        .basic_consume(
            replies_queue.as_str().into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let (to_gateway, outgoing) = tokio::sync::mpsc::channel::<regent_sdk::proto::AgentMessage>(8);
    let mut hello = regent_sdk::proto::Hello::new();
    hello.set_accepts_tasks(true);
    hello.set_concurrency(1);
    let mut first = regent_sdk::proto::AgentMessage::new();
    first.set_hello(hello);
    to_gateway.send(first).await.unwrap();
    let mut from_gateway = web01
        .channel(tokio_stream::wrappers::ReceiverStream::new(outgoing))
        .await
        .expect("channel open")
        .into_inner();
    let announced = loop {
        let delivery = tokio::time::timeout(Duration::from_secs(10), commands.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        if let CommandBody::HostAgentChannel(announced) =
            Command::from_bytes(&delivery.data).unwrap().body
        {
            break announced;
        }
    };
    assert_eq!(announced.host_id, "web-01");
    assert!(announced.accepts_tasks && !announced.accepts_raw);
    let key = unique("run:test:web-01:");
    let header = regencylib::messages::TaskHeader {
        schema_version: 1,
        sdk_version: regent_sdk::VERSION.to_string(),
        job_id: key.clone(),
        host_id: "web-01".to_string(),
        mode: Mode::Assess,
        created_at: chrono::Utc::now(),
        origin: "header-origin".to_string(),
        state_revision: None,
        ad_hoc: true,
        assignment: None,
        engine: regent_sdk::engine::EngineKind::Embedded,
        repl: None,
        runbook: None,
        runbooks: Vec::new(),
        ignore_pause: false,
        route: regencylib::messages::Route::Agent,
    };
    let regent_task = regent_sdk::task::RegentTask::from(
        regent_sdk::hosts::managed_host::ManagedHostBuilder::new("web-01", "localhost", None),
        regent_sdk::state::DesiredState::new(),
        Mode::Assess,
    )
    .with_idempotency_key(key.clone());
    let task = regencylib::agent::run_task(&header, &regent_task, false, 0).unwrap();
    // the gateway binds the host's id once the channel is open
    let mut forwarded = None;
    for _ in 0..50 {
        let confirm = channel
            .basic_publish(
                regencylib::topology::EX_AGENTS.into(),
                "web-01".into(),
                lapin::options::BasicPublishOptions {
                    mandatory: true,
                    ..Default::default()
                },
                &regencylib::agent::encode(&task).unwrap(),
                regencylib::agent::properties("web-01", Some(&runner), Some(&header)).unwrap(),
            )
            .await
            .unwrap()
            .await
            .unwrap();
        if confirm.take_message().is_none() {
            forwarded = tokio::time::timeout(Duration::from_secs(10), from_gateway.next())
                .await
                .ok()
                .flatten();
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let forwarded = forwarded.expect("task forwarded").unwrap();
    assert!(forwarded.has_run_task());
    assert_eq!(forwarded.run_task().key().to_string(), key);
    assert_eq!(forwarded.run_task().mode().to_string(), "Assess");
    let next_reply = async |replies: &mut lapin::Consumer| {
        let delivery = tokio::time::timeout(Duration::from_secs(10), replies.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let message: regent_sdk::proto::AgentMessage =
            protobuf::Parse::parse(&delivery.data).unwrap();
        message
    };
    let mut accepted = regent_sdk::proto::Accepted::new();
    accepted.set_key(key.as_str());
    let mut answer = regent_sdk::proto::AgentMessage::new();
    answer.set_accepted(accepted);
    to_gateway.send(answer).await.unwrap();
    let reply = next_reply(&mut replies).await;
    assert!(reply.has_accepted());
    assert_eq!(
        regencylib::agent::answer_key(&reply).as_deref(),
        Some(key.as_str())
    );
    // D65: a `From: Runner` runbook goes to the runner, its answer back to
    // the agent, and the task's record (header) is left as it was
    let mut asked = regent_sdk::proto::RunnerRunbook::new();
    asked.set_key(key.as_str());
    asked.set_request_id(1);
    asked.set_request_json(r#"{"RunId":"x","Runbook":"purge"}"#);
    let mut answer = regent_sdk::proto::AgentMessage::new();
    answer.set_runner_runbook(asked);
    to_gateway.send(answer).await.unwrap();
    let reply = next_reply(&mut replies).await;
    assert!(reply.has_runner_runbook());
    assert_eq!(reply.runner_runbook().request_id(), 1);
    let report = regent_sdk::runbook::RunbookReport::refused(
        "purge",
        regent_sdk::runbook::RunFrom::Runner,
        regent_sdk::runbook::RunbookTrigger::Direct,
        "test",
    );
    let done = regencylib::agent::runner_runbook_done(&key, 1, &report).unwrap();
    channel
        .basic_publish(
            regencylib::topology::EX_AGENTS.into(),
            "web-01".into(),
            lapin::options::BasicPublishOptions {
                mandatory: true,
                ..Default::default()
            },
            &regencylib::agent::encode(&done).unwrap(),
            regencylib::agent::properties("web-01", Some(&runner), None).unwrap(),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    let forwarded = tokio::time::timeout(Duration::from_secs(10), from_gateway.next())
        .await
        .unwrap()
        .expect("runbook answer forwarded")
        .unwrap();
    assert_eq!(forwarded.runner_runbook_done().request_id(), 1);
    assert_eq!(forwarded.runner_runbook_done().key().to_string(), key);
    // regops pushes the task's report before its Done: the report keeps the
    // runner's header (origin)
    let now = chrono::Utc::now();
    let mut request = ReportRunRequest::new();
    request.set_report(
        RegentTaskReport::from(
            key.clone(),
            "web-01".to_string(),
            Mode::Assess,
            now,
            now,
            Ok(ManagedHostStatus::compliant()),
        )
        .to_proto(),
    );
    web01.report_run(request).await.expect("accepted");
    let origin = loop {
        let delivery = tokio::time::timeout(Duration::from_secs(10), reports.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        delivery.ack(BasicAckOptions::default()).await.unwrap();
        let decoded = decode_report(&delivery.data).unwrap();
        if decoded.result.idempotency_key() == key {
            break decoded.origin;
        }
    };
    assert_eq!(origin, "header-origin");
    let mut done = regent_sdk::proto::Done::new();
    done.set_key(key.as_str());
    let mut answer = regent_sdk::proto::AgentMessage::new();
    answer.set_done(done);
    to_gateway.send(answer).await.unwrap();
    let reply = next_reply(&mut replies).await;
    assert!(reply.has_done());
    assert_eq!(
        regencylib::agent::answer_key(&reply).as_deref(),
        Some(key.as_str())
    );
    // a raw REPL command: forwarded, its output then its end go back to the
    // runner, in order
    let raw_key = unique("repl:s:c:web-01:");
    let raw = regencylib::agent::run_raw(
        &raw_key,
        "uptime",
        &regent_sdk::hosts::raw::RawOptions::default(),
        1024,
    );
    channel
        .basic_publish(
            regencylib::topology::EX_AGENTS.into(),
            "web-01".into(),
            lapin::options::BasicPublishOptions {
                mandatory: true,
                ..Default::default()
            },
            &regencylib::agent::encode(&raw).unwrap(),
            regencylib::agent::properties("web-01", Some(&runner), None).unwrap(),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    let forwarded = tokio::time::timeout(Duration::from_secs(10), from_gateway.next())
        .await
        .unwrap()
        .expect("raw command forwarded")
        .unwrap();
    assert_eq!(forwarded.run_raw().key().to_string(), raw_key);
    assert_eq!(forwarded.run_raw().command().to_string(), "uptime");
    let mut output = regent_sdk::proto::RawOutput::new();
    output.set_key(raw_key.as_str());
    output.set_seq(1);
    output.set_data(b"up 3 days\r\n".as_slice());
    let mut answer = regent_sdk::proto::AgentMessage::new();
    answer.set_raw_output(output);
    to_gateway.send(answer).await.unwrap();
    let now = chrono::Utc::now();
    let result = regent_sdk::hosts::raw::RawResult {
        host_id: "web-01".to_string(),
        started_at: now,
        finished_at: now,
        outcome: Ok(regent_sdk::hosts::raw::RawExit::Status(0)),
        stopped: None,
        output_bytes: 11,
        terminal_refused: false,
    };
    let mut done = regent_sdk::proto::RawDone::new();
    done.set_key(raw_key.as_str());
    done.set_result(result.to_proto());
    let mut answer = regent_sdk::proto::AgentMessage::new();
    answer.set_raw_done(done);
    to_gateway.send(answer).await.unwrap();
    let reply = next_reply(&mut replies).await;
    assert_eq!(reply.raw_output().key().to_string(), raw_key);
    assert_eq!(reply.raw_output().data(), b"up 3 days\r\n");
    let reply = next_reply(&mut replies).await;
    assert_eq!(reply.raw_done().key().to_string(), raw_key);
    let back = regent_sdk::hosts::raw::RawResult::from_proto(&reply.raw_done().result().to_owned())
        .unwrap();
    assert_eq!(
        back.outcome.unwrap(),
        regent_sdk::hosts::raw::RawExit::Status(0)
    );
    // once the channel is closed, work for the host is unroutable
    drop(to_gateway);
    drop(from_gateway);
    let mut unroutable = false;
    for _ in 0..50 {
        let confirm = channel
            .basic_publish(
                regencylib::topology::EX_AGENTS.into(),
                "web-01".into(),
                lapin::options::BasicPublishOptions {
                    mandatory: true,
                    ..Default::default()
                },
                &regencylib::agent::encode(&regencylib::agent::cancel(&key)).unwrap(),
                regencylib::agent::properties("web-01", None, None).unwrap(),
            )
            .await
            .unwrap()
            .await
            .unwrap();
        if confirm.take_message().is_some() {
            unroutable = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(unroutable, "binding removed when the channel closed");

    // readiness (the caches may need one long-poll round)
    for _ in 0..50 {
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
    let ready = reqwest::get(format!("http://127.0.0.1:{health_port}/readyz"))
        .await
        .unwrap();
    assert!(
        ready.status().is_success(),
        "{}",
        ready.text().await.unwrap()
    );
    let metrics = reqwest::get(format!("http://127.0.0.1:{health_port}/metrics"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics.contains("regency_agent_gateway_outcomes_total"));
    child.kill().await.unwrap();
}
