// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The platform checks: control planes ready, free workers in the pool, a
//! canary task that starts in a sandbox, snapshot storage that answers,
//! installed versions equal to the packs', and nothing in Tenir's namespaces
//! that the record does not explain. A step is proved by the pack checks it
//! names; the platform row runs every installed component's checks.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use serde_json::Value;
use tenir_packs::model::{PlatformCheck, PlatformCheckKind, Step, WorkloadKind};
use tenir_packs::render::door;
use tenir_packs::{Index, Pack, render};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::layout::RecordPath;
use tenir_record::platform::Component;
use tenir_record::{Name, Snapshot};

use crate::adopt::Found;
use crate::execute::Checker;
use crate::now;

const MANAGED_BY: &str = "app.kubernetes.io/managed-by";

/// Objects a component makes at run time without an owner reference, by
/// the kind of object that makes them: Agent Substrate's controller gives
/// each worker pool's namespace the `ateworker` service account.
const MADE_BY: &[(&str, &str, &str)] = &[("WorkerPool", "ServiceAccount", "ateworker")];

/// A workload's replicas and the images it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub wanted: i64,
    pub ready: i64,
    pub images: Vec<String>,
    /// For each container, the seconds of its native `preStop` sleep. A
    /// container without one is not listed.
    pub pre_stop_sleeps: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Complete,
    /// It ended failed and is not tried again.
    Failed {
        why: String,
        /// How many tries failed.
        tries: u32,
        /// The end of the last failed try's log, when its pod's status holds it.
        last: Option<String>,
    },
    /// It has not ended: a try runs, or the next one is yet to start.
    Running {
        /// How many tries have failed so far, of `tries` in all.
        failed: u32,
        tries: u32,
        /// What its tries have, all together, from its start.
        limit: Duration,
        /// Whether that time is up.
        late: bool,
        last: Option<String>,
    },
}

/// The roles of an access policy, each with its members.
pub type Bindings = Vec<(String, Vec<String>)>;

/// An object found in one of Tenir's namespaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveObject {
    pub kind: String,
    pub name: String,
    /// Another object owns it, so that one explains it.
    pub owned: bool,
    pub labels: BTreeMap<String, String>,
}

/// A pod behind a Service's port, as its endpoint names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PodAddress {
    /// The pod's name, or its address when the endpoint names no pod.
    pub pod: String,
    pub address: String,
    /// The pod's own port behind the Service's.
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolState {
    pub name: String,
    pub wanted: i64,
    pub ready: i64,
    /// Sandbox classes that do not resolve to a sandbox configuration.
    pub unresolved: Vec<String>,
}

/// How far the workers behind a pool have moved to the pool's template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollState {
    /// Every worker runs the template, and no old one is left.
    Done { workers: i64 },
    /// Kubernetes says that the roll failed.
    Failed { why: String },
    Rolling {
        why: String,
        /// What a roll has, from its start.
        limit: Duration,
        /// Whether that time is up.
        late: bool,
    },
}

/// What the checks look at. Each answer is an error when the cluster could
/// not be asked, which makes the check unknown rather than failed.
pub trait Probe {
    fn workload(
        &self,
        kind: WorkloadKind,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<Workload>, String>> + Send;
    /// The custom resource definitions among these that do not exist.
    fn missing_crds(
        &self,
        names: &[String],
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send;
    /// How many trust bundles the signer publishes.
    fn trust_bundles(&self, signer: &str) -> impl Future<Output = Result<usize, String>> + Send;
    /// The HTTP status of a GET, or why no answer came.
    fn http(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> impl Future<Output = Result<Result<u16, String>, String>> + Send;
    /// Every pod behind a Service's port, from the endpoint slices that the
    /// cluster's own endpoint slice controller made for it, but the ones
    /// that are terminating; none when the Service is not there.
    fn endpoints(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> impl Future<Output = Result<Vec<PodAddress>, String>> + Send {
        let _ = (namespace, service, port);
        async { Err("this probe reads no endpoints".to_owned()) }
    }
    /// The HTTP status and the body of a GET to one pod, with `host` as the
    /// request's host, or why no answer came.
    fn http_at(
        &self,
        host: &str,
        pod: &PodAddress,
        path: &str,
    ) -> impl Future<Output = Result<Result<(u16, String), String>, String>> + Send {
        let _ = (host, pod, path);
        async { Err("this probe reaches no pod".to_owned()) }
    }
    /// A key of a ConfigMap as the cluster has it, or nothing when the
    /// ConfigMap or the key is not there.
    fn config_value(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        let _ = (namespace, name, key);
        async { Err("this probe reads no ConfigMap".to_owned()) }
    }
    /// The arguments of one container of a Deployment, or nothing when the
    /// Deployment or the container is not there.
    fn container_args(
        &self,
        namespace: &str,
        deployment: &str,
        container: &str,
    ) -> impl Future<Output = Result<Option<Vec<String>>, String>> + Send {
        let _ = (namespace, deployment, container);
        async { Err("this probe reads no Deployment's arguments".to_owned()) }
    }
    /// Agent Substrate's access policy, the global one or an atespace's, as
    /// its roles and their members, or nothing when it has none.
    fn access_policy(
        &self,
        atespace: Option<&str>,
    ) -> impl Future<Output = Result<Option<Bindings>, String>> + Send {
        let _ = atespace;
        async { Err("this probe has no access to Agent Substrate's API".to_owned()) }
    }
    /// How many keys the JSON Web Key Set at an HTTPS address holds, with
    /// the certificate verified by Agent Substrate's trust bundle, or why no
    /// set came.
    fn issuer_keys(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> impl Future<Output = Result<Result<usize, String>, String>> + Send {
        let _ = (namespace, service, port, path);
        async { Err("this probe has no Agent Substrate trust bundle".to_owned()) }
    }
    /// When the init container `container` of each pod that `selector` names
    /// ended, by pod name: none for a pod whose init container has not.
    fn init_finished(
        &self,
        namespace: &str,
        selector: &str,
        container: &str,
    ) -> impl Future<Output = Result<Vec<(String, Option<jiff::Timestamp>)>, String>> + Send {
        let _ = (namespace, selector, container);
        async { Err("this probe reads no pods' init containers".to_owned()) }
    }
    /// When the signer's trust bundles last changed, or nothing when it
    /// publishes none.
    fn bundle_changed(
        &self,
        signer: &str,
    ) -> impl Future<Output = Result<Option<jiff::Timestamp>, String>> + Send {
        let _ = signer;
        async { Err("this probe reads no trust bundle's age".to_owned()) }
    }
    fn job(
        &self,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<JobState>, String>> + Send;
    /// Starts a task in a sandbox and deletes it: what happened, or why it did not start.
    fn canary(&self) -> impl Future<Output = Result<Result<String, String>, String>> + Send;
    /// The objects in a namespace that someone could have put there.
    fn objects(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Vec<LiveObject>, String>> + Send;
    fn pools(&self, namespace: &str)
    -> impl Future<Output = Result<Vec<PoolState>, String>> + Send;
    /// Each worker pool that Tenir rolls with a pack, as `namespace/name`,
    /// and its roll. `to` is the pack and the release the pools roll to.
    fn rolls(
        &self,
        to: &str,
    ) -> impl Future<Output = Result<Vec<(String, RollState)>, String>> + Send;
}

pub struct PlatformChecks<P> {
    pub probe: P,
    /// How many times a step's check that does not pass yet is looked at, and how far apart.
    pub attempts: u32,
    pub pause: Duration,
}

impl<P> PlatformChecks<P> {
    pub fn new(probe: P) -> Self {
        Self {
            probe,
            attempts: 12,
            pause: Duration::from_secs(5),
        }
    }
}

fn record(
    name: impl Into<String>,
    result: CheckResult,
    evidence: impl Into<String>,
) -> CheckRecord {
    CheckRecord {
        name: name.into(),
        result,
        at: now(),
        evidence: evidence.into(),
    }
}

/// What a Job's state proves. A Job that has not ended is unknown while its
/// tries have time left, so that the keeper waits for it, and failed after.
fn job_record(name: String, namespace: &str, job: &str, state: &JobState) -> CheckRecord {
    let job = format!("Job {namespace}/{job}");
    let said = |last: &Option<String>| {
        last.as_deref()
            .map(|text| format!(". The last failed try said: `{text}`"))
            .unwrap_or_default()
    };
    match state {
        JobState::Complete => record(name, CheckResult::Passed, format!("{job} completed")),
        JobState::Failed { why, tries, last } => record(
            name,
            CheckResult::Failed,
            format!(
                "{job} failed after {tries} {}: {why}{}",
                if *tries == 1 { "try" } else { "tries" },
                said(last)
            ),
        ),
        JobState::Running {
            failed,
            tries,
            limit,
            late,
            last,
        } => {
            let minutes = limit.as_secs() / 60;
            let so_far = if *failed == 0 {
                String::new()
            } else {
                format!(": {failed} of its {tries} tries failed{}", said(last))
            };
            if *late {
                record(
                    name,
                    CheckResult::Failed,
                    format!("{job} has not completed within {minutes}m of its start{so_far}"),
                )
            } else {
                record(
                    name,
                    CheckResult::Unknown,
                    format!("{job} has not completed, and has {minutes}m from its start{so_far}"),
                )
            }
        }
    }
}

/// What the worker pools' rolls prove. A roll that has not ended is unknown
/// while it has time left, so that the keeper waits for it, and failed after.
fn rolls_record(name: String, to: &str, rolls: &[(String, RollState)]) -> CheckRecord {
    let mut result = CheckResult::Passed;
    let mut said = Vec::new();
    for (pool, state) in rolls {
        let (found, text) = match state {
            RollState::Done { workers } => (
                CheckResult::Passed,
                format!(
                    "{workers} of {workers} workers run the template for {to}, and no old one is left"
                ),
            ),
            RollState::Failed { why } => (CheckResult::Failed, why.clone()),
            RollState::Rolling { why, limit, late } => {
                let minutes = limit.as_secs() / 60;
                if *late {
                    (
                        CheckResult::Failed,
                        format!("{why}, and the {minutes}m from the roll's start are up"),
                    )
                } else {
                    (
                        CheckResult::Unknown,
                        format!("{why}, and the roll has {minutes}m from its start"),
                    )
                }
            }
        };
        result = match (result, found) {
            (CheckResult::Failed, _) | (_, CheckResult::Failed) => CheckResult::Failed,
            (CheckResult::Passed, CheckResult::Passed) => CheckResult::Passed,
            _ => CheckResult::Unknown,
        };
        said.push(format!("WorkerPool {pool}: {text}"));
    }
    if said.is_empty() {
        return record(
            name,
            CheckResult::Failed,
            format!("no worker pool's template names what it rolled for, so none rolled to {to}"),
        );
    }
    record(name, result, said.join("; "))
}

fn digest(image: &str) -> Option<&str> {
    image.split_once('@').map(|(_, digest)| digest)
}

impl<P: Probe + Sync> PlatformChecks<P> {
    /// A step's check, looked at again while it does not pass. A failure
    /// can be a component that is still starting, so the last look counts.
    pub async fn run(&self, check: &PlatformCheck) -> CheckRecord {
        let mut last = self.once(check).await.0;
        for _ in 1..self.attempts.max(1) {
            if last.result == CheckResult::Passed {
                break;
            }
            tokio::time::sleep(self.pause).await;
            last = self.once(check).await.0;
        }
        last
    }

    /// One look at a check, without looking again.
    pub async fn look(&self, check: &PlatformCheck) -> CheckRecord {
        self.once(check).await.0
    }

    /// One look at a check, with the images of the workload it looked at.
    async fn once(&self, check: &PlatformCheck) -> (CheckRecord, Vec<String>) {
        use CheckResult::{Failed, Passed, Unknown};
        let name = check.id.to_string();
        match &check.check {
            PlatformCheckKind::Ready {
                kind,
                namespace,
                name: workload,
            } => {
                let what = format!("{kind:?} {namespace}/{workload}");
                match self.probe.workload(*kind, namespace, workload).await {
                    Ok(Some(w)) if w.wanted > 0 && w.ready >= w.wanted => (
                        record(
                            name,
                            Passed,
                            format!("{what}: {} of {} ready", w.ready, w.wanted),
                        ),
                        w.images,
                    ),
                    Ok(Some(w)) => (
                        record(
                            name,
                            Failed,
                            format!("{what}: {} of {} ready", w.ready, w.wanted),
                        ),
                        w.images,
                    ),
                    Ok(None) => (
                        record(name, Failed, format!("{what} does not exist")),
                        Vec::new(),
                    ),
                    Err(e) => (record(name, Unknown, e), Vec::new()),
                }
            }
            PlatformCheckKind::Crds(names) => (
                match self.probe.missing_crds(names).await {
                    Ok(missing) if missing.is_empty() => {
                        record(name, Passed, format!("{} exist", names.join(", ")))
                    }
                    Ok(missing) => {
                        record(name, Failed, format!("{} do not exist", missing.join(", ")))
                    }
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::TrustBundles { signer } => (
                match self.probe.trust_bundles(signer).await {
                    Ok(0) => record(name, Failed, format!("{signer} publishes no trust bundle")),
                    Ok(n) => record(
                        name,
                        Passed,
                        format!("{signer} publishes {n} trust bundle(s)"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::Http {
                namespace,
                service,
                port,
                path,
            } => {
                let url = format!("http://{service}.{namespace}.svc:{port}{path}");
                (
                    match self.probe.http(namespace, service, *port, path).await {
                        Ok(Ok(200)) => record(name, Passed, format!("{url} answered 200")),
                        Ok(Ok(code)) => record(name, Failed, format!("{url} answered {code}")),
                        Ok(Err(why)) => {
                            record(name, Failed, format!("{url} did not answer: {why}"))
                        }
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::RoutesHeld {
                namespace,
                service,
                port,
                path,
                loaded,
                config_map,
                key,
            } => (
                match self.probe.config_value(namespace, config_map, key).await {
                    Ok(Some(version)) if !version.trim().is_empty() => {
                        self.held(
                            name,
                            namespace,
                            service,
                            *port,
                            path,
                            loaded,
                            config_map,
                            key,
                            version.trim(),
                        )
                        .await
                    }
                    Ok(_) => record(
                        name,
                        Failed,
                        format!("ConfigMap {namespace}/{config_map} has no {key}"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::JobComplete {
                namespace,
                name: job,
            } => (
                match self.probe.job(namespace, job).await {
                    Ok(Some(state)) => job_record(name, namespace, job, &state),
                    Ok(None) => record(
                        name,
                        Failed,
                        format!("Job {namespace}/{job} does not exist"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::PoolsRolled { to } => (
                match self.probe.rolls(to).await {
                    Ok(rolls) => rolls_record(name, to, &rolls),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::PreStopSleep {
                namespace,
                deployment,
                container,
                seconds,
            } => {
                let what = format!("Deployment {namespace}/{deployment}, container {container}");
                let Ok(wanted) = seconds.parse::<i64>() else {
                    return (
                        record(
                            name,
                            Failed,
                            format!("{what}: {seconds:?} is not a number of seconds"),
                        ),
                        Vec::new(),
                    );
                };
                (
                    match self
                        .probe
                        .workload(WorkloadKind::Deployment, namespace, deployment)
                        .await
                    {
                        Ok(Some(w)) => match w.pre_stop_sleeps.get(container) {
                            Some(held) if *held >= wanted => record(
                                name,
                                Passed,
                                format!("{what} holds SIGTERM back for {held} s"),
                            ),
                            Some(held) => record(
                                name,
                                Failed,
                                format!(
                                    "{what} holds SIGTERM back for {held} s, and {wanted} s are asked for"
                                ),
                            ),
                            None => record(
                                name,
                                Failed,
                                format!(
                                    "{what} has no preStop sleep: a worker's process gets SIGTERM before its sessions are suspended"
                                ),
                            ),
                        },
                        Ok(None) => record(name, Failed, format!("{what} does not exist")),
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::ArgumentList {
                namespace,
                deployment,
                container,
                flag,
                values,
            } => {
                let what = format!("Deployment {namespace}/{deployment}, container {container}");
                (
                    match self
                        .probe
                        .container_args(namespace, deployment, container)
                        .await
                    {
                        Ok(Some(args)) => {
                            let prefix = format!("{flag}=");
                            let held: BTreeSet<String> = args
                                .iter()
                                .filter_map(|a| a.strip_prefix(&prefix))
                                .flat_map(|list| list.split(','))
                                .map(|v| v.trim().to_owned())
                                .filter(|v| !v.is_empty())
                                .collect();
                            let wanted = list_of(values);
                            let (missing, extra) = (&wanted - &held, &held - &wanted);
                            if missing.is_empty() && extra.is_empty() {
                                record(
                                    name,
                                    Passed,
                                    format!(
                                        "{what}: {flag} lists the {} rendered values, no more",
                                        wanted.len()
                                    ),
                                )
                            } else {
                                record(
                                    name,
                                    Failed,
                                    format!("{what}: {flag} {}", difference(&missing, &extra)),
                                )
                            }
                        }
                        Ok(None) => record(name, Failed, format!("{what} does not exist")),
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::AccessPolicies {
                global,
                atespaces,
                atespace,
            } => {
                let mut asked = vec![(
                    None,
                    "the global policy".to_owned(),
                    wanted_policy(global, None),
                )];
                for team in list_of(atespaces) {
                    let wanted = wanted_policy(atespace, Some(&team));
                    asked.push((
                        Some(team.clone()),
                        format!("atespace {team}'s policy"),
                        wanted,
                    ));
                }
                let mut differs = Vec::new();
                let mut unread = Vec::new();
                for (which, what, wanted) in &asked {
                    match self.probe.access_policy(which.as_deref()).await {
                        Ok(Some(held)) => {
                            if let Some(diff) = policy_difference(wanted, &policy_of(&held)) {
                                differs.push(format!("{what} {diff}"));
                            }
                        }
                        Ok(None) => differs.push(format!("{what} does not exist")),
                        Err(e) => unread.push(e),
                    }
                }
                (
                    if let Some(first) = unread.first() {
                        record(name, Unknown, first.clone())
                    } else if differs.is_empty() {
                        record(
                            name,
                            Passed,
                            format!(
                                "{} access polic{} equal the rendered ones",
                                asked.len(),
                                if asked.len() == 1 { "y" } else { "ies" }
                            ),
                        )
                    } else {
                        record(name, Failed, differs.join("; "))
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::IssuerKeys {
                namespace,
                service,
                port,
                path,
            } => {
                let url = format!("https://{service}.{namespace}.svc:{port}{path}");
                (
                    match self
                        .probe
                        .issuer_keys(namespace, service, *port, path)
                        .await
                    {
                        Ok(Ok(0)) => record(name, Failed, format!("{url} answered with no key")),
                        Ok(Ok(n)) => record(
                            name,
                            Passed,
                            format!(
                                "{url} answered with {n} key(s), verified by Agent Substrate's trust bundle"
                            ),
                        ),
                        Ok(Err(why)) => {
                            record(name, Failed, format!("{url} did not answer: {why}"))
                        }
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::BundleMerged {
                namespace,
                selector,
                init_container,
                signer,
            } => {
                let what = format!("the pods of {selector} in {namespace}");
                let changed = self.probe.bundle_changed(signer).await;
                let merged = self
                    .probe
                    .init_finished(namespace, selector, init_container)
                    .await;
                (
                    match (changed, merged) {
                        (Err(e), _) | (_, Err(e)) => record(name, Unknown, e),
                        (Ok(None), _) => {
                            record(name, Failed, format!("{signer} publishes no trust bundle"))
                        }
                        (_, Ok(pods)) if pods.is_empty() => {
                            record(name, Failed, format!("{what}: there is none"))
                        }
                        (Ok(Some(changed)), Ok(pods)) => {
                            let unfinished: Vec<&str> = pods
                                .iter()
                                .filter(|(_, at)| at.is_none())
                                .map(|(pod, _)| pod.as_str())
                                .collect();
                            let stale: Vec<String> = pods
                                .iter()
                                .filter_map(|(pod, at)| {
                                    at.filter(|at| *at < changed)
                                        .map(|at| format!("{pod} merged it at {at}"))
                                })
                                .collect();
                            if !stale.is_empty() {
                                record(
                                    name,
                                    Failed,
                                    format!(
                                        "{signer}'s trust bundle changed at {changed}, and {}: restart {}, so that its init container {init_container} merges the current bundle, or its calls to a server with a certificate of that signer fail",
                                        stale.join(", "),
                                        if stale.len() == 1 {
                                            "that pod"
                                        } else {
                                            "those pods"
                                        },
                                    ),
                                )
                            } else if !unfinished.is_empty() {
                                record(
                                    name,
                                    Unknown,
                                    format!(
                                        "{}: {init_container} has not ended yet",
                                        unfinished.join(", ")
                                    ),
                                )
                            } else {
                                record(
                                    name,
                                    Passed,
                                    format!(
                                        "{what} merged {signer}'s trust bundle after it last changed, at {changed}"
                                    ),
                                )
                            }
                        }
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::CanaryTask => (
                match self.probe.canary().await {
                    Ok(Ok(evidence)) => record(name, Passed, evidence),
                    Ok(Err(why)) => record(name, Failed, why),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
        }
    }

    /// Whether every pod behind a Service's port holds `version`: each
    /// answers 200 on `<path><version>`, and its answer on `loaded` names
    /// `version` for both of Envoy's readouts of the files it applied whole,
    /// its listeners and its clusters. A look through the Service reaches
    /// one pod, so each pod is asked at its own address; one pod that does
    /// not hold the version fails the check, and the evidence says which pod
    /// and which file of it is behind.
    #[allow(clippy::too_many_arguments)]
    async fn held(
        &self,
        name: String,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
        loaded: &str,
        config_map: &str,
        key: &str,
        version: &str,
    ) -> CheckRecord {
        use CheckResult::{Failed, Passed, Unknown};
        let at = format!("{path}{version}");
        let behind = format!("Service {namespace}/{service}'s port {port}");
        let pods = match self.probe.endpoints(namespace, service, port).await {
            Ok(pods) => pods,
            Err(e) => return record(name, Unknown, e),
        };
        if pods.is_empty() {
            return record(
                name,
                Failed,
                format!("no pod is behind {behind}, so none holds {config_map}'s {key}, {version}"),
            );
        }
        let host = format!("{service}.{namespace}.svc");
        let (mut holding, mut not, mut unknown) = (Vec::new(), Vec::new(), None);
        for pod in &pods {
            let at_pod = |path: &str| format!("{} ({}:{}{path})", pod.pod, pod.address, pod.port);
            match self.probe.http_at(&host, pod, &at).await {
                Ok(Ok((200, _))) => {}
                Ok(Ok((code, _))) => {
                    not.push(format!("{} answered {code}", at_pod(&at)));
                    continue;
                }
                Ok(Err(why)) => {
                    not.push(format!("{} did not answer: {why}", at_pod(&at)));
                    continue;
                }
                Err(e) => {
                    unknown = Some(e);
                    continue;
                }
            }
            let body = match self.probe.http_at(&host, pod, loaded).await {
                Ok(Ok((200, body))) => body,
                Ok(Ok((code, _))) => {
                    not.push(format!("{} answered {code}", at_pod(loaded)));
                    continue;
                }
                Ok(Err(why)) => {
                    not.push(format!("{} did not answer: {why}", at_pod(loaded)));
                    continue;
                }
                Err(e) => {
                    unknown = Some(e);
                    continue;
                }
            };
            let files: Vec<String> = [
                (door::LISTENERS_READOUT, "listeners"),
                (door::CLUSTERS_READOUT, "clusters"),
            ]
            .into_iter()
            .filter_map(|(readout, file)| match readout_value(&body, readout) {
                Some(applied) if applied == version => None,
                Some("") => Some(format!(
                    "its Envoy applied no {file} file whole ({readout} is empty)"
                )),
                Some(applied) => Some(format!(
                    "the last {file} file its Envoy applied whole is {applied}, not {version} ({readout})"
                )),
                None => Some(format!("its answer names no {readout}")),
            })
            .collect();
            if files.is_empty() {
                holding.push(pod.pod.clone());
            } else {
                not.push(format!("{}: {}", at_pod(loaded), files.join("; ")));
            }
        }
        if !not.is_empty() {
            record(
                name,
                Failed,
                format!(
                    "{} of the {} pods behind {behind} {} {config_map}'s {key}, {version}: {}",
                    not.len(),
                    pods.len(),
                    if not.len() == 1 {
                        "does not hold"
                    } else {
                        "do not hold"
                    },
                    not.join("; ")
                ),
            )
        } else if let Some(e) = unknown {
            record(name, Unknown, e)
        } else {
            record(
                name,
                Passed,
                format!(
                    "each of the {} pods behind {behind} answered 200 on {at}, and its Envoy applied the listeners and clusters of {version} whole ({loaded}): {} hold {config_map}'s {key}",
                    pods.len(),
                    holding.join(", ")
                ),
            )
        }
    }

    /// The platform row, for the cluster's platform as the record has it.
    /// A component under change is proved by its steps instead, and a Job or
    /// a roll of the worker pools proves only the step that ran it, so none
    /// of them is looked at here.
    pub async fn platform(
        &self,
        record_: &Snapshot,
        cluster: &Name,
        packs: &Index,
    ) -> Vec<CheckRecord> {
        let Some(platform) = record_.platforms.get(cluster) else {
            return Vec::new();
        };
        let pinned: BTreeSet<&str> = platform
            .components
            .iter()
            .filter_map(|c| packs.get(c.pack.as_str()))
            .flat_map(|pack| pack.images.values())
            .filter_map(|image| digest(image.as_str()))
            .collect();
        // Tenir's own image, which no pack pins (the `tenir` pack has no
        // `images`): a Tenir release moves it, as the platform's `tenir`
        // component names it. It belongs in two places alone, and is taken
        // as pinned there and nowhere else ([`runs_tenir`]).
        let tenir = tenir_packs::render::door::tenir_image(platform, packs);
        let mut out = Vec::new();
        let mut canary = None;
        for component in platform.components.iter().filter(|c| c.change.is_none()) {
            let Some(pack) = packs.get(component.pack.as_str()) else {
                out.push(record(
                    format!("{}/versions", component.name),
                    CheckResult::Failed,
                    format!("this release carries no {} pack", component.pack),
                ));
                continue;
            };
            let checks = match render::checks(cluster, component, pack) {
                Ok(checks) => checks,
                Err(errors) => {
                    let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                    out.push(record(
                        format!("{}/checks", component.name),
                        CheckResult::Failed,
                        errors.join("; "),
                    ));
                    continue;
                }
            };
            let mut foreign = Vec::new();
            for check in &checks {
                // What this platform has nothing to ask of: no agent, no
                // viewer role, no team's atespace.
                if !check.asked() {
                    continue;
                }
                match check.check {
                    PlatformCheckKind::JobComplete { .. }
                    | PlatformCheckKind::PoolsRolled { .. } => continue,
                    PlatformCheckKind::CanaryTask => {
                        canary.get_or_insert_with(|| check.clone());
                        continue;
                    }
                    // A hook that nothing asks for is not looked for.
                    PlatformCheckKind::PreStopSleep { ref seconds, .. } if seconds.is_empty() => {
                        continue;
                    }
                    _ => {}
                }
                let (mut found, images) = self.once(check).await;
                found.name = format!("{}/{}", component.name, check.id);
                out.push(found);
                if let PlatformCheckKind::Ready {
                    kind,
                    namespace,
                    name,
                } = &check.check
                {
                    let own = runs_tenir(pack, *kind, name);
                    foreign.extend(
                        images
                            .into_iter()
                            .filter(|image| {
                                !(own && *image == tenir)
                                    && digest(image).is_none_or(|d| !pinned.contains(d))
                            })
                            .map(|image| format!("{namespace}/{name} runs {image}")),
                    );
                }
            }
            out.push(versions(component, pack, &foreign));
            if pack.name.as_str() == "worker-pool" {
                out.push(self.pools(component, pack, cluster).await);
            }
        }
        if let Some(check) = canary {
            let (mut found, _) = self.once(&check).await;
            found.name = "canary-task".into();
            out.push(found);
        }
        out.push(self.unexplained(record_, cluster).await);
        out
    }

    async fn pools(&self, component: &Component, pack: &Pack, cluster: &Name) -> CheckRecord {
        let name = format!("{}/free-workers", component.name);
        let namespace = render::checks(cluster, component, pack)
            .ok()
            .and_then(|checks| {
                checks.into_iter().find_map(|c| match c.check {
                    PlatformCheckKind::Ready { namespace, .. } => Some(namespace),
                    _ => None,
                })
            })
            .unwrap_or_else(|| component.name.to_string());
        match self.probe.pools(&namespace).await {
            Err(e) => record(name, CheckResult::Unknown, e),
            Ok(pools) => {
                let pool = pools.iter().find(|p| p.name == component.name.as_str());
                match pool {
                    None => record(
                        name,
                        CheckResult::Failed,
                        format!("no worker pool {namespace}/{}", component.name),
                    ),
                    Some(p) if !p.unresolved.is_empty() => record(
                        name,
                        CheckResult::Failed,
                        format!("sandbox classes {} do not resolve", p.unresolved.join(", ")),
                    ),
                    Some(p) if p.ready == 0 => record(
                        name,
                        CheckResult::Failed,
                        format!("none of {} workers is ready", p.wanted),
                    ),
                    Some(p) => record(
                        name,
                        CheckResult::Passed,
                        format!("{} of {} workers ready", p.ready, p.wanted),
                    ),
                }
            }
        }
    }

    /// Objects in Tenir's namespaces, the ones the generated tree creates
    /// with Tenir's label, that the tree does not explain. Secrets are not
    /// looked at: the keeper holds no right to read them.
    pub async fn unexplained(&self, record_: &Snapshot, cluster: &Name) -> CheckRecord {
        let name = "unexplained-objects";
        let tree = Tree::of(record_, cluster);
        if tree.namespaces.is_empty() {
            return record(
                name,
                CheckResult::Passed,
                "the generated tree creates no namespace of Tenir's yet",
            );
        }
        let mut found = Vec::new();
        for namespace in &tree.namespaces {
            let objects = match self.probe.objects(namespace).await {
                Ok(objects) => objects,
                Err(e) => return record(name, CheckResult::Unknown, e),
            };
            found.extend(
                objects
                    .iter()
                    .filter(|o| !tree.explains(namespace, o))
                    .map(|o| format!("{} {namespace}/{}", o.kind, o.name)),
            );
        }
        if found.is_empty() {
            record(
                name,
                CheckResult::Passed,
                format!(
                    "everything in {} is in the record (Secrets are not read)",
                    tree.namespaces
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        } else {
            let more = found.len().saturating_sub(10);
            found.truncate(10);
            let mut evidence = format!("not in the record: {}", found.join(", "));
            if more > 0 {
                evidence.push_str(&format!(", and {more} more"));
            }
            record(name, CheckResult::Failed, evidence)
        }
    }
}

/// The values of a comma-separated list, as a set.
fn list_of(text: &str) -> BTreeSet<String> {
    text.split(',')
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

/// Roles and the set of their members. A role with no member is no role,
/// and a role named twice holds both lists, since neither order nor
/// repetition means anything to a policy.
type Policy = BTreeMap<String, BTreeSet<String>>;

fn policy_of(bindings: &[(String, Vec<String>)]) -> Policy {
    let mut policy = Policy::new();
    for (role, members) in bindings {
        let members: BTreeSet<String> = members
            .iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        if !members.is_empty() {
            policy.entry(role.clone()).or_default().extend(members);
        }
    }
    policy
}

/// The policy a pack renders: its bindings, with `{atespace}` in the
/// members filled in for the atespace's own.
fn wanted_policy(bindings: &[tenir_packs::model::PolicyBinding], atespace: Option<&str>) -> Policy {
    let bindings: Vec<(String, Vec<String>)> = bindings
        .iter()
        .map(|b| {
            let members = match atespace {
                Some(name) => b.members.replace("{atespace}", name),
                None => b.members.clone(),
            };
            (b.role.clone(), list_of(&members).into_iter().collect())
        })
        .collect();
    policy_of(&bindings)
}

/// What differs between a rendered policy and the one Agent Substrate
/// holds, in words, or nothing when they are equal.
fn policy_difference(wanted: &Policy, held: &Policy) -> Option<String> {
    let mut parts = Vec::new();
    for role in wanted.keys().chain(held.keys()).collect::<BTreeSet<_>>() {
        let empty = BTreeSet::new();
        let (w, h) = (
            wanted.get(role).unwrap_or(&empty),
            held.get(role).unwrap_or(&empty),
        );
        let (missing, extra) = (w - h, h - w);
        if !missing.is_empty() || !extra.is_empty() {
            parts.push(format!("role {role}: {}", difference(&missing, &extra)));
        }
    }
    (!parts.is_empty()).then(|| format!("differs: {}", parts.join("; ")))
}

/// What a set lacks and what it has too much of, in words.
fn difference(missing: &BTreeSet<String>, extra: &BTreeSet<String>) -> String {
    let mut parts = Vec::new();
    if !missing.is_empty() {
        parts.push(format!(
            "lacks {}",
            missing.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !extra.is_empty() {
        parts.push(format!(
            "has {} more than rendered",
            extra.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    parts.join("; ")
}

/// The value of one of Envoy's readouts in an answer of its statistics in
/// text, a line `<readout>: "<value>"`; nothing when no line names it.
fn readout_value<'a>(body: &'a str, readout: &str) -> Option<&'a str> {
    body.lines().find_map(|line| {
        let value = line.trim().strip_prefix(readout)?.strip_prefix(": ")?;
        Some(value.trim_matches('"'))
    })
}

/// Whether a workload that a pack's `ready` check names is one of the two
/// places Tenir's own image belongs: a Deployment of the `tenir` component
/// (the keeper), and the door's Deployment, whose key relay runs it (design
/// 19.4). Tenir's image in any other component's workload is an image no
/// pack pins, as any other image in the door's pod is.
fn runs_tenir(pack: &Pack, kind: WorkloadKind, name: &str) -> bool {
    kind == WorkloadKind::Deployment
        && match pack.name.as_str() {
            "tenir" => true,
            "door" => name == tenir_packs::render::door::DEPLOYMENT,
            _ => false,
        }
}

fn versions(component: &Component, pack: &Pack, foreign: &[String]) -> CheckRecord {
    let name = format!("{}/versions", component.name);
    let pinned = pack.pin.version();
    if component.version != pinned {
        return record(
            name,
            CheckResult::Failed,
            format!(
                "platform.yaml has {}, and the pack pins {pinned}",
                component.version
            ),
        );
    }
    if !foreign.is_empty() {
        return record(
            name,
            CheckResult::Failed,
            format!("images no installed pack pins: {}", foreign.join(", ")),
        );
    }
    record(
        name,
        CheckResult::Passed,
        format!("{pinned}, and every image it runs is one the packs pin"),
    )
}

/// What the generated tree puts in Tenir's namespaces.
struct Tree {
    namespaces: BTreeSet<String>,
    /// (namespace, kind, name)
    objects: BTreeSet<(String, String, String)>,
    /// (namespace, claim template, StatefulSet)
    claims: Vec<(String, String, String)>,
}

impl Tree {
    fn of(record: &Snapshot, cluster: &Name) -> Self {
        let mut tree = Tree {
            namespaces: BTreeSet::new(),
            objects: BTreeSet::new(),
            claims: Vec::new(),
        };
        for (path, bytes) in &record.files {
            let Ok(parsed @ RecordPath::Generated { .. }) = RecordPath::parse(path) else {
                continue;
            };
            if parsed.cluster() != Some(cluster) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(bytes) else {
                continue;
            };
            for document in text.split("\n---") {
                let Ok(object) = serde_saphyr::from_str::<Value>(document) else {
                    continue;
                };
                let field = |path: &[&str]| {
                    let mut value = &object;
                    for key in path {
                        value = &value[*key];
                    }
                    value.as_str().map(str::to_owned)
                };
                let (Some(kind), Some(name)) = (field(&["kind"]), field(&["metadata", "name"]))
                else {
                    continue;
                };
                if kind == "Namespace" {
                    if field(&["metadata", "labels", MANAGED_BY]).as_deref() == Some("tenir") {
                        tree.namespaces.insert(name);
                    }
                    continue;
                }
                let Some(namespace) = field(&["metadata", "namespace"]) else {
                    continue;
                };
                if kind == "StatefulSet"
                    && let Some(templates) = object["spec"]["volumeClaimTemplates"].as_array()
                {
                    for template in templates {
                        if let Some(claim) = template["metadata"]["name"].as_str() {
                            tree.claims
                                .push((namespace.clone(), claim.to_owned(), name.clone()));
                        }
                    }
                }
                tree.objects.insert((namespace, kind, name));
            }
        }
        tree
    }

    fn explains(&self, namespace: &str, object: &LiveObject) -> bool {
        if object.owned || object.labels.get(MANAGED_BY).map(String::as_str) == Some("tenir") {
            return true;
        }
        let kubernetes_own = matches!(
            (object.kind.as_str(), object.name.as_str()),
            ("ServiceAccount", "default") | ("ConfigMap", "kube-root-ca.crt")
        );
        if kubernetes_own {
            return true;
        }
        if object.kind == "PersistentVolumeClaim"
            && self.claims.iter().any(|(ns, claim, set)| {
                ns == namespace
                    && object
                        .name
                        .strip_prefix(&format!("{claim}-{set}-"))
                        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
        {
            return true;
        }
        let made = MADE_BY.iter().any(|(maker, kind, name)| {
            object.kind == *kind
                && object.name == *name
                && self
                    .objects
                    .iter()
                    .any(|(ns, k, _)| ns == namespace && k == maker)
        });
        made || self.objects.contains(&(
            namespace.to_owned(),
            object.kind.clone(),
            object.name.clone(),
        ))
    }
}

impl<P: Probe + Sync> Checker for PlatformChecks<P> {
    async fn check(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let checks = match render::checks(cluster, component, pack) {
            Ok(checks) => checks,
            Err(errors) => {
                let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                return vec![record("checks", CheckResult::Failed, errors.join("; "))];
            }
        };
        let mut out = Vec::new();
        for id in &step.checks {
            match checks.iter().find(|c| &c.id == id) {
                // Asks nothing here, and leaves no record of it.
                Some(check) if !check.asked() => {}
                Some(check) => out.push(self.run(check).await),
                None => out.push(record(
                    id.to_string(),
                    CheckResult::Failed,
                    format!("{id} is not one of the {} pack's checks", pack.name),
                )),
            }
        }
        out
    }

    async fn tried(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let checks = render::checks(cluster, component, pack).unwrap_or_default();
        let mut out = Vec::new();
        for check in checks.iter().filter(|c| step.checks.contains(&c.id)) {
            if let PlatformCheckKind::JobComplete { namespace, name } = &check.check
                && let Ok(Some(state)) = self.probe.job(namespace, name).await
                && match &state {
                    JobState::Complete => false,
                    JobState::Failed { .. } => true,
                    JobState::Running { failed, .. } => *failed > 0,
                }
            {
                out.push(job_record(check.id.to_string(), namespace, name, &state));
            }
        }
        out
    }

    /// An Agent Substrate at the pack's release is adoptable, with the
    /// install's checks as evidence; one at another release, or an AX that
    /// the record does not hold, is foreign.
    async fn survey(&self, cluster: &Name, component: &Component, pack: &Pack) -> Found {
        let filled = render::checks(cluster, component, pack).unwrap_or_default();
        let ready = |id: &str| {
            filled
                .iter()
                .find_map(|c| match (&c.check, c.id.as_str() == id) {
                    (
                        PlatformCheckKind::Ready {
                            namespace, name, ..
                        },
                        true,
                    ) => Some((namespace.clone(), name.clone())),
                    _ => None,
                })
        };
        match pack.name.as_str() {
            "agent-substrate" => {
                let Some((namespace, name)) = ready("api-server") else {
                    return Found::Nothing;
                };
                let Ok(Some(found)) = self
                    .probe
                    .workload(WorkloadKind::Deployment, &namespace, &name)
                    .await
                else {
                    return Found::Nothing;
                };
                let release = found.images.iter().find_map(|image| {
                    let tag = image.split('@').next()?.rsplit_once(':')?.1;
                    image.contains("/ateapi:").then(|| tag.to_owned())
                });
                let pinned = pack.pin.version();
                match release {
                    Some(release) if release == pinned => {
                        let install = pack
                            .steps
                            .install
                            .iter()
                            .find(|s| s.id.as_str() == "install");
                        let mut evidence = Vec::new();
                        for id in install.map(|s| s.checks.as_slice()).unwrap_or_default() {
                            if let Some(check) = filled.iter().find(|c| &c.id == id)
                                && !matches!(check.check, PlatformCheckKind::JobComplete { .. })
                            {
                                evidence.push(self.look(check).await);
                            }
                        }
                        Found::Adoptable { evidence }
                    }
                    Some(release) => Found::Foreign {
                        difference: format!(
                            "Agent Substrate {release} runs in {namespace}, and this release's pack pins {pinned}"
                        ),
                    },
                    None => Found::Foreign {
                        difference: format!(
                            "{namespace}/{name} runs {}, which is not Agent Substrate's API server image",
                            found.images.join(", ")
                        ),
                    },
                }
            }
            "ax" => {
                let Some((namespace, name)) = ready("server") else {
                    return Found::Nothing;
                };
                match self
                    .probe
                    .workload(WorkloadKind::Deployment, &namespace, &name)
                    .await
                {
                    Ok(Some(found)) => Found::Foreign {
                        difference: format!(
                            "an AX that Tenir did not build runs in {namespace}: {}",
                            found.images.join(", ")
                        ),
                    },
                    _ => Found::Nothing,
                }
            }
            _ => Found::Nothing,
        }
    }
}
