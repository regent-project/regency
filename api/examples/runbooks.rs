//! D63–D65 end to end against a running regency with the lab's dataset
//! (`dev/run_managed`): runbooks as remediations (`From: Host` and `From:
//! Runner`) on agentless hosts and on regops agents taking tasks (split
//! execution), remediation limits and their reset, runbook runs on their
//! own, pause, change freeze and approval, rights, schedules, webhooks,
//! cancellation, a Git-sourced runbook and the catalog guards.
//!
//!   cargo run -p api --example runbooks -- <api url> <admin password file> <managed ssh>
//!   e.g. https://10.23.6.40:8080 dev/secrets/homelab-admin managed@10.23.6.50
//!   (with REGENCY_CA_FILE=dev/secrets/homelab-ca.pem)
//!
//! Hosts' files are read back on the managed machine over SSH
//! (`/tmp/regency-dev/hosts/<host>/rbcheck/`).

#[path = "common/client.rs"]
mod client;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures::StreamExt;
use regencylib::api::regency_client::RegencyClient;
use regencylib::hooks::HookValue;
use regencylib::labels::LabelSelector;
use regencylib::model::{AssignmentDef, CatalogBody, CatalogItem, DesiredStateDef, RunbookDef};
use regencylib::proto as api;
use regent_sdk::DesiredState;
use regent_sdk::engine::EngineKind;
use regent_sdk::runbook::RunFrom;
use regent_sdk::state::compliance::AttributeReport;
use regent_sdk::task::RegentTaskReport;
use tonic::Request;
use tonic::transport::Channel;

const SOURCE: &str = "dataset";
const GIT_SOURCE: &str = "ansible-demo";
const GIT_RUNBOOK: &str = "demo-hello";

fn authed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

fn check(ok: bool, what: &str) -> anyhow::Result<()> {
    if ok {
        println!("ok: {what}");
        Ok(())
    } else {
        anyhow::bail!("FAILED: {what}")
    }
}

fn terminal(state: &str) -> bool {
    !matches!(state, "PENDING" | "RUNNING" | "CANCELLING")
}

struct Lab {
    client: RegencyClient<Channel>,
    token: String,
    session: String,
    counter: u32,
    managed: String,
    url: String,
    ca: Option<Vec<u8>>,
}

impl Lab {
    fn command_id(&mut self, what: &str) -> String {
        self.counter += 1;
        format!("rbcheck-{}-{what}-{}", self.session, self.counter)
    }

    fn name(&self, what: &str) -> String {
        format!("rbcheck-{}-{what}", self.session)
    }

    async fn upsert(&mut self, body: CatalogBody) -> Result<(), tonic::Status> {
        let item = CatalogItem {
            body,
            revision: String::new(),
        };
        let mut request = api::UpsertCatalogItemRequest::new();
        request.set_command_id(self.command_id("upsert"));
        request.set_item_json(serde_json::to_string(&item).unwrap());
        self.client
            .upsert_catalog_item(authed(request, &self.token))
            .await
            .map(|_| ())
    }

    async fn delete(&mut self, doc_id: &str) -> Result<(), tonic::Status> {
        self.delete_from(doc_id, SOURCE).await
    }

    async fn delete_from(&mut self, doc_id: &str, source_id: &str) -> Result<(), tonic::Status> {
        let mut request = api::DeleteCatalogItemRequest::new();
        request.set_command_id(self.command_id("delete"));
        request.set_doc_id(doc_id);
        request.set_source_id(source_id);
        self.client
            .delete_catalog_item(authed(request, &self.token))
            .await
            .map(|_| ())
    }

    async fn catalog_has(&mut self, kind: &str, doc_id: &str) -> anyhow::Result<bool> {
        let mut list = api::ListCatalogRequest::new();
        list.set_type(kind);
        let items = self
            .client
            .list_catalog(authed(list, &self.token))
            .await?
            .into_inner();
        Ok(items.items().iter().any(|entry| {
            serde_json::from_str::<CatalogItem>(&entry.item_json().to_string())
                .is_ok_and(|item| item.doc_id() == doc_id)
        }))
    }

    async fn wait_catalog(
        &mut self,
        kind: &str,
        doc_id: &str,
        present: bool,
    ) -> anyhow::Result<()> {
        for _ in 0..90 {
            if self.catalog_has(kind, doc_id).await? == present {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        anyhow::bail!(
            "{doc_id}: still {}",
            if present { "absent" } else { "present" }
        )
    }

    async fn host(&mut self, host_id: &str) -> anyhow::Result<api::HostSummary> {
        let mut selector = api::HostSelector::new();
        selector.hosts_mut().push(host_id);
        let mut request = api::WatchHostsRequest::new();
        request.set_selector(selector);
        let mut stream = self
            .client
            .watch_hosts(authed(request, &self.token))
            .await?
            .into_inner();
        while let Some(event) = stream.next().await {
            let event = event?;
            if event.has_upsert() && event.upsert().host_id() == host_id {
                return Ok(event.upsert().to_owned());
            }
            if event.has_snapshot_done() {
                break;
            }
        }
        anyhow::bail!("host {host_id} not found")
    }

    async fn every_host(&mut self) -> anyhow::Result<Vec<api::HostSummary>> {
        let mut stream = self
            .client
            .watch_hosts(authed(api::WatchHostsRequest::new(), &self.token))
            .await?
            .into_inner();
        let mut hosts = Vec::new();
        while let Some(event) = stream.next().await {
            let event = event?;
            if event.has_upsert() {
                hosts.push(event.upsert().to_owned());
            }
            if event.has_snapshot_done() {
                break;
            }
        }
        Ok(hosts)
    }

    /// Wait until `ok` holds for the host (`what` in the error).
    async fn wait_host(
        &mut self,
        host_id: &str,
        what: &str,
        secs: u64,
        ok: impl Fn(&api::HostSummary) -> bool,
    ) -> anyhow::Result<api::HostSummary> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let host = self.host(host_id).await?;
            if ok(&host) {
                return Ok(host);
            }
            if tokio::time::Instant::now() > deadline {
                anyhow::bail!("FAILED: {host_id}: {what} (not within {secs} s)");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn layered(&mut self, host_id: &str, assignment: &str) -> anyhow::Result<bool> {
        let mut request = api::GetEffectiveStateRequest::new();
        request.set_host_id(host_id);
        let state = self
            .client
            .get_effective_state(authed(request, &self.token))
            .await?
            .into_inner();
        Ok(state.layers().iter().any(|l| l.assignment() == assignment))
    }

    fn run_request(
        &mut self,
        what: &str,
        hosts: &[String],
        mode: api::Mode,
        tweak: impl FnOnce(&mut api::RunNowRequest),
    ) -> api::RunNowRequest {
        let mut request = api::RunNowRequest::new();
        request.set_command_id(self.command_id(what));
        let mut selector = api::HostSelector::new();
        for host in hosts {
            selector.hosts_mut().push(host.as_str());
        }
        request.set_selector(selector);
        request.set_mode(mode);
        tweak(&mut request);
        request
    }

    async fn run_now(
        &mut self,
        request: api::RunNowRequest,
    ) -> Result<api::Accepted, tonic::Status> {
        self.client
            .run_now(authed(request, &self.token))
            .await
            .map(tonic::Response::into_inner)
    }

    /// Jobs of `origin` (a command or schedule id), once `count` of them
    /// are over.
    async fn jobs(
        &mut self,
        origin: &str,
        count: usize,
        secs: u64,
    ) -> anyhow::Result<BTreeMap<String, api::JobSummary>> {
        let mut request = api::WatchJobsRequest::new();
        request.set_origin(origin);
        let mut stream = self
            .client
            .watch_jobs(authed(request, &self.token))
            .await?
            .into_inner();
        let mut jobs: BTreeMap<String, api::JobSummary> = BTreeMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            if jobs
                .values()
                .filter(|j| terminal(&j.state().to_string()))
                .count()
                >= count
            {
                return Ok(jobs);
            }
            tokio::select! {
                event = stream.next() => {
                    let Some(event) = event else { anyhow::bail!("WatchJobs of {origin} ended") };
                    let event = event?;
                    if event.has_upsert() {
                        let job = event.upsert().to_owned();
                        jobs.insert(job.job_id().to_string(), job);
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    let states: Vec<_> = jobs.values().map(|j| (j.job_id().to_string(), j.state().to_string())).collect();
                    anyhow::bail!("{origin}: {count} job(s) not over within {secs} s: {states:?}");
                }
            }
        }
    }

    /// Wait until job `job_id` of `origin` is in a state `wanted` accepts.
    async fn job_until(
        &mut self,
        origin: &str,
        job_id: &str,
        secs: u64,
        wanted: impl Fn(&str) -> bool,
    ) -> anyhow::Result<api::JobSummary> {
        let mut request = api::WatchJobsRequest::new();
        request.set_origin(origin);
        let mut stream = self
            .client
            .watch_jobs(authed(request, &self.token))
            .await?
            .into_inner();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        let mut last = String::new();
        loop {
            tokio::select! {
                event = stream.next() => {
                    let Some(event) = event else { anyhow::bail!("WatchJobs of {origin} ended") };
                    let event = event?;
                    if event.has_upsert() && event.upsert().job_id() == job_id {
                        last = event.upsert().state().to_string();
                        if wanted(&last) {
                            return Ok(event.upsert().to_owned());
                        }
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    anyhow::bail!("{job_id}: not in the expected state within {secs} s (last: {last:?})");
                }
            }
        }
    }

    async fn job(
        &mut self,
        origin: &str,
        job_id: &str,
        secs: u64,
    ) -> anyhow::Result<api::JobSummary> {
        self.job_until(origin, job_id, secs, terminal).await
    }

    /// Run and wait: every selected host's job, by host.
    async fn run_and_wait(
        &mut self,
        request: api::RunNowRequest,
        count: usize,
    ) -> anyhow::Result<BTreeMap<String, api::JobSummary>> {
        let origin = request.command_id().to_string();
        self.run_now(request).await?;
        let jobs = self.jobs(&origin, count, 420).await?;
        Ok(jobs
            .into_values()
            .map(|job| (job.host_id().to_string(), job))
            .collect())
    }

    async fn report(&mut self, job: &api::JobSummary) -> anyhow::Result<RegentTaskReport> {
        let mut request = api::GetReportRequest::new();
        request.set_job_id(job.job_id().to_string());
        request.set_month(job.report_month().to_string());
        for _ in 0..30 {
            match self
                .client
                .get_report(authed(request.clone(), &self.token))
                .await
            {
                Ok(response) => {
                    let json = response.into_inner().result_json().to_string();
                    return Ok(serde_json::from_str(&json)?);
                }
                Err(status) if status.code() == tonic::Code::NotFound => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(status) => return Err(status.into()),
            }
        }
        anyhow::bail!("no report for {}", job.job_id())
    }

    fn on_managed(&self, script: &str) -> anyhow::Result<String> {
        let output = std::process::Command::new("ssh")
            .args(["-o", "BatchMode=yes", &self.managed, script])
            .output()?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn flag(&self, host: &str) -> anyhow::Result<String> {
        self.on_managed(&format!(
            "cat /tmp/regency-dev/hosts/{host}/rbcheck/flag 2>/dev/null"
        ))
    }

    fn clear_flags(&self, hosts: &[String]) -> anyhow::Result<()> {
        for host in hosts {
            self.on_managed(&format!("rm -rf /tmp/regency-dev/hosts/{host}/rbcheck"))?;
        }
        Ok(())
    }

    async fn freeze(&mut self, on: bool) -> anyhow::Result<()> {
        let mut request = api::SetSettingsRequest::new();
        request.set_command_id(self.command_id("freeze"));
        request.set_key(regencylib::collab::CHANGE_FREEZE_KEY);
        request.set_value_json(if on {
            r#"{"reason": "rbcheck: runbooks under a change freeze"}"#.to_string()
        } else {
            "null".to_string()
        });
        self.client
            .set_settings(authed(request, &self.token))
            .await?;
        Ok(())
    }

    async fn post_hook(
        &self,
        hook_id: &str,
        token: &str,
        alerts: &serde_json::Value,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        let mut client = reqwest::Client::builder();
        if let Some(pem) = &self.ca {
            client = client.add_root_certificate(reqwest::Certificate::from_pem(pem)?);
        }
        let response = client
            .build()?
            .post(format!("{}/hooks/v1/{hook_id}", self.url))
            .bearer_auth(token)
            .json(alerts)
            .send()
            .await?;
        let status = response.status().as_u16();
        Ok((status, response.json().await.unwrap_or_default()))
    }
}

fn attribute<'a>(report: &'a RegentTaskReport, name: &str) -> anyhow::Result<&'a AttributeReport> {
    report
        .host_status()
        .and_then(|s| s.attributes().iter().find(|a| a.name == name))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "FAILED: no attribute {name:?} in the report of {}: {:?}",
                report.host_id(),
                report.outcome()
            )
        })
}

fn stdout_of(attribute: &AttributeReport) -> String {
    attribute
        .runbook
        .as_ref()
        .map(|r| {
            r.actions
                .iter()
                .map(|a| a.stdout.clone())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn failures(host: &api::HostSummary, assignment: &str, attribute: &str) -> u32 {
    host.remediations()
        .iter()
        .find(|r| r.assignment() == assignment && r.attribute() == attribute)
        .map_or(0, |r| r.failures())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let url = args
        .next()
        .unwrap_or_else(|| "https://10.23.6.40:8080".into());
    let password_file = args
        .next()
        .unwrap_or_else(|| "dev/secrets/homelab-admin".into());
    let managed = args.next().unwrap_or_else(|| "managed@10.23.6.50".into());
    let password = std::fs::read_to_string(&password_file)?;
    let mut client = client::connect(&url).await?;
    let mut login = api::LoginRequest::new();
    login.set_username("admin");
    login.set_password(password.trim());
    let token = client.login(login).await?.into_inner().token().to_string();
    let ca = std::env::var("REGENCY_CA_FILE")
        .ok()
        .filter(|p| !p.is_empty())
        .map(std::fs::read)
        .transpose()?;
    let mut lab = Lab {
        client,
        token,
        session: format!("{:x}", chrono::Utc::now().timestamp() % 0x1000000),
        counter: 0,
        managed,
        url: url.trim_end_matches('/').to_string(),
        ca,
    };

    // leftovers of an interrupted check: assignments, then states, then runbooks
    for kind in ["assignment", "desired_state", "runbook"] {
        let mut list = api::ListCatalogRequest::new();
        list.set_type(kind);
        let items = lab
            .client
            .list_catalog(authed(list, &lab.token))
            .await?
            .into_inner();
        let stale: Vec<String> = items
            .items()
            .iter()
            .filter_map(|entry| {
                serde_json::from_str::<CatalogItem>(&entry.item_json().to_string()).ok()
            })
            .map(|item| item.doc_id())
            .filter(|id| id.starts_with(&format!("{kind}:{SOURCE}:rbcheck-")))
            .collect();
        for id in &stale {
            println!("removing leftover {id}");
            lab.delete(id).await?;
        }
        for id in &stale {
            lab.wait_catalog(kind, id, false).await?;
        }
    }

    // hosts: two agentless (embedded), two agents taking tasks (D51)
    let mut list = api::ListCatalogRequest::new();
    list.set_type("hostdef");
    let catalog = lab
        .client
        .list_catalog(authed(list, &lab.token))
        .await?
        .into_inner();
    let mut agentless: Vec<String> = catalog
        .items()
        .iter()
        .filter_map(|entry| {
            serde_json::from_str::<CatalogItem>(&entry.item_json().to_string()).ok()
        })
        .filter_map(|item| match item.body {
            CatalogBody::Hostdef(def)
                if def.engine == EngineKind::Embedded && def.source_id == SOURCE =>
            {
                Some(def.host_id)
            }
            _ => None,
        })
        .collect();
    agentless.sort();
    let every = lab.every_host().await?;
    let reachable: BTreeSet<String> = every
        .iter()
        .filter(|h| !h.last_seen().to_string().is_empty() || h.compliance() != "unknown")
        .map(|h| h.host_id().to_string())
        .collect();
    agentless
        .retain(|h| reachable.contains(h) && !h.contains("unreachable") && !h.starts_with("app-"));
    agentless.truncate(2);
    let agent = |suffix: &str| {
        every
            .iter()
            .find(|h| {
                h.host_id().to_string().starts_with("regops-")
                    && h.host_id().to_string().ends_with(suffix)
                    && h.agent_channel().to_string().starts_with("tasks")
            })
            .map(|h| h.host_id().to_string())
    };
    // 0002 assesses its passes, 0004 applies them (D51 dataset)
    let (Some(agent_assess), Some(agent_apply)) = (agent("-0002"), agent("-0004")) else {
        anyhow::bail!("agents regops-*-0002 and -0004 with an open channel taking tasks needed");
    };
    check(agentless.len() == 2, "two agentless hosts in the catalog")?;
    let (a, b) = (agentless[0].clone(), agentless[1].clone());
    let targets = vec![a.clone(), b.clone(), agent_assess.clone()];
    println!(
        "agentless: {a}, {b}; agents: {agent_assess} (assess passes), {agent_apply} (apply passes)"
    );
    let all = [targets.clone(), vec![agent_apply.clone()]].concat();
    lab.clear_flags(&all)?;

    // 1. catalog: runbooks, a desired state naming them, an assignment
    let fix = lab.name("fix");
    let runner = lab.name("runner");
    let fail = lab.name("fail");
    let slow = lab.name("slow");
    let runbooks = [
        (
            fix.clone(),
            format!(
                "Name: {fix}\nFrom: Host\nInputs:\n  tag: {{ Type: String, Required: true }}\nActions:\n  - Name: write the flag\n    Detail: !Script\n      Interpreter: Sh\n      Inline: |\n        dir=/tmp/regency-dev/hosts/$REGENT_HOST_ID/rbcheck\n        mkdir -p \"$dir\"\n        echo \"$REGENT_INPUT_TAG\" > \"$dir/flag\"\n        echo \"flag $REGENT_INPUT_TAG on $(uname -n)\"\n"
            ),
        ),
        (
            runner.clone(),
            format!(
                "Name: {runner}\nFrom: Runner\nActions:\n  - Name: report where it runs\n    Detail: !Script\n      Interpreter: Sh\n      Inline: |\n        echo \"runner=$(uname -n) host=$REGENT_HOST_ID attribute=${{REGENT_ATTRIBUTE:-none}}\"\n"
            ),
        ),
        (
            fail.clone(),
            format!(
                "Name: {fail}\nFrom: Host\nActions:\n  - Name: fail\n    Detail: !Script\n      Interpreter: Sh\n      Inline: |\n        echo failing\n        exit 4\n"
            ),
        ),
        (
            slow.clone(),
            format!(
                "Name: {slow}\nFrom: Host\nActions:\n  - Name: wait\n    Detail: !Script\n      Interpreter: Sh\n      Inline: sleep 90\n  - Name: after\n    Detail: !Script\n      Interpreter: Sh\n      Inline: |\n        mkdir -p /tmp/regency-dev/hosts/$REGENT_HOST_ID/rbcheck\n        echo slow > /tmp/regency-dev/hosts/$REGENT_HOST_ID/rbcheck/flag\n"
            ),
        ),
    ];
    for (name, yaml) in &runbooks {
        lab.upsert(CatalogBody::Runbook(RunbookDef {
            source_id: SOURCE.into(),
            runbook: regent_sdk::Runbook::from_yaml(yaml)
                .map_err(|e| anyhow::anyhow!("runbook {name}: {e:?}"))?,
            description: "dev rbcheck".into(),
        }))
        .await?;
    }
    let state_name = lab.name("state");
    let state_yaml = format!(
        "Attributes:\n  - Name: rb flag\n    Become: !None\n    Detail: !CommandCheck {{ Cmd: 'test -e /tmp/regency-dev/hosts/{{{{ host }}}}/rbcheck/flag' }}\n    Remediate: !Runbook\n      Name: {fix}\n      Inputs: {{ tag: remediation }}\n  - Name: rb runner\n    Become: !None\n    Detail: !CommandCheck {{ Cmd: 'f=/tmp/regency-dev/hosts/{{{{ host }}}}/rbcheck/n; n=$(cat $f 2>/dev/null || echo 0); mkdir -p ${{f%/n}}; echo $((n+1)) > $f; [ $((n % 2)) -eq 1 ]' }}\n    Remediate: !Runbook {{ Name: {runner} }}\n  - Name: rb failing\n    Become: !None\n    Detail: !CommandCheck {{ Cmd: 'false' }}\n    Remediate: !Runbook {{ Name: {fail} }}\n"
    );
    lab.upsert(CatalogBody::DesiredState(DesiredStateDef {
        source_id: SOURCE.into(),
        name: state_name.clone(),
        state: DesiredState::from_raw_yaml(&state_yaml)
            .map_err(|e| anyhow::anyhow!("state: {e:?}"))?
            .into(),
    }))
    .await?;
    let assignment_name = lab.name("assignment");
    let assignment = format!("{SOURCE}/{assignment_name}");
    let selector = format!("{{host=~\"{}\"}}", all.join("|"));
    lab.upsert(CatalogBody::Assignment(AssignmentDef {
        source_id: SOURCE.into(),
        name: assignment_name.clone(),
        selector: LabelSelector::parse(&selector).map_err(anyhow::Error::msg)?,
        priority: 50,
        desired_states: vec![format!("{SOURCE}/{state_name}")],
        exclude: Vec::new(),
    }))
    .await?;
    for host in &all {
        let mut tries = 0;
        while !lab.layered(host, &assignment).await? {
            tries += 1;
            anyhow::ensure!(tries < 60, "{host}: assignment not in its effective state");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    check(
        true,
        "runbooks, state and assignment in the catalog, hosts selected",
    )?;
    // the scheduler and the agents' state streams follow the catalog feed
    tokio::time::sleep(Duration::from_secs(10)).await;

    // guards: a runbook still named cannot be deleted; an unknown name in a state
    let still_named = lab
        .delete(&format!("runbook:{SOURCE}:{runner}"))
        .await
        .err();
    check(
        still_named.is_some(),
        &format!(
            "deleting a runbook a state names is refused ({:?})",
            still_named.map(|s| s.message().to_string())
        ),
    )?;

    // 2. Apply 1..3: From: Host fixes, From: Runner runs on the runner
    //    (agents: asked over the channel), a failing runbook is counted
    let apply = |lab: &mut Lab, what: &str| {
        lab.run_request(what, &[], api::Mode::Apply, |r| {
            r.selector_mut().assignments_mut().push(assignment.as_str());
        })
    };
    let managed_hostname = lab.on_managed("uname -n")?;
    // the agents' own passes also run rb runner's check (a counter): some
    // Applies find it compliant already; over three rounds each host runs it
    let mut runner_ran: BTreeSet<String> = BTreeSet::new();
    for round in 1..=3 {
        let request = apply(&mut lab, "apply");
        let jobs = lab.run_and_wait(request, all.len()).await?;
        for host in &targets {
            let Some(job) = jobs.get(host) else {
                anyhow::bail!("round {round}: no job for {host}: {:?}", jobs.keys());
            };
            check(
                job.state() == "COMPLETED",
                &format!("round {round}: {host} job completed ({})", job.error()),
            )?;
            let report = lab.report(job).await?;
            if round == 1 {
                let flag = attribute(&report, "rb flag")?;
                check(
                    flag.runbook
                        .as_ref()
                        .is_some_and(|r| r.succeeded() && r.from == RunFrom::Host),
                    &format!("round 1: {host}: From: Host runbook remediates rb flag ({flag:?})"),
                )?;
                check(
                    flag.recheck.as_ref().is_some_and(|v| {
                        format!("{v:?}").contains("Compliant")
                            && !format!("{v:?}").contains("NonCompliant")
                    }),
                    &format!(
                        "round 1: {host}: rb flag re-checked compliant ({:?})",
                        flag.recheck
                    ),
                )?;
                check(
                    lab.flag(host)? == "remediation",
                    &format!("round 1: {host}: the flag file is on the host"),
                )?;
                check(
                    job.notes().remediated().iter().any(|a| a == "rb flag"),
                    &format!("round 1: {host}: job notes list rb flag as remediated"),
                )?;
            } else {
                check(
                    attribute(&report, "rb flag").is_err(),
                    &format!("round {round}: {host}: rb flag compliant, nothing run"),
                )?;
            }
            if let Ok(on_runner) = attribute(&report, "rb runner") {
                runner_ran.insert(host.clone());
                let out = stdout_of(on_runner);
                check(
                    on_runner.refused.is_none()
                        && on_runner
                            .recheck
                            .as_ref()
                            .is_some_and(|v| format!("{v:?}") == "Compliant")
                        && on_runner
                            .runbook
                            .as_ref()
                            .is_some_and(|r| r.succeeded() && r.from == RunFrom::Runner)
                        && out.contains(&format!("host={host}"))
                        && out.contains("attribute=rb runner")
                        && !out.contains(&format!("runner={managed_hostname} "))
                        && !out.contains("runner= "),
                    &format!(
                        "round {round}: {host}: From: Runner runbook ran on the runner: {out:?} ({:?})",
                        on_runner.refused
                    ),
                )?;
            }
            let failing = attribute(&report, "rb failing")?;
            check(
                failing
                    .runbook
                    .as_ref()
                    .is_some_and(|r| !r.succeeded() && r.exit_code == 4),
                &format!("round {round}: {host}: failing runbook reported failed"),
            )?;
        }
        for host in &[a.clone(), agent_assess.clone()] {
            let summary = lab
                .wait_host(host, &format!("{round} failure(s) counted"), 60, |h| {
                    failures(h, &assignment, "rb failing") >= round
                })
                .await?;
            check(
                failures(&summary, &assignment, "rb failing") == round,
                &format!("round {round}: {host}: regency counts {round} failed remediation(s)"),
            )?;
        }
    }

    check(
        targets.iter().all(|h| runner_ran.contains(h)),
        &format!("every host ran the From: Runner runbook in an Apply ({runner_ran:?})"),
    )?;

    // 3. the limit (3): no runbook, the attribute left aside
    let request = apply(&mut lab, "limited");
    let jobs = lab.run_and_wait(request, all.len()).await?;
    for host in &targets {
        let report = lab.report(&jobs[host]).await?;
        let attr = attribute(&report, "rb failing")?;
        check(
            attr.remediation_limit_reached.is_some() && attr.runbook.is_none(),
            &format!("limit: {host}: rb failing not remediated, limit reached"),
        )?;
        check(
            jobs[host]
                .notes()
                .limit_reached()
                .iter()
                .any(|a| a == "rb failing"),
            &format!("limit: {host}: job notes say limit reached"),
        )?;
    }

    // 4. reset one attribute of one host: its runbook runs again
    let mut reset = api::ResetRemediationsRequest::new();
    reset.set_command_id(lab.command_id("reset"));
    reset.set_host_id(a.as_str());
    reset.set_assignment(assignment.as_str());
    reset.set_attribute("rb failing");
    lab.client
        .reset_remediations(authed(reset, &lab.token))
        .await?;
    lab.wait_host(&a, "rb failing reset", 60, |h| {
        failures(h, &assignment, "rb failing") == 0
    })
    .await?;
    // a host alone runs each of its assignments: this one's job only
    let request = lab.run_request(
        "after-reset",
        std::slice::from_ref(&a),
        api::Mode::Apply,
        |_| {},
    );
    let origin = request.command_id().to_string();
    lab.run_now(request).await?;
    let job = lab
        .job(&origin, &format!("run:{origin}:{a}:{assignment}"), 420)
        .await?;
    let report = lab.report(&job).await?;
    check(
        attribute(&report, "rb failing")?.runbook.is_some(),
        &format!("reset: {a}: rb failing remediated again"),
    )?;

    // 5. Assess never runs a runbook
    let request = lab.run_request("assess", &[], api::Mode::Assess, |r| {
        r.selector_mut().assignments_mut().push(assignment.as_str());
    });
    let jobs = lab.run_and_wait(request, all.len()).await?;
    for host in &targets {
        let report = lab.report(&jobs[host]).await?;
        check(
            report
                .host_status()
                .is_some_and(|s| s.attributes().iter().all(|a| a.runbook.is_none())),
            &format!("assess: {host}: no runbook ran"),
        )?;
    }

    // 6. an agent applying its own passes cannot run From: Runner: flagged
    let summary = lab
        .wait_host(
            &agent_apply,
            "its pass refuses the From: Runner runbook",
            240,
            |h| h.notes().refused().iter().any(|a| a == "rb runner"),
        )
        .await?;
    check(
        summary.notes().refused().iter().any(|a| a == "rb runner"),
        &format!("{agent_apply}: its own Apply pass marks rb runner as needing a runner"),
    )?;
    check(
        lab.flag(&agent_apply)? == "remediation",
        &format!("{agent_apply}: its pass ran the From: Host runbook"),
    )?;

    // 7. runbook runs on their own
    let inputs = |tag: &str| serde_json::json!({ "tag": tag }).to_string();
    let run = |lab: &mut Lab, what: &str, hosts: &[String], name: &str, inputs: String| {
        let name = name.to_string();
        lab.run_request(what, hosts, api::Mode::Apply, move |r| {
            let mut call = api::RunbookRun::new();
            call.set_name(name);
            call.set_inputs_json(inputs);
            r.set_runbook(call);
        })
    };
    let two = vec![a.clone(), agent_assess.clone()];
    let request = run(&mut lab, "adhoc", &two, &fix, inputs("adhoc"));
    let jobs = lab.run_and_wait(request, 2).await?;
    for host in &two {
        let job = &jobs[host];
        let report = lab.report(job).await?;
        check(
            job.state() == "COMPLETED"
                && job.runbook().to_string() == fix
                && report
                    .host_status()
                    .and_then(|s| s.runbook())
                    .is_some_and(|r| r.succeeded())
                && lab.flag(host)? == "adhoc",
            &format!(
                "runbook run: {host}: ran with its input ({})",
                job.notes().runbook()
            ),
        )?;
    }
    let request = run(&mut lab, "adhoc-runner", &two, &runner, String::new());
    let jobs = lab.run_and_wait(request, 2).await?;
    for host in &two {
        let report = lab.report(&jobs[host]).await?;
        let ran = report.host_status().and_then(|s| s.runbook()).cloned();
        let out = ran
            .as_ref()
            .map(|r| {
                r.actions
                    .iter()
                    .map(|a| a.stdout.clone())
                    .collect::<String>()
            })
            .unwrap_or_default();
        check(
            ran.as_ref()
                .is_some_and(|r| r.succeeded() && r.from == RunFrom::Runner)
                && out.contains(&format!("host={host}"))
                && out.contains("attribute=none")
                && !out.contains(&format!("runner={managed_hostname} "))
                && !out.contains("runner= "),
            &format!("runbook run: {host}: From: Runner on its own ran on the runner: {out:?}"),
        )?;
    }
    let request = run(&mut lab, "no-input", &two, &fix, String::new());
    let refused = lab.run_now(request).await.err();
    check(
        refused
            .as_ref()
            .is_some_and(|s| s.code() == tonic::Code::InvalidArgument),
        &format!(
            "runbook run without its required input is refused ({:?})",
            refused.map(|s| s.message().to_string())
        ),
    )?;
    let request = run(
        &mut lab,
        "unknown",
        &two,
        "rbcheck-no-such-runbook",
        String::new(),
    );
    let refused = lab.run_now(request).await.err();
    check(
        refused.is_some(),
        &format!(
            "unknown runbook is refused ({:?})",
            refused.map(|s| s.message().to_string())
        ),
    )?;

    // 8. cancelled while running: stops between actions
    let request = run(
        &mut lab,
        "cancel",
        std::slice::from_ref(&b),
        &slow,
        String::new(),
    );
    let origin = request.command_id().to_string();
    lab.run_now(request).await?;
    let job_id = format!("run:{origin}:{b}");
    let started = lab
        .job_until(&origin, &job_id, 120, |state| state == "RUNNING")
        .await
        .is_ok();
    check(started, "slow runbook running")?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut cancel = api::CancelJobRequest::new();
    cancel.set_command_id(lab.command_id("cancel-job"));
    cancel.set_job_id(job_id.as_str());
    lab.client.cancel_job(authed(cancel, &lab.token)).await?;
    let jobs = lab.jobs(&origin, 1, 180).await?;
    check(
        jobs[&job_id].state() == "CANCELLED" && lab.flag(&b)? != "slow",
        &format!(
            "cancel: {b}: the runbook stopped before its second action ({})",
            jobs[&job_id].state()
        ),
    )?;

    // 9. a paused host skips runbook runs
    let mut pause = api::PauseHostRequest::new();
    pause.set_command_id(lab.command_id("pause"));
    pause.set_host_id(b.as_str());
    pause.set_reason("rbcheck");
    lab.client.pause_host(authed(pause, &lab.token)).await?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let request = run(
        &mut lab,
        "paused",
        std::slice::from_ref(&b),
        &fix,
        inputs("paused"),
    );
    let refused = lab.run_now(request.clone()).await;
    match refused {
        Err(status) => check(
            status.code() == tonic::Code::FailedPrecondition,
            &format!(
                "paused: {b}: the run asks for confirmation ({})",
                status.message()
            ),
        )?,
        Ok(_) => {
            let jobs = lab.jobs(&request.command_id().to_string(), 1, 120).await?;
            let job = jobs.values().next().unwrap();
            check(
                job.state() == "CANCELLED" && job.error().contains("paused"),
                &format!(
                    "paused: {b}: runbook run skipped ({} {})",
                    job.state(),
                    job.error()
                ),
            )?;
        }
    }
    check(
        lab.flag(&b)? != "paused",
        &format!("paused: {b}: nothing written"),
    )?;
    let mut resume = api::ResumeHostRequest::new();
    resume.set_command_id(lab.command_id("resume"));
    resume.set_host_id(b.as_str());
    lab.client.resume_host(authed(resume, &lab.token)).await?;

    // 10. rights: runbook.run is needed; a change freeze turns the run into
    //     an approval request, decided by another admin
    let reader = lab.name("agent");
    let mut user = api::UpsertUserRequest::new();
    user.set_command_id(lab.command_id("user"));
    user.set_name(reader.as_str());
    user.set_service_account(true);
    user.groups_mut().push("agents");
    user.set_kind("agent");
    lab.client.upsert_user(authed(user, &lab.token)).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut token_request = api::CreateApiTokenRequest::new();
    token_request.set_command_id(lab.command_id("token"));
    token_request.set_account(reader.as_str());
    token_request.set_name("rbcheck");
    token_request.set_expires_in_days(1);
    let agent_token = lab
        .client
        .create_api_token(authed(token_request, &lab.token))
        .await?
        .into_inner()
        .token()
        .to_string();
    let request = run(
        &mut lab,
        "no-right",
        std::slice::from_ref(&a),
        &fix,
        inputs("agent"),
    );
    let mut refused = None;
    for _ in 0..20 {
        match lab
            .client
            .run_now(authed(request.clone(), &agent_token))
            .await
        {
            Err(status) if status.code() == tonic::Code::Unauthenticated => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            other => {
                refused = Some(other);
                break;
            }
        }
    }
    check(
        matches!(&refused, Some(Err(s)) if s.code() == tonic::Code::PermissionDenied),
        &format!(
            "an AI agent account without runbook.run is refused ({:?})",
            refused.map(|r| r.err().map(|s| s.message().to_string()))
        ),
    )?;

    let approver = lab.name("approver");
    let approver_password = format!("Rb-{}-check-pass-42", lab.session);
    let mut user = api::UpsertUserRequest::new();
    user.set_command_id(lab.command_id("approver"));
    user.set_name(approver.as_str());
    user.set_password(approver_password.as_str());
    user.groups_mut().push("admins");
    lab.client.upsert_user(authed(user, &lab.token)).await?;
    lab.freeze(true).await?;
    let mut pending = None;
    for _ in 0..20 {
        let request = run(
            &mut lab,
            "frozen",
            std::slice::from_ref(&a),
            &fix,
            inputs("approved"),
        );
        let accepted = lab.run_now(request.clone()).await?;
        if accepted.pending_approval() {
            pending = Some(request.command_id().to_string());
            break;
        }
        // the freeze is not seen yet: that run went through
        lab.jobs(&request.command_id().to_string(), 1, 120).await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let Some(pending) = pending else {
        lab.freeze(false).await?;
        anyhow::bail!("FAILED: a runbook run during a change freeze was not held for approval");
    };
    check(true, "freeze: the runbook run waits for an approval")?;
    let mut approver_client = client::connect(&url).await?;
    let mut login = api::LoginRequest::new();
    login.set_username(approver.as_str());
    login.set_password(approver_password.as_str());
    let mut approver_token = None;
    for _ in 0..20 {
        match approver_client.login(login.clone()).await {
            Ok(response) => {
                approver_token = Some(response.into_inner().token().to_string());
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    let approver_token =
        approver_token.ok_or_else(|| anyhow::anyhow!("approver cannot sign in"))?;
    let mut approval_id = None;
    for _ in 0..30 {
        let approvals = approver_client
            .list_approvals(authed(api::ListApprovalsRequest::new(), &approver_token))
            .await?
            .into_inner();
        approval_id = approvals
            .approvals()
            .iter()
            .find(|ap| {
                ap.approval_id() == pending.as_str()
                    || (ap.status() == "pending"
                        && ap.hosts().iter().any(|h| h == a.as_str())
                        && ap.can_decide())
            })
            .map(|ap| ap.approval_id().to_string());
        if approval_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let Some(approval_id) = approval_id else {
        lab.freeze(false).await?;
        anyhow::bail!("FAILED: approval request not listed for the approver");
    };
    let mut decide = api::DecideApprovalRequest::new();
    decide.set_command_id(lab.command_id("approve"));
    decide.set_approval_id(approval_id.as_str());
    decide.set_decision("approve");
    decide.set_note("rbcheck");
    approver_client
        .decide_approval(authed(decide, &approver_token))
        .await?;
    let jobs = lab.jobs(&pending, 1, 180).await;
    lab.freeze(false).await?;
    let jobs = jobs?;
    check(
        jobs.values().all(|j| j.state() == "COMPLETED") && lab.flag(&a)? == "approved",
        "freeze: approved by another admin, the runbook ran",
    )?;

    // 11. a runbook schedule on a label selection
    let schedule_id = lab.name("schedule");
    let mut schedule = api::Schedule::new();
    schedule.set_schedule_id(schedule_id.as_str());
    schedule.set_every_seconds(60);
    schedule.set_mode(api::Mode::Apply);
    schedule.set_enabled(true);
    schedule.set_label_selector(format!("{{host=\"{b}\"}}"));
    let mut call = api::RunbookRun::new();
    call.set_name(fix.as_str());
    call.set_inputs_json(inputs("scheduled"));
    schedule.set_runbook(call);
    let mut upsert = api::UpsertScheduleRequest::new();
    upsert.set_command_id(lab.command_id("schedule"));
    upsert.set_schedule(schedule);
    lab.client
        .upsert_schedule(authed(upsert, &lab.token))
        .await?;
    let fired = lab.jobs(&schedule_id, 1, 200).await;
    let mut delete = api::DeleteScheduleRequest::new();
    delete.set_command_id(lab.command_id("unschedule"));
    delete.set_schedule_id(schedule_id.as_str());
    lab.client
        .delete_schedule(authed(delete, &lab.token))
        .await?;
    let fired = fired?;
    check(
        fired
            .values()
            .any(|j| j.state() == "COMPLETED" && j.host_id().to_string() == b)
            && lab.flag(&b)? == "scheduled",
        &format!("schedule: fired on {b}, the runbook ran"),
    )?;

    // 12. a webhook: Alertmanager alert → runbook on the alerting host, once
    //     per cooldown
    let hook_id = lab.name("hook");
    let mut hook = api::Hook::new();
    hook.set_hook_id(hook_id.as_str());
    hook.set_runbook(fix.as_str());
    hook.set_inputs_json(
        serde_json::to_string(&BTreeMap::from([(
            "tag".to_string(),
            HookValue::Field("labels.alertname".into()),
        )]))
        .unwrap(),
    );
    hook.set_format("alertmanager");
    hook.set_label_selector(format!("{{host=~\"{a}|{agent_assess}\"}}"));
    hook.set_cooldown_sec(600);
    hook.set_enabled(true);
    let mut upsert = api::UpsertHookRequest::new();
    upsert.set_command_id(lab.command_id("hook"));
    upsert.set_hook(hook);
    let hook_token = lab
        .client
        .upsert_hook(authed(upsert, &lab.token))
        .await?
        .into_inner()
        .token()
        .to_string();
    let alerts = serde_json::json!({
        "status": "firing",
        "alerts": [
            { "status": "firing", "labels": { "alertname": "hooked", "instance": format!("{agent_assess}:9100") } },
            { "status": "firing", "labels": { "alertname": "hooked", "instance": format!("{b}:9100") } },
        ]
    });
    let (wrong, _) = lab.post_hook(&hook_id, "wrong", &alerts).await?;
    check(wrong == 401, "webhook: a wrong token is refused")?;
    let mut answer = serde_json::Value::Null;
    for _ in 0..30 {
        let (status, body) = lab.post_hook(&hook_id, &hook_token, &alerts).await?;
        answer = body;
        if status == 202 && answer["accepted"] == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    check(
        answer["accepted"] == 1 && answer["ignored"] == 1,
        &format!("webhook: the selected host runs, the other is ignored: {answer}"),
    )?;
    let mut hooked = false;
    for _ in 0..90 {
        if lab.flag(&agent_assess)? == "hooked" {
            hooked = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    check(
        hooked,
        &format!("webhook: {agent_assess} ran the runbook with the alert's label as input"),
    )?;
    let (_, again) = lab.post_hook(&hook_id, &hook_token, &alerts).await?;
    check(
        again["deduplicated"] == 1,
        &format!("webhook: the same window runs once: {again}"),
    )?;
    let mut delete = api::DeleteHookRequest::new();
    delete.set_command_id(lab.command_id("unhook"));
    delete.set_hook_id(hook_id.as_str());
    lab.client.delete_hook(authed(delete, &lab.token)).await?;

    // 13. a Git-sourced runbook (the ansible-demo source's runbooks/)
    let git_doc = format!("runbook:{GIT_SOURCE}:{GIT_RUNBOOK}");
    if lab.catalog_has("runbook", &git_doc).await? {
        let request = run(
            &mut lab,
            "git",
            std::slice::from_ref(&a),
            GIT_RUNBOOK,
            String::new(),
        );
        let jobs = lab.run_and_wait(request, 1).await?;
        let report = lab.report(&jobs[&a]).await?;
        let out = report
            .host_status()
            .and_then(|s| s.runbook())
            .map(|r| {
                r.actions
                    .iter()
                    .map(|a| a.stdout.clone())
                    .collect::<String>()
            })
            .unwrap_or_default();
        check(
            jobs[&a].state() == "COMPLETED" && out.contains("hello from git"),
            &format!("git: {GIT_RUNBOOK} from the Git source ran: {out:?}"),
        )?;
        let clash = lab
            .upsert(CatalogBody::Runbook(RunbookDef {
                source_id: SOURCE.into(),
                runbook: regent_sdk::Runbook::from_yaml(&format!(
                    "Name: {GIT_RUNBOOK}\nFrom: Host\nActions:\n  - Detail: !Command {{ Cmd: 'true' }}\n"
                ))
                .map_err(|e| anyhow::anyhow!("{e:?}"))?,
                description: String::new(),
            }))
            .await
            .err();
        check(
            clash.is_some(),
            &format!(
                "git: the same runbook name from another source is refused ({:?})",
                clash.map(|s| s.message().to_string())
            ),
        )?;
    } else {
        anyhow::bail!(
            "FAILED: {git_doc} not in the catalog (sourcesync, dev/ansible-demo/runbooks/)"
        );
    }

    // 14. clean up (state first: then its runbooks may go)
    lab.delete(&format!("assignment:{SOURCE}:{assignment_name}"))
        .await?;
    lab.delete(&format!("desired_state:{SOURCE}:{state_name}"))
        .await?;
    lab.wait_catalog(
        "desired_state",
        &format!("desired_state:{SOURCE}:{state_name}"),
        false,
    )
    .await?;
    let slow_doc = format!("runbook:{SOURCE}:{slow}");
    let wrong = lab.delete_from(&slow_doc, GIT_SOURCE).await.err();
    check(
        wrong
            .as_ref()
            .is_some_and(|s| s.code() == tonic::Code::InvalidArgument),
        &format!(
            "deleting from another source is refused ({:?})",
            wrong.map(|s| s.message().to_string())
        ),
    )?;
    lab.delete_from(&slow_doc, "").await?;
    lab.wait_catalog("runbook", &slow_doc, false).await?;
    check(
        true,
        "deleting without a source id deletes from the item's own source",
    )?;
    for (name, _) in &runbooks {
        if *name != slow {
            lab.delete(&format!("runbook:{SOURCE}:{name}")).await?;
        }
    }
    for name in [reader, approver] {
        let mut delete = api::DeleteUserRequest::new();
        delete.set_command_id(lab.command_id("deluser"));
        delete.set_name(name.as_str());
        lab.client.delete_user(authed(delete, &lab.token)).await?;
    }
    for host in &all {
        let mut reset = api::ResetRemediationsRequest::new();
        reset.set_command_id(lab.command_id("reset-all"));
        reset.set_host_id(host.as_str());
        reset.set_assignment(assignment.as_str());
        lab.client
            .reset_remediations(authed(reset, &lab.token))
            .await?;
    }
    lab.clear_flags(&all)?;
    println!("every runbook check passed");
    Ok(())
}
