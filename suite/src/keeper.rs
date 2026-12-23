// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper as the suite runs it: in this process, with the local Git
//! host, Argo CD as the GitOps engine, and the platform checks. Their HTTP
//! checks and the canary go through port-forwards, because the cluster's
//! service names do not resolve outside it. The suite approves what the
//! charter sends to ops, and publishes the record after every merge.

use std::time::{Duration, Instant};

use anyhow::bail;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, Gate};
use tenir_keeper::checks::platform::{
    ArgsRolled, InitState, JobState, LiveObject, PodAddress, PolicyRead, PoolState, Probe,
    PullWait, RollState, Workload,
};
use tenir_keeper::checks::probe::{Canary, KubeProbe};
use tenir_keeper::execute::Checker;
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::model::WorkloadKind;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::cluster::Cluster;
use crate::record::publish;

pub struct SuiteProbe<'c> {
    pub kube: KubeProbe,
    pub cluster: &'c Cluster,
    /// Agent Substrate's API as the keeper reaches it, for the checks of a
    /// platform with agents.
    pub api: crate::substrate::Api,
}

impl Probe for SuiteProbe<'_> {
    async fn for_models(
        &self,
        asked: &tenir_cluster::for_models::Asked,
    ) -> Result<tenir_cluster::for_models::Seen, String> {
        self.kube.for_models(asked).await
    }
    async fn lease(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<tenir_keeper::checks::platform::LeaseRead>, String> {
        self.kube.lease(namespace, name).await
    }
    async fn ready_pods(&self, namespace: &str, selector: &str) -> Result<Vec<String>, String> {
        self.kube.ready_pods(namespace, selector).await
    }
    async fn workload(
        &self,
        kind: WorkloadKind,
        namespace: &str,
        name: &str,
    ) -> Result<Option<Workload>, String> {
        self.kube.workload(kind, namespace, name).await
    }
    async fn missing_crds(&self, names: &[String]) -> Result<Vec<String>, String> {
        self.kube.missing_crds(names).await
    }
    async fn trust_bundles(&self, signer: &str) -> Result<usize, String> {
        self.kube.trust_bundles(signer).await
    }
    async fn http(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        let forward = match self
            .cluster
            .port_forward(namespace, &format!("svc/{service}"), port)
        {
            Ok(forward) => forward,
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        let mut answer = Vec::new();
        let ask = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", forward.port))
                .await
                .map_err(|e| e.to_string())?;
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: {service}\r\nConnection: close\r\n\r\n");
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            // The head and the start of the body, which says why a
            // request failed, as the keeper's own probe reads them.
            let mut buffer = [0u8; 1024];
            // It stops at a 200's status line, and at the end of a body of
            // the length the head gives: a forward that keeps its side open
            // is not waited for.
            while answer.len() < 4096 {
                let read = stream.read(&mut buffer).await.map_err(|e| e.to_string())?;
                if read == 0 {
                    break;
                }
                answer.extend_from_slice(&buffer[..read]);
                if tenir_keeper::checks::probe::answer_complete(&answer) {
                    break;
                }
            }
            Ok::<(), String>(())
        };
        let outcome = tokio::time::timeout(Duration::from_secs(10), ask).await;
        Ok(match outcome {
            Ok(Ok(())) => tenir_keeper::checks::probe::http_answer(&answer),
            Ok(Err(why)) => Err(why),
            // What came in the time, from a forward that keeps its side open.
            Err(_) if !answer.is_empty() => tenir_keeper::checks::probe::http_answer(&answer),
            Err(_) => Err("no answer within 10 seconds".into()),
        })
    }
    async fn job(&self, namespace: &str, name: &str) -> Result<Option<JobState>, String> {
        self.kube.job(namespace, name).await
    }
    async fn endpoints(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Vec<PodAddress>, String> {
        self.kube.endpoints(namespace, service, port).await
    }
    /// A pod's address does not route outside the cluster, so the GET goes
    /// through a port-forward to the pod: what the keeper's pod reaches from
    /// its namespace in a cluster.
    async fn http_at(
        &self,
        host: &str,
        pod: &PodAddress,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        // The address names the pod alone; its namespace is the cluster's.
        let selector = format!("metadata.name={}", pod.pod);
        let namespace = self
            .cluster
            .kubectl(&[
                "get",
                "pods",
                "--all-namespaces",
                "--field-selector",
                &selector,
                "-o",
                "jsonpath={.items[0].metadata.namespace}",
            ])
            .map_err(|e| format!("{e:#}"))?;
        let namespace = namespace.trim();
        if namespace.is_empty() {
            return Ok(Err(format!("no pod {} in the cluster", pod.pod)));
        }
        match crate::substrate::pod_get(self.cluster, namespace, &pod.pod, pod.port, host, path)
            .await
        {
            Ok(answer) => Ok(answer),
            Err(e) => Ok(Err(format!("{e:#}"))),
        }
    }
    async fn config_value(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<Option<String>, String> {
        self.kube.config_value(namespace, name, key).await
    }
    async fn deployment_args(
        &self,
        namespace: &str,
        deployment: &str,
        container: &str,
    ) -> Result<Option<ArgsRolled>, String> {
        self.kube
            .deployment_args(namespace, deployment, container)
            .await
    }
    /// As the keeper reads it: with the keeper's own token, through a
    /// port-forward to the API.
    async fn access_policy(&self, atespace: Option<&str>) -> Result<PolicyRead, String> {
        let config = self
            .api
            .config(self.cluster)
            .map_err(|e| format!("{e:#}"))?;
        let probe = KubeProbe {
            reader: self.kube.reader.clone(),
            canary: Canary::new(String::new()),
            substrate: Some(config),
        };
        probe.access_policy(atespace).await
    }
    /// As the keeper reads them: with the keeper's own token, as Agent
    /// Substrate's global viewer, through a port-forward to the API.
    async fn actor_templates(&self, atespace: &str) -> Result<Vec<String>, String> {
        let config = self
            .api
            .config(self.cluster)
            .map_err(|e| format!("{e:#}"))?;
        let probe = KubeProbe {
            reader: self.kube.reader.clone(),
            canary: Canary::new(String::new()),
            substrate: Some(config),
        };
        probe.actor_templates(atespace).await
    }
    /// As the keeper fetches them: over TLS verified by Substrate's
    /// `servicedns` trust bundle alone, for the Service's name.
    async fn issuer_keys(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> Result<Result<usize, String>, String> {
        match crate::substrate::https_get(self.cluster, namespace, service, port, path).await {
            Ok(Ok((200, body))) => Ok(crate::substrate::key_count(&body)),
            Ok(Ok((status, _))) => Ok(Err(format!("answered {status}"))),
            Ok(Err(why)) => Ok(Err(why)),
            Err(e) => Err(format!("{e:#}")),
        }
    }
    async fn init_finished(
        &self,
        namespace: &str,
        selector: &str,
        container: &str,
    ) -> Result<Vec<InitState>, String> {
        self.kube
            .init_finished(namespace, selector, container)
            .await
    }
    async fn bundle_changed(&self, signer: &str) -> Result<Option<jiff::Timestamp>, String> {
        self.kube.bundle_changed(signer).await
    }
    /// As the keeper reads them, with its own account: without these the
    /// door's `pull-secret` passed in suite run 48775606485 saying the door's
    /// account names no pull Secret, which it does.
    async fn account_pull_secrets(
        &self,
        namespace: &str,
        account: &str,
    ) -> Result<Vec<String>, String> {
        self.kube.account_pull_secrets(namespace, account).await
    }
    async fn pull_waits(
        &self,
        namespace: &str,
        selector: Option<&str>,
    ) -> Result<Vec<PullWait>, String> {
        self.kube.pull_waits(namespace, selector).await
    }
    async fn canary(&self) -> Result<Result<String, String>, String> {
        let forward = match self
            .cluster
            .port_forward("ax-system", "svc/ax-server", 8080)
        {
            Ok(forward) => forward,
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        let probe = KubeProbe {
            reader: self.kube.reader.clone(),
            canary: Canary::new(format!("http://127.0.0.1:{}", forward.port)),
            substrate: None,
        };
        probe.canary().await
    }
    async fn objects(&self, namespace: &str) -> Result<Vec<LiveObject>, String> {
        self.kube.objects(namespace).await
    }
    async fn pools(&self, namespace: &str) -> Result<Vec<PoolState>, String> {
        self.kube.pools(namespace).await
    }
    async fn rolls(&self, to: &str) -> Result<Vec<(String, RollState)>, String> {
        self.kube.rolls(to).await
    }
}

/// Asks Argo CD to read the record again now, instead of at its next poll.
fn refresh(cluster: &Cluster) {
    let _ = cluster.kubectl(&[
        "-n",
        "argocd",
        "annotate",
        "applications.argoproj.io",
        "--all",
        "argocd.argoproj.io/refresh=normal",
        "--overwrite",
    ]);
}

/// The titles of the changes the keeper opened, and of those the suite
/// approved as ops, since a scenario last checked them.
static SEEN: std::sync::Mutex<(Vec<String>, Vec<String>)> =
    std::sync::Mutex::new((Vec::new(), Vec::new()));

fn seen() -> std::sync::MutexGuard<'static, (Vec<String>, Vec<String>)> {
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Forgets what was opened and approved, as a scenario starts.
pub fn forget() {
    *seen() = (Vec::new(), Vec::new());
    held().clear();
}

/// Each distinct hold for the session drivers the keeper gave as its status,
/// with the runner's time it was first seen, in its own words.
static HELD: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn held() -> std::sync::MutexGuard<'static, Vec<(String, String)>> {
    HELD.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The keeper's holds for the session drivers since a scenario last asked:
/// when each was first seen, and what the keeper said.
pub fn held_for_drivers() -> Vec<(String, String)> {
    std::mem::take(&mut *held())
}

/// Whether the changes that waited for ops are the ones the scenario says,
/// by `needs`: each change it opened that `needs` names was approved as ops,
/// and none other was.
pub fn waited_for_ops(needs: &dyn Fn(&str) -> bool) -> anyhow::Result<()> {
    let (opened, approved) = std::mem::take(&mut *seen());
    compare(&opened, &approved, needs)?;
    println!("  waited for ops, as the scenario says: {approved:?}");
    Ok(())
}

/// None of `titles` waited for ops, whatever else did, since a scenario
/// last checked: each is Tenir's alone.
pub fn none_waited_for_ops(titles: &[&str]) -> anyhow::Result<()> {
    let (_, approved) = std::mem::take(&mut *seen());
    let waited: Vec<&String> = approved
        .iter()
        .filter(|t| titles.contains(&t.as_str()))
        .collect();
    anyhow::ensure!(
        waited.is_empty(),
        "these waited for ops, and are Tenir's alone: {waited:?}"
    );
    println!("  waited for ops: {approved:?}; none of {titles:?}");
    Ok(())
}

fn compare(
    opened: &[String],
    approved: &[String],
    needs: &dyn Fn(&str) -> bool,
) -> anyhow::Result<()> {
    let unasked: Vec<&String> = opened
        .iter()
        .filter(|t| needs(t) && !approved.contains(t))
        .collect();
    let unexpected: Vec<&String> = approved.iter().filter(|t| !needs(t)).collect();
    anyhow::ensure!(
        unasked.is_empty() && unexpected.is_empty(),
        "which changes waited for ops is not what the scenario says: these did not wait {unasked:?}, these waited and should not {unexpected:?}"
    );
    Ok(())
}

/// What a failed step's change says, while the cluster still shows it: the
/// questions of the decisions it opens, which carry the checks' evidence,
/// the pods that are not running, why the scheduler leaves the pending ones,
/// and the last lines of the failed ones' logs. Its undo, once merged, takes
/// the step's objects away, and the scenario's record ends with it.
async fn why_a_step_failed<G, C>(
    keeper: &Keeper<LocalHost, GitDir, G, C>,
    cluster: &Cluster,
    change: u64,
) where
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    use tenir_githost::GitHost;
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    if let Ok(status) = keeper.host.change(&reference).await
        && let Ok((record, _)) =
            tenir_record::Snapshot::from_git(keeper.host.repository(), &status.head.0)
    {
        for decision in record.decisions.values().filter(|d| d.is_open()) {
            println!("    the decision: {}", decision.question);
        }
    }
    if let Ok(pods) = cluster.kubectl(&[
        "get",
        "pods",
        "-A",
        "--field-selector=status.phase!=Running,status.phase!=Succeeded",
    ]) {
        println!(
            "    pods not running:\n      {}",
            pods.trim().replace('\n', "\n      ")
        );
    }
    // Why the scheduler left a pod pending, such as too little CPU.
    if let Ok(pending) = cluster.kubectl(&[
        "get",
        "pods",
        "-A",
        "--field-selector=status.phase=Pending",
        "-o",
        "jsonpath={range .items[*]}{.metadata.namespace}/{.metadata.name}: {.status.conditions[?(@.type==\"PodScheduled\")].message}{\"\\n\"}{end}",
    ]) && !pending.trim().is_empty()
    {
        println!(
            "    why pods are pending:\n      {}",
            pending.trim().replace('\n', "\n      ")
        );
        // And what each node's pods ask for already, pod by pod.
        if let Ok(nodes) = cluster.kubectl(&["describe", "nodes"]) {
            let mut lines = nodes.lines();
            while lines.any(|l| l.starts_with("Non-terminated Pods:")) {
                let block: Vec<&str> = lines
                    .by_ref()
                    .take_while(|l| !l.starts_with("Events:"))
                    .collect();
                println!("    requests on a node:\n    {}", block.join("\n    "));
            }
        }
    }
    // What a failed pod said last, such as an install Job's try: the log is
    // all that tells why, and the undo deletes the pod.
    if let Ok(failed) = cluster.kubectl(&[
        "get",
        "pods",
        "-A",
        "--field-selector=status.phase=Failed",
        "-o",
        "jsonpath={range .items[*]}{.metadata.namespace} {.metadata.name}{\"\\n\"}{end}",
    ]) {
        for (namespace, name) in failed.lines().filter_map(|l| l.split_once(' ')) {
            let log = cluster
                .kubectl(&[
                    "-n",
                    namespace,
                    "logs",
                    name,
                    "--all-containers",
                    "--tail=40",
                ])
                .unwrap_or_else(|e| format!("no log: {e}"));
            println!(
                "    the log of {namespace}/{name}, its last 40 lines:\n      {}",
                log.trim().replace('\n', "\n      ")
            );
        }
    }
}

/// One tick and the suite's answer to it: a change that waits for ops is
/// approved as `ops`, and a merge is published to the cluster's Git server.
/// Gives the status and whether the keeper now waits on something outside
/// the record, so that the next tick can wait a little.
pub async fn tick_once<G, C>(
    keeper: &Keeper<LocalHost, GitDir, G, C>,
    cluster: &Cluster,
    ops: &str,
) -> anyhow::Result<(Status, bool)>
where
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    let status = keeper.tick().await;
    let pause = match &status {
        Status::Idle { .. } => false,
        Status::Opened { change, title } => {
            println!("  opened #{change}: {title}");
            seen().0.push(title.clone());
            if title.ends_with("failed its checks") {
                why_a_step_failed(keeper, cluster, *change).await;
            }
            false
        }
        Status::Waiting {
            change,
            title,
            gate: Gate::Pending,
        } => {
            keeper.host.approve(
                &ChangeRef {
                    number: *change,
                    branch: String::new(),
                },
                ops,
            )?;
            let mut seen = seen();
            if !seen.1.contains(title) {
                seen.1.push(title.clone());
            }
            println!("  approved #{change} as {ops}: {title}");
            false
        }
        Status::Waiting {
            gate: Gate::Passed, ..
        } => false,
        Status::Rebuilt { change, title } => {
            println!("  built #{change} again on main's head: {title}");
            false
        }
        Status::Waiting {
            title,
            gate: Gate::Failed { summary },
            ..
        } => bail!("the gate failed \"{title}\":\n{summary}"),
        Status::Merged { change, revision } => {
            publish(keeper.host.repository(), cluster)?;
            refresh(cluster);
            println!("  merged #{change} at {revision} and published it");
            false
        }
        Status::Applying { .. }
        | Status::Checking { .. }
        | Status::Materialising { .. }
        | Status::Proving { .. } => true,
        // A step that restarts the pool's workers waits until every team's
        // session driver leads: the keeper goes on by itself once they do.
        Status::AwaitingDrivers { step, why, .. } => {
            let said = format!("{step}: {why}");
            let mut held = held();
            if !held.iter().any(|(_, s)| *s == said) {
                println!("  held for the session drivers: {said}");
                held.push((jiff::Timestamp::now().to_string(), said));
            }
            true
        }
        Status::Failed { .. } => true,
        Status::HeldBack { component } => bail!("{component} is held back by a decision"),
        Status::Declined { title, .. } => bail!("\"{title}\" was declined"),
        other => bail!("unexpected: {other:?}"),
    };
    Ok((status, pause))
}

/// Ticks the keeper until it has nothing left to do. Changes that wait for
/// ops are approved as `ops`; every merge is published to the cluster's Git
/// server. Returns the titles of the pull requests the keeper opened.
pub async fn drive<G, C>(
    keeper: &Keeper<LocalHost, GitDir, G, C>,
    cluster: &Cluster,
    ops: &str,
    timeout: Duration,
) -> anyhow::Result<Vec<String>>
where
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    drive_watched(keeper, cluster, ops, timeout, stall()).await
}

/// How long [`drive`] lets the keeper's status stay the same: without end,
/// unless TENIR_SUITE_STALL gives the seconds, as a release's acceptance does,
/// where a build that stands still would hold up the scenarios after it.
fn stall() -> Option<Duration> {
    let seconds = std::env::var("TENIR_SUITE_STALL").ok()?.parse().ok()?;
    Some(Duration::from_secs(seconds))
}

/// [`drive`], which also fails when the keeper's status has not changed for
/// `stall`: a check that waits on what will not come fails in minutes, not
/// at the overall limit. The failure names the last status.
pub async fn drive_watched<G, C>(
    keeper: &Keeper<LocalHost, GitDir, G, C>,
    cluster: &Cluster,
    ops: &str,
    timeout: Duration,
    stall: Option<Duration>,
) -> anyhow::Result<Vec<String>>
where
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    drive_until(keeper, cluster, ops, timeout, stall, &|_| false, false)
        .await
        .map(|(opened, _)| opened)
}

/// [`drive_watched`], until the keeper is idle or a status of it meets
/// `until`: the changes it opened, and whether `until` was met, in which
/// case the keeper is not driven past that tick. With `settled`, one idle
/// tick is not enough: the keeper must read as idle on two ticks in a row,
/// with the pause between ticks, so that a keeper idle between two steps of
/// its own is not taken for one with nothing left to do.
pub async fn drive_until<G, C>(
    keeper: &Keeper<LocalHost, GitDir, G, C>,
    cluster: &Cluster,
    ops: &str,
    timeout: Duration,
    stall: Option<Duration>,
    until: &(dyn Fn(&Status) -> bool + Sync),
    settled: bool,
) -> anyhow::Result<(Vec<String>, bool)>
where
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    let started = Instant::now();
    let mut opened = Vec::new();
    let mut failures = 0;
    let mut idle_before = false;
    let mut last = String::new();
    let mut since = Instant::now();
    loop {
        let (status, pause) = tick_once(keeper, cluster, ops).await?;
        let shown = format!("{status:?}");
        if let Status::Opened { title, .. } = &status {
            opened.push(title.clone());
        }
        if until(&status) {
            return Ok((opened, true));
        }
        let idle = matches!(status, Status::Idle { .. });
        if idle && (!settled || idle_before) {
            return Ok((opened, false));
        }
        if idle {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        idle_before = idle;
        match &status {
            Status::Idle { .. } => {}
            Status::Opened { .. } => {}
            Status::Failed { error } => {
                failures += 1;
                if failures > 5 {
                    bail!("the keeper failed five times; last: {error}");
                }
            }
            _ => {}
        }
        if shown != last {
            if pause {
                println!("  {shown}");
            }
            since = Instant::now();
        }
        last = shown;
        if started.elapsed() > timeout {
            bail!(
                "the keeper did not finish within {}s; last: {last}",
                timeout.as_secs()
            );
        }
        if let Some(stall) = stall.filter(|s| since.elapsed() > *s) {
            bail!(
                "the keeper's status has not changed for {}s (the limit of one status); last: {last}",
                stall.as_secs()
            );
        }
        if pause {
            tokio::time::sleep(between_ticks(&status)).await;
        }
    }
}

/// How long [`drive`] waits before the next tick. While the keeper waits on
/// the cluster, for Argo CD to apply a revision, a check to pass or an image
/// to be wrapped, it looks again soon: each look reads the record and the
/// cluster, and changes nothing. After a failure it waits longer, so that
/// the five failures it allows span most of a minute.
fn between_ticks(status: &Status) -> Duration {
    match status {
        Status::Failed { .. } => Duration::from_secs(10),
        _ => Duration::from_secs(2),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tenir_keeper::Status;

    use super::{between_ticks, compare};

    #[test]
    fn a_wait_on_the_cluster_looks_again_sooner_than_a_failure() {
        let applying = Status::Applying {
            revision: "abc".into(),
            why: "not applied yet".into(),
        };
        let failed = Status::Failed {
            error: "the API is down".into(),
        };
        assert_eq!(between_ticks(&applying), Duration::from_secs(2));
        // Five failures in a row still span most of a minute.
        assert_eq!(between_ticks(&failed) * 5, Duration::from_secs(50));
    }

    #[test]
    fn a_scenario_says_which_changes_wait_for_ops() {
        let opened = [
            "Install ax: the server step".to_owned(),
            "Install ax: done".to_owned(),
        ];
        let approved = ["Install ax: the server step".to_owned()];
        let steps = |t: &str| t.starts_with("Install ") && !t.ends_with(": done");
        assert!(compare(&opened, &approved, &steps).is_ok());
        // One that should have waited, and did not.
        assert!(compare(&opened, &[], &steps).is_err());
        // One that waited, and should not have.
        assert!(compare(&opened, &approved, &|_| false).is_err());
    }
}
