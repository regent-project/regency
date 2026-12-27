//! D66 end to end: the binary reads the scripts of a runbook linked to a Git
//! source. The test plays recorder.
//! `cargo test -p sourcesync -- --ignored` (docker; or REGENCY_TEST_EXTERNAL=1).
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

use regencylib::amqp::{Handled, consume};
use regencylib::couch::Couch;
use regencylib::messages::{Command, CommandBody};
use regencylib::model::{
    CatalogBody, CatalogItem, CollectorStatus, DB_CATALOG, DB_SETTINGS, LinkedScript,
    RUNBOOK_FILES_MAX_BYTES_KEY, RunbookDef, SETTINGS_DOC_ID, SettingsDoc, Stored,
    collector_status_doc_id, runbook_files_doc_id,
};
use regencylib::runbooks::Runbooks;
use regencylib::testing::{infra, unique};
use regencylib::topology::{self, TopologyConfig};
use regent_sdk::Runbook;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

async fn put<T: serde::Serialize>(couch: &Couch, db: &str, id: &str, doc: T) {
    let rev = couch
        .get::<serde_json::Value>(db, id)
        .await
        .unwrap()
        .and_then(|stored| stored.rev);
    let mut stored = Stored::new(id, serde_json::to_value(doc).unwrap());
    stored.rev = rev;
    couch.put(db, &stored).await.unwrap();
}

async fn script_when(
    couch: &Couch,
    id: &str,
    what: &str,
    wanted: impl Fn(&LinkedScript) -> bool,
) -> LinkedScript {
    let mut last = None;
    for _ in 0..150 {
        if let Some(stored) = couch.get::<CatalogItem>(DB_CATALOG, id).await.unwrap()
            && let CatalogBody::RunbookFiles(files) = stored.doc.body
        {
            if wanted(&files.scripts[0]) {
                return files.scripts[0].clone();
            }
            last = Some(files);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}: {last:?}");
}

async fn status_when(
    couch: &Couch,
    source_id: &str,
    done: impl Fn(&CollectorStatus) -> bool,
) -> CollectorStatus {
    let id = collector_status_doc_id(source_id);
    let mut last = None;
    for _ in 0..100 {
        if let Some(stored) = couch.get::<CatalogItem>(DB_CATALOG, &id).await.unwrap()
            && let CatalogBody::CollectorStatus(status) = stored.doc.body
        {
            if done(&status) {
                return status;
            }
            last = Some(status);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for the source's status: {last:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs docker"]
async fn linked_scripts_follow_their_source() {
    let infra = infra().await;
    let couch = Couch::from_config(&infra.couchdb, &infra.secrets)
        .await
        .unwrap();
    for db in regencylib::databases::STATIC {
        regencylib::databases::ensure(&couch, db).await.unwrap();
    }
    let dir = std::env::temp_dir().join(unique("links-test-"));
    let work = dir.join("repo");
    std::fs::create_dir_all(work.join("tools/lib")).unwrap();
    std::fs::write(work.join("tools/purge.sh"), "echo one\n").unwrap();
    std::fs::write(work.join("tools/lib/common.sh"), "true\n").unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "one"]);

    let connection = regencylib::amqp::connect(&infra.rabbitmq, &infra.secrets, "test")
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    topology::declare_commands_recorder(&channel, &TopologyConfig::default())
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let recorder = {
        let (couch, stop) = (couch.clone(), stop.clone());
        tokio::spawn(async move {
            consume(
                &connection,
                topology::Q_COMMANDS_RECORDER,
                "test-recorder",
                1,
                &stop,
                |delivery| {
                    let couch = couch.clone();
                    async move {
                        match Command::from_bytes(&delivery.data).unwrap().body {
                            CommandBody::CatalogUpsert(item) => {
                                put(&couch, DB_CATALOG, &item.doc_id(), &item).await;
                            }
                            CommandBody::CatalogLabels(labels) => {
                                let item = CatalogItem {
                                    revision: labels.status.read_at.to_string(),
                                    body: CatalogBody::CollectorStatus(labels.status),
                                };
                                put(&couch, DB_CATALOG, &item.doc_id(), &item).await;
                            }
                            CommandBody::CatalogDelete { doc_id, .. } => {
                                if let Some(stored) = couch
                                    .get::<serde_json::Value>(DB_CATALOG, &doc_id)
                                    .await
                                    .unwrap()
                                {
                                    couch
                                        .delete(DB_CATALOG, &doc_id, &stored.rev.unwrap())
                                        .await
                                        .unwrap();
                                }
                            }
                            _ => {}
                        }
                        Handled::Ack
                    }
                },
            )
            .await
        })
    };

    let (tools, name) = (unique("tools"), unique("purge"));
    let source: CatalogItem = serde_json::from_value(json!({
        "type": "source", "revision": "1", "source_id": tools, "kind": "git",
        "repo": work.to_str().unwrap(), "branch": "main", "poll_interval_sec": 10,
    }))
    .unwrap();
    put(&couch, DB_CATALOG, &source.doc_id(), &source).await;
    let runbook = |keys: &str| {
        CatalogItem {
        body: CatalogBody::Runbook(RunbookDef {
            source_id: "ui".into(),
            runbook: Runbook::from_yaml(&format!(
                "Name: {name}\nFrom: Host\nActions:\n  - Detail: !Script {{ Interpreter: Sh, Source: {tools}, Entrypoint: tools/purge.sh{keys} }}\n"
            ))
            .unwrap(),
        }),
        revision: "1".into(),
    }
    };
    let first = runbook(", Include: ['tools/lib/*']");
    put(&couch, DB_CATALOG, &first.doc_id(), &first).await;

    let health_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.join("sourcesync.toml");
    std::fs::write(
        &config,
        format!(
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
[sourcesync]
workdir = "{workdir}"
shards = 2
lock_retry_sec = 1
"#,
            amqp = infra.rabbitmq.url,
            couch = infra.couchdb.url,
            rp = infra.rabbitmq.password.as_ref().unwrap().sec_ref(),
            cp = infra.couchdb.password.as_ref().unwrap().sec_ref(),
            workdir = dir.join("clones").display(),
        ),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_regency-sourcesync"))
        .args(["--config", config.to_str().unwrap()])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let id = runbook_files_doc_id(&tools, &format!("ui/{name}"));
    let text = |script: &LinkedScript| {
        script
            .files
            .get("tools/purge.sh")
            .and_then(|file| file.text().map(String::from))
    };
    let read = script_when(&couch, &id, "the first read", |s| !s.files.is_empty()).await;
    assert_eq!(text(&read).as_deref(), Some("echo one\n"));
    assert!(read.files.contains_key("tools/lib/common.sh"));
    let stored = couch
        .get::<CatalogItem>(DB_CATALOG, &id)
        .await
        .unwrap()
        .unwrap();
    let ready = Runbooks::from_catalog(&[first, stored.doc]);
    assert!(ready.get(&name).unwrap().is_resolved());

    // a commit is followed at the next poll
    std::fs::write(work.join("tools/purge.sh"), "echo two\n").unwrap();
    git(&work, &["commit", "-q", "-am", "two"]);
    script_when(&couch, &id, "the new commit", |s| {
        text(s).as_deref() == Some("echo two\n")
    })
    .await;

    // the script is gone: the last good files stay, with the reason
    git(&work, &["rm", "-q", "tools/purge.sh"]);
    git(&work, &["commit", "-q", "-m", "three"]);
    let kept = script_when(&couch, &id, "the error", |s| s.error.is_some()).await;
    assert_eq!(text(&kept).as_deref(), Some("echo two\n"));

    // an edited link is read at once, at its pinned commit, over the limit
    // of the setting
    let mut settings = SettingsDoc::with_defaults();
    settings
        .values
        .insert(RUNBOOK_FILES_MAX_BYTES_KEY.into(), 4.into());
    put(&couch, DB_SETTINGS, SETTINGS_DOC_ID, settings).await;
    let pinned = runbook(&format!(", Ref: {}", read.commit));
    put(&couch, DB_CATALOG, &pinned.doc_id(), &pinned).await;
    let refused = script_when(&couch, &id, "the pinned link", |s| s.link.r#ref.is_some()).await;
    assert!(refused.files.is_empty());
    assert!(refused.error.unwrap().contains(RUNBOOK_FILES_MAX_BYTES_KEY));
    put(
        &couch,
        DB_SETTINGS,
        SETTINGS_DOC_ID,
        SettingsDoc::with_defaults(),
    )
    .await;
    let read = script_when(&couch, &id, "the raised limit", |s| s.error.is_none()).await;
    assert_eq!(text(&read).as_deref(), Some("echo one\n"));

    // the runbook no longer links to the source: its files go
    let inline = CatalogItem {
        body: CatalogBody::Runbook(RunbookDef {
            source_id: "ui".into(),
            runbook: Runbook::from_yaml(&format!(
                "Name: {name}\nFrom: Host\nActions:\n  - Detail: !Command {{ Cmd: 'true' }}\n"
            ))
            .unwrap(),
        }),
        revision: "2".into(),
    };
    put(&couch, DB_CATALOG, &inline.doc_id(), &inline).await;
    let mut gone = false;
    for _ in 0..100 {
        gone = couch
            .get::<CatalogItem>(DB_CATALOG, &id)
            .await
            .unwrap()
            .is_none();
        if gone {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(gone, "the files of a removed link are deleted");

    // an edited source is read at once; its failure shows, with the last success
    let good = status_when(&couch, &tools, |s| s.read_at > 0).await;
    assert_eq!(good.error, None);
    let mut wrong = source.clone();
    if let CatalogBody::Source(def) = &mut wrong.body {
        def.repo = Some(dir.join("missing").display().to_string());
        def.poll_interval_sec = 3600;
    }
    put(&couch, DB_CATALOG, &wrong.doc_id(), &wrong).await;
    let failed = status_when(&couch, &tools, |s| s.error.is_some()).await;
    assert!(failed.read_at >= good.read_at);
    put(&couch, DB_CATALOG, &source.doc_id(), &source).await;
    status_when(&couch, &tools, |s| s.error.is_none()).await;

    child.kill().await.unwrap();
    stop.cancel();
    recorder.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
