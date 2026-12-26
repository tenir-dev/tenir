// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use tenir_cluster::for_models::{Seen, Served, There};
use tenir_keeper::checks::platform::{
    ArgsRolled, Bindings, InitState, JobState, LeaseRead, LiveObject, PlatformChecks, PodAddress,
    PolicyRead, PoolState, Probe, PullWait, RollState, Workload,
};
use tenir_keeper::checks::probe::waiting_to_pull;
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::{Inputs, plan};
use tenir_packs::Index;
use tenir_packs::model::WorkloadKind;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::platform::Parameter;
use tenir_record::{Name, Snapshot};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The lab record after the build: Agent Substrate, the worker pool and AX,
/// with their generated tree.
fn built(packs: &Index) -> Snapshot {
    built_from(packs, "lab")
}

/// The same for another record tree, from an empty platform.
fn built_from(packs: &Index, tree: &str) -> Snapshot {
    built_with(packs, tree, &[])
}

/// The same, with the components that ops set the keeper up to carry.
fn built_with(packs: &Index, tree: &str, also: &[&str]) -> Snapshot {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(tree);
    let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record.platforms.get_mut(&lab()).unwrap().components.clear();
    let inputs = Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: also.iter().map(|a| (*a).to_owned()).collect(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    let planned = plan(&record, &lab(), packs, &inputs);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    for p in planned.components {
        platform.components.push(p.component);
    }
    let tree = render(&record, &lab(), packs, &ArgoCd).unwrap();
    for (path, bytes) in tree.files {
        record.files.insert(path.to_string(), bytes);
    }
    record
}

/// A cluster where everything the build makes is there and ready, with
/// the images the packs pin, unless a test changes it.
struct Fake {
    /// The Leases there are, by namespace and name, and whether their
    /// holder writes each again before every read: a holder that renews.
    leases: BTreeMap<(String, String), (LeaseRead, bool)>,
    /// How many times a Lease was read, which a renewing holder's version
    /// follows.
    lease_reads: std::sync::atomic::AtomicU64,
    /// The Leases cannot be read, while everything else can.
    leases_unreadable: bool,
    /// The ready pods by namespace, where not `session-driver-0` alone.
    ready_pods: BTreeMap<String, Vec<String>>,
    /// Deployments with fewer ready replicas than wanted, by namespace and
    /// name: how many are ready.
    ready: BTreeMap<(String, String), i64>,
    images: BTreeMap<(String, String), Vec<String>>,
    missing: BTreeSet<(String, String)>,
    /// The custom resource definitions the cluster does not have.
    missing_kinds: BTreeSet<String>,
    for_models: Seen,
    /// What a GET answers, by path, where not 200: the status and the body.
    answers: BTreeMap<String, (u16, String)>,
    extra: Vec<(String, LiveObject)>,
    unreachable: bool,
    canary_fails: bool,
    /// What every Job is found at.
    job: JobState,
    /// The worker pools that roll, and how far each is.
    rolls: Vec<(String, RollState)>,
    /// The native `preStop` sleeps of a worker's container, by container.
    sleeps: BTreeMap<String, i64>,
    /// The keys of the cluster's ConfigMaps, by namespace and name.
    config: BTreeMap<(String, String, String), String>,
    /// The arguments of the router's container in its Deployment's template;
    /// none: the Deployment is not there.
    router_args: Option<Vec<String>>,
    /// The router's pods, each with its container's arguments; none: two
    /// pods that run the template's.
    router_pods: Option<Vec<(String, Option<Vec<String>>)>>,
    /// Why the router's roll is not done, if it is not.
    router_rolling: Option<String>,
    /// What Kubernetes said of a router's roll past its progress deadline.
    router_stalled: Option<String>,
    /// Agent Substrate's policies, by atespace (none for the global one).
    policies: BTreeMap<Option<String>, Bindings>,
    /// Whether Agent Substrate's API refuses the keeper every read.
    refused: bool,
    /// What the issuer's key set holds, or why it did not answer.
    issuer: Result<usize, String>,
    /// When the `servicedns` trust bundle last changed.
    bundle_changed: Option<jiff::Timestamp>,
    /// The egress pods, and when each one's init container ended.
    egress_pods: Vec<(String, Option<jiff::Timestamp>)>,
    /// When every egress pod started; none: a minute ago.
    egress_started: Option<jiff::Timestamp>,
    /// The pods behind the door's status Service.
    pods: Vec<DoorPod>,
    /// The pull Secrets that ServiceAccounts name, by namespace and account.
    pull_secrets: BTreeMap<(String, String), Vec<String>>,
    /// The pods of a namespace as Kubernetes gives them, read for their
    /// pulls by the probe's own reading, after the label selector.
    namespace_pods: BTreeMap<String, Vec<Pod>>,
    /// The label selectors the pods were listed with.
    listed: Mutex<Vec<(String, Option<String>)>>,
    asked: Mutex<Vec<String>>,
}

/// A pod of the door, with the version of the door's files it holds: it
/// answers 200 on `/routes/<routes>` alone, and its Envoy's readouts of the
/// listeners and clusters it applied whole on `/loaded`.
#[derive(Clone)]
struct DoorPod {
    name: String,
    routes: String,
    listeners: String,
    clusters: String,
    /// What it answers on `/loaded` instead of its two readouts.
    loaded: Option<(u16, String)>,
}

impl DoorPod {
    fn holding(name: &str, version: &str) -> Self {
        DoorPod {
            name: name.to_owned(),
            routes: version.to_owned(),
            listeners: version.to_owned(),
            clusters: version.to_owned(),
            loaded: None,
        }
    }
}

impl Fake {
    fn healthy(packs: &Index) -> Self {
        let pinned =
            |pack: &str, image: &str| packs.get(pack).unwrap().images[image].as_str().to_owned();
        let mut images = BTreeMap::new();
        for (ns, name, pack, image) in [
            (
                "ate-system",
                "ate-api-server",
                "agent-substrate",
                "apiServer",
            ),
            (
                "ate-system",
                "ate-controller",
                "agent-substrate",
                "controller",
            ),
            (
                "ate-system",
                "ate-idp-server",
                "agent-substrate",
                "idpServer",
            ),
            ("ate-system", "atenet-router", "agent-substrate", "atenet"),
            (
                "ate-system",
                "atenet-egress",
                "agent-substrate",
                "envoyDataplane",
            ),
            (
                "ate-system",
                "k8s-credential-provider",
                "agent-substrate",
                "credentialProvider",
            ),
            ("ate-system", "postgres", "agent-substrate", "database"),
            ("ate-system", "atelet", "agent-substrate", "atelet"),
            ("ax-system", "ax-postgres", "ax", "postgres"),
            ("ax-system", "ax-server", "ax", "server"),
            ("tenir-workers", "tenir-workers", "worker-pool", "worker"),
        ] {
            images.insert((ns.to_owned(), name.to_owned()), vec![pinned(pack, image)]);
        }
        Fake {
            missing_kinds: BTreeSet::new(),
            for_models: nothing_for_models(),
            leases: BTreeMap::new(),
            lease_reads: std::sync::atomic::AtomicU64::new(0),
            leases_unreadable: false,
            ready_pods: BTreeMap::new(),
            ready: BTreeMap::new(),
            images,
            missing: BTreeSet::new(),
            answers: BTreeMap::new(),
            extra: Vec::new(),
            unreachable: false,
            canary_fails: false,
            job: JobState::Complete,
            rolls: vec![(
                "tenir-workers/tenir-workers".into(),
                RollState::Done { workers: 2 },
            )],
            sleeps: BTreeMap::new(),
            config: BTreeMap::new(),
            router_args: Some(vec![
                "router".into(),
                "--mode=ingress".into(),
                "--ingress-client-ca-file=/run/podidentity.podcert.ate.dev/trust-bundle.pem".into(),
            ]),
            router_pods: None,
            router_rolling: None,
            router_stalled: None,
            policies: BTreeMap::new(),
            refused: false,
            issuer: Ok(2),
            bundle_changed: Some("2026-12-01T00:00:00Z".parse().unwrap()),
            egress_pods: vec![
                (
                    "atenet-egress-a".into(),
                    Some("2026-12-02T00:00:00Z".parse().unwrap()),
                ),
                (
                    "atenet-egress-b".into(),
                    Some("2026-12-02T00:01:00Z".parse().unwrap()),
                ),
            ],
            egress_started: None,
            pods: Vec::new(),
            pull_secrets: BTreeMap::new(),
            namespace_pods: BTreeMap::new(),
            listed: Mutex::new(Vec::new()),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// The same, for a record with agents: the router lists what the record
    /// renders and the policies hold what the record renders.
    fn with_agents(packs: &Index, record: &Snapshot) -> Self {
        let mut fake = Self::healthy(packs);
        let substrate = record.platforms[&lab()]
            .component("agent-substrate")
            .unwrap();
        let text = |name: &str| match substrate.parameters.get(name) {
            Some(Parameter::Text(t)) => t.clone(),
            other => panic!("{name}: {other:?}"),
        };
        let members = |name: &str| -> Vec<String> {
            text(name)
                .split(',')
                .filter(|m| !m.is_empty())
                .map(|m| format!("user:{m}"))
                .collect()
        };
        fake.router_args.as_mut().unwrap().push(format!(
            "--ingress-allowed-spiffe-ids={}",
            text("routerIdentities")
        ));
        fake.policies.insert(
            None,
            vec![
                ("viewer".into(), members("globalViewers")),
                ("owner".into(), members("globalOwners")),
            ],
        );
        for team in text("agentTeams").split(',').filter(|t| !t.is_empty()) {
            fake.policies.insert(
                Some(team.to_owned()),
                vec![(
                    "editor".into(),
                    vec![format!(
                        "user:system:serviceaccount:tenir-runs-{team}:session-driver"
                    )],
                )],
            );
        }
        fake
    }
}

impl Probe for Fake {
    async fn workload(
        &self,
        _: WorkloadKind,
        namespace: &str,
        name: &str,
    ) -> Result<Option<Workload>, String> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("{namespace}/{name}"));
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        let key = (namespace.to_owned(), name.to_owned());
        if self.missing.contains(&key) {
            return Ok(None);
        }
        Ok(Some(Workload {
            wanted: 1,
            ready: self.ready.get(&key).copied().unwrap_or(1),
            images: self.images.get(&key).cloned().unwrap_or_default(),
            pre_stop_sleeps: if name == "tenir-workers" {
                self.sleeps.clone()
            } else {
                BTreeMap::new()
            },
        }))
    }
    async fn ready_pods(&self, namespace: &str, _: &str) -> Result<Vec<String>, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        Ok(self
            .ready_pods
            .get(namespace)
            .cloned()
            .unwrap_or_else(|| vec!["session-driver-0".into()]))
    }
    async fn lease(&self, namespace: &str, name: &str) -> Result<Option<LeaseRead>, String> {
        if self.unreachable || self.leases_unreadable {
            return Err("the API server did not answer".into());
        }
        let n = self
            .lease_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self
            .leases
            .get(&(namespace.to_owned(), name.to_owned()))
            .map(|(read, renews)| {
                let mut read = read.clone();
                if *renews {
                    read.version = format!("{}-{n}", read.version);
                }
                read
            }))
    }
    async fn for_models(
        &self,
        _: &tenir_cluster::for_models::Asked,
    ) -> Result<tenir_cluster::for_models::Seen, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        Ok(self.for_models.clone())
    }
    async fn missing_crds(&self, names: &[String]) -> Result<Vec<String>, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        Ok(names
            .iter()
            .filter(|name| self.missing_kinds.contains(*name))
            .cloned()
            .collect())
    }
    async fn account_pull_secrets(
        &self,
        namespace: &str,
        account: &str,
    ) -> Result<Vec<String>, String> {
        Ok(self
            .pull_secrets
            .get(&(namespace.to_owned(), account.to_owned()))
            .cloned()
            .unwrap_or_default())
    }
    async fn pull_waits(
        &self,
        namespace: &str,
        selector: Option<&str>,
    ) -> Result<Vec<PullWait>, String> {
        self.listed
            .lock()
            .unwrap()
            .push((namespace.to_owned(), selector.map(str::to_owned)));
        let pods: Vec<Pod> = self
            .namespace_pods
            .get(namespace)
            .into_iter()
            .flatten()
            .filter(|pod| {
                selector.is_none_or(|selector| {
                    let (key, value) = selector.split_once('=').unwrap();
                    pod.metadata
                        .labels
                        .as_ref()
                        .and_then(|l| l.get(key))
                        .is_some_and(|v| v == value)
                })
            })
            .cloned()
            .collect();
        Ok(waiting_to_pull(&pods))
    }
    async fn trust_bundles(&self, _: &str) -> Result<usize, String> {
        Ok(1)
    }
    async fn http(
        &self,
        namespace: &str,
        service: &str,
        _: u16,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        let key = (namespace.to_owned(), service.to_owned());
        Ok(if self.missing.contains(&key) {
            Err("connection refused".into())
        } else {
            Ok(self
                .answers
                .get(path)
                .cloned()
                .unwrap_or_else(|| (200, String::new())))
        })
    }
    async fn endpoints(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Vec<PodAddress>, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        assert!(["tenir-door", "tenir-models"].contains(&namespace));
        assert_eq!((service, port), ("door-status", 8090));
        Ok(self
            .pods
            .iter()
            .enumerate()
            .map(|(i, pod)| PodAddress {
                pod: pod.name.clone(),
                address: format!("10.0.0.{}", i + 1),
                port: 8090,
            })
            .collect())
    }
    async fn http_at(
        &self,
        host: &str,
        pod: &PodAddress,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        assert!(
            ["door-status.tenir-door.svc", "door-status.tenir-models.svc"].contains(&host),
            "{host}"
        );
        let held = self
            .pods
            .iter()
            .find(|p| p.name == pod.pod)
            .expect("a pod the endpoints named");
        if path == "/loaded" {
            if let Some(answer) = &held.loaded {
                return Ok(Ok(answer.clone()));
            }
            return Ok(Ok((
                200,
                format!(
                    "cluster_manager.cds.version_text: \"{}\"\nlistener_manager.lds.version_text: \"{}\"\n",
                    held.clusters, held.listeners
                ),
            )));
        }
        Ok(Ok(if path.strip_prefix("/routes/") == Some(&held.routes) {
            (200, "serving\n".to_owned())
        } else {
            (404, "not these routes\n".to_owned())
        }))
    }
    async fn config_value(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<Option<String>, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        Ok(self
            .config
            .get(&(namespace.to_owned(), name.to_owned(), key.to_owned()))
            .cloned())
    }
    async fn deployment_args(
        &self,
        _: &str,
        deployment: &str,
        container: &str,
    ) -> Result<Option<ArgsRolled>, String> {
        if self.unreachable {
            return Err("the API server did not answer".into());
        }
        assert_eq!((deployment, container), ("atenet-router", "atenet-router"));
        Ok(self.router_args.clone().map(|args| ArgsRolled {
            template: Some(args.clone()),
            pods: self.router_pods.clone().unwrap_or_else(|| {
                vec![
                    ("atenet-router-5c8d-a".into(), Some(args.clone())),
                    ("atenet-router-5c8d-b".into(), Some(args)),
                ]
            }),
            rolling: self.router_rolling.clone(),
            stalled: self.router_stalled.clone(),
        }))
    }
    async fn access_policy(&self, atespace: Option<&str>) -> Result<PolicyRead, String> {
        if self.unreachable {
            return Err("Agent Substrate's API did not answer".into());
        }
        if self.refused {
            return Ok(PolicyRead::Refused(
                "permission denied: viewer on the policy".into(),
            ));
        }
        Ok(self
            .policies
            .get(&atespace.map(str::to_owned))
            .cloned()
            .map_or(PolicyRead::Missing, PolicyRead::Found))
    }
    async fn issuer_keys(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> Result<Result<usize, String>, String> {
        assert_eq!(
            (namespace, service, port, path),
            ("ate-system", "idp", 443, "/openid/v1/jwks")
        );
        Ok(self.issuer.clone())
    }
    async fn init_finished(
        &self,
        namespace: &str,
        selector: &str,
        container: &str,
    ) -> Result<Vec<InitState>, String> {
        assert_eq!(
            (namespace, selector, container),
            ("ate-system", "app=atenet-egress", "merge-upstream-ca")
        );
        let started = self.egress_started.unwrap_or_else(|| {
            jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_secs(60))
                .unwrap()
        });
        Ok(self
            .egress_pods
            .iter()
            .map(|(pod, ended)| InitState {
                pod: pod.clone(),
                started: Some(started),
                ended: *ended,
            })
            .collect())
    }
    async fn bundle_changed(&self, signer: &str) -> Result<Option<jiff::Timestamp>, String> {
        assert_eq!(signer, "servicedns.podcert.ate.dev/identity");
        Ok(self.bundle_changed)
    }
    async fn job(&self, _: &str, _: &str) -> Result<Option<JobState>, String> {
        Ok(Some(self.job.clone()))
    }
    async fn canary(&self) -> Result<Result<String, String>, String> {
        Ok(if self.canary_fails {
            Err("the canary task did not start within 180s: Queued".into())
        } else {
            Ok("task default/tenir-canary-1 started in a sandbox as actor a-1 after 4s".into())
        })
    }
    async fn objects(&self, namespace: &str) -> Result<Vec<LiveObject>, String> {
        let object = |kind: &str, name: &str, owned: bool| LiveObject {
            kind: kind.into(),
            name: name.into(),
            owned,
            labels: BTreeMap::new(),
        };
        let mut out = vec![
            object("ServiceAccount", "default", false),
            object("ConfigMap", "kube-root-ca.crt", false),
            object("Pod", &format!("{namespace}-abc12"), true),
        ];
        if namespace == "tenir-workers" {
            out.push(object("ServiceAccount", "ateworker", false));
        }
        if namespace == "ax-system" {
            out.push(object("StatefulSet", "ax-postgres", false));
            out.push(object("Deployment", "ax-server", false));
            out.push(object("PersistentVolumeClaim", "data-ax-postgres-0", false));
            out.push(LiveObject {
                kind: "Job".into(),
                name: "tenir-wrap-1".into(),
                owned: false,
                labels: BTreeMap::from([("app.kubernetes.io/managed-by".into(), "tenir".into())]),
            });
        }
        out.extend(
            self.extra
                .iter()
                .filter(|(ns, _)| ns == namespace)
                .map(|(_, o)| o.clone()),
        );
        Ok(out)
    }
    async fn pools(&self, namespace: &str) -> Result<Vec<PoolState>, String> {
        Ok(vec![PoolState {
            name: namespace.to_owned(),
            wanted: 2,
            ready: 2,
            unresolved: Vec::new(),
        }])
    }
    async fn rolls(&self, to: &str) -> Result<Vec<(String, RollState)>, String> {
        assert_eq!(to, "agent-substrate v1.0.1", "as the pool's template says");
        Ok(self.rolls.clone())
    }
}

fn checks(probe: Fake) -> PlatformChecks<Fake> {
    let mut checks = PlatformChecks::new(probe);
    checks.attempts = 2;
    checks.pause = Duration::ZERO;
    checks
}

fn failing(records: &[CheckRecord]) -> Vec<(String, String)> {
    records
        .iter()
        .filter(|r| r.result != CheckResult::Passed)
        .map(|r| (r.name.clone(), r.evidence.clone()))
        .collect()
}

#[tokio::test]
async fn every_platform_check_passes_after_the_build() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let checks = checks(Fake::healthy(&packs));
    let row = checks.platform(&record, &lab(), &packs).await;
    assert_eq!(failing(&row), Vec::<(String, String)>::new());
    let names: Vec<&str> = row.iter().map(|r| r.name.as_str()).collect();
    for expected in [
        "agent-substrate/api-server",
        "agent-substrate/atelet",
        "agent-substrate/trust-bundles",
        "agent-substrate/versions",
        "tenir-workers/workers",
        "tenir-workers/free-workers",
        "ax/server",
        "ax/healthz",
        "ax/versions",
        "canary-task",
        "unexplained-objects",
    ] {
        assert!(names.contains(&expected), "{expected} in {names:?}");
    }
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with("/installed") || n.ends_with("/password")),
        "Jobs prove only their step"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("/workers-rolled")),
        "a roll proves only its step"
    );
    assert!(
        !names.contains(&"tenir-workers/drain-hook"),
        "a platform with tasks only asks for no hook, and looks for none: {names:?}"
    );
}

/// What the drain hook's check says of a worker pool whose record has an agent.
async fn drain_hook(sleeps: &[(&str, i64)]) -> CheckRecord {
    let packs = Index::builtin().unwrap();
    let record = built_from(&packs, "agents");
    let mut probe = Fake::healthy(&packs);
    probe.sleeps = sleeps.iter().map(|(c, s)| ((*c).to_owned(), *s)).collect();
    let row = checks(probe).platform(&record, &lab(), &packs).await;
    row.into_iter()
        .find(|r| r.name == "tenir-workers/drain-hook")
        .unwrap_or_else(|| panic!("no drain-hook check in a record with an agent"))
}

#[tokio::test]
async fn a_worker_that_holds_sigterm_back_passes_the_drain_hook_check() {
    let found = drain_hook(&[("worker", 150)]).await;
    assert_eq!(found.result, CheckResult::Passed, "{}", found.evidence);
    assert!(found.evidence.contains("150 s"), "{}", found.evidence);
    // A longer hold is more than was asked for.
    assert_eq!(
        drain_hook(&[("worker", 180)]).await.result,
        CheckResult::Passed
    );
}

#[tokio::test]
async fn a_worker_with_no_hook_or_a_short_one_fails_the_drain_hook_check() {
    let none = drain_hook(&[]).await;
    assert_eq!(none.result, CheckResult::Failed);
    assert!(
        none.evidence.contains("has no preStop sleep"),
        "{}",
        none.evidence
    );
    let short = drain_hook(&[("worker", 10)]).await;
    assert_eq!(short.result, CheckResult::Failed);
    assert!(
        short.evidence.contains("10 s") && short.evidence.contains("150 s are asked for"),
        "{}",
        short.evidence
    );
    // Another container's hook is not the worker's.
    assert_eq!(
        drain_hook(&[("sidecar", 150)]).await.result,
        CheckResult::Failed
    );
}

#[tokio::test]
async fn an_unreachable_cluster_leaves_the_drain_hook_check_unknown() {
    let packs = Index::builtin().unwrap();
    let record = built_from(&packs, "agents");
    let mut probe = Fake::healthy(&packs);
    probe.unreachable = true;
    let row = checks(probe).platform(&record, &lab(), &packs).await;
    let found = row
        .iter()
        .find(|r| r.name == "tenir-workers/drain-hook")
        .unwrap();
    assert_eq!(found.result, CheckResult::Unknown, "{}", found.evidence);
}

#[tokio::test]
async fn deleting_the_ax_server_fails_the_right_checks() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut fake = Fake::healthy(&packs);
    fake.missing
        .insert(("ax-system".into(), "ax-server".into()));
    fake.canary_fails = true;
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let failed: Vec<String> = failing(&row).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        failed,
        ["ax/server", "ax/healthz", "canary-task"].map(String::from)
    );
    let server = row.iter().find(|r| r.name == "ax/server").unwrap();
    assert_eq!(
        server.evidence,
        "Deployment ax-system/ax-server does not exist"
    );
}

#[tokio::test]
async fn an_object_the_record_does_not_explain_fails_and_is_named() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut fake = Fake::healthy(&packs);
    fake.extra.push((
        "tenir-workers".into(),
        LiveObject {
            kind: "ConfigMap".into(),
            name: "left-behind".into(),
            owned: false,
            labels: BTreeMap::new(),
        },
    ));
    let found = checks(fake).unexplained(&record, &lab()).await;
    assert_eq!(found.result, CheckResult::Failed);
    assert_eq!(
        found.evidence,
        "not in the record: ConfigMap tenir-workers/left-behind"
    );
}

/// A ConfigMap that carries Tenir's label is not explained by it: a team's
/// session driver serves the agent of any ConfigMap with its label, so only
/// the generated tree explains one. A Job with the label, as a trial's, is.
#[tokio::test]
async fn a_config_map_with_tenir_s_label_is_explained_only_by_the_tree() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let labelled = BTreeMap::from([(
        "app.kubernetes.io/managed-by".to_owned(),
        "tenir".to_owned(),
    )]);
    let mut fake = Fake::healthy(&packs);
    fake.extra.push((
        "tenir-workers".into(),
        LiveObject {
            kind: "ConfigMap".into(),
            name: "planted".into(),
            owned: false,
            labels: labelled.clone(),
        },
    ));
    fake.extra.push((
        "tenir-workers".into(),
        LiveObject {
            kind: "Job".into(),
            name: "trial-growth-release-notes".into(),
            owned: false,
            labels: labelled,
        },
    ));
    let found = checks(fake).unexplained(&record, &lab()).await;
    assert_eq!(found.result, CheckResult::Failed);
    assert_eq!(
        found.evidence,
        "not in the record: ConfigMap tenir-workers/planted"
    );
}

#[tokio::test]
async fn an_image_no_pack_pins_fails_the_versions_check() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut fake = Fake::healthy(&packs);
    fake.images.insert(
        ("ate-system".into(), "postgres".into()),
        vec!["postgres:18.1-alpine@sha256:0000000000000000000000000000000000000000000000000000000000000000".into()],
    );
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let versions = row
        .iter()
        .find(|r| r.name == "agent-substrate/versions")
        .unwrap();
    assert_eq!(versions.result, CheckResult::Failed);
    assert!(
        versions
            .evidence
            .contains("ate-system/postgres runs postgres:18.1-alpine@sha256:0000"),
        "{}",
        versions.evidence
    );
}

#[tokio::test]
async fn a_step_runs_the_checks_it_names_and_an_unreachable_cluster_is_unknown() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let ax = record.platforms[&lab()].component("ax").unwrap().clone();
    let pack = packs.get("ax").unwrap();
    let server = pack
        .steps
        .install
        .iter()
        .find(|s| s.id.as_str() == "server")
        .unwrap();
    let healthy = checks(Fake::healthy(&packs));
    let found = healthy.check(&lab(), &ax, pack, server).await;
    let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["server", "healthz", "canary-task"]);
    assert!(
        found.iter().all(|r| r.result == CheckResult::Passed),
        "{found:#?}"
    );
    let mut fake = Fake::healthy(&packs);
    fake.unreachable = true;
    let cut_off = checks(fake);
    let found = cut_off.check(&lab(), &ax, pack, server).await;
    assert_eq!(found[0].result, CheckResult::Unknown);
    assert_eq!(
        cut_off.probe.asked.lock().unwrap().len(),
        2,
        "looked at again before giving up"
    );
}

#[tokio::test]
async fn the_survey_adopts_substrate_at_the_pinned_release_and_refuses_the_rest() {
    use tenir_keeper::adopt::Found;
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let platform = &record.platforms[&lab()];
    let substrate = platform.component("agent-substrate").unwrap();
    let ax = platform.component("ax").unwrap();
    let healthy = checks(Fake::healthy(&packs));
    let Found::Adoptable { evidence } = healthy
        .survey(&lab(), substrate, packs.get("agent-substrate").unwrap())
        .await
    else {
        panic!("Agent Substrate v1.0.1 is adoptable");
    };
    assert!(
        evidence
            .iter()
            .any(|c| c.name == "api-server" && c.result == CheckResult::Passed)
    );
    assert!(
        evidence.iter().all(|c| c.name != "installed"),
        "the installer Job is not Tenir's yet"
    );
    // A platform with tasks alone: the adoption's evidence is exactly what
    // it was before the checks that wait for an agent (origin/agents), none
    // of those among it.
    let names: Vec<&str> = evidence.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "api-server",
            "controller",
            "idp-server",
            "router",
            "egress",
            "credential-provider",
            "database",
            "atelet",
            "crds",
            "trust-bundles",
        ]
    );
    assert!(matches!(
        healthy.survey(&lab(), ax, packs.get("ax").unwrap()).await,
        Found::Foreign { difference } if difference.starts_with("an AX that Tenir did not build runs in ax-system")
    ));

    let mut without_ax = Fake::healthy(&packs);
    without_ax
        .missing
        .insert(("ax-system".into(), "ax-server".into()));
    assert_eq!(
        checks(without_ax)
            .survey(&lab(), ax, packs.get("ax").unwrap())
            .await,
        Found::Nothing
    );

    let mut other = Fake::healthy(&packs);
    other.images.insert(
        ("ate-system".into(), "ate-api-server".into()),
        vec!["ghcr.io/agent-substrate/substrate/ateapi:v1.0.0@sha256:1111111111111111111111111111111111111111111111111111111111111111".into()],
    );
    assert_eq!(
        checks(other)
            .survey(&lab(), substrate, packs.get("agent-substrate").unwrap())
            .await,
        Found::Foreign {
            difference:
                "Agent Substrate v1.0.0 runs in ate-system, and this release's pack pins v1.0.1"
                    .into()
        }
    );
}

/// A cluster with nothing that models run on.
fn nothing_for_models() -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        keda: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class: Some("standard".into()),
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: Served::Read(Vec::new()),
        scaled: Served::default(),
    }
}

/// The last look before an install: a cluster keeps the cert-manager or the
/// KServe that came since the plan, and Tenir installs neither over one it
/// could not look for.
#[tokio::test]
async fn the_survey_installs_no_second_cert_manager_and_no_second_kserve() {
    use tenir_keeper::adopt::Found;
    let packs = Index::builtin().unwrap();
    let survey = async |pack: &str, named: &str, seen: Option<Seen>| {
        let mut component = serde_json::json!({
            "name": pack,
            "pack": pack,
            "version": packs.get(pack).unwrap().pin.version(),
            "reason": "A model needs it.",
        });
        if !named.is_empty() {
            component["parameters"] = serde_json::json!({ "crdsInCluster": named });
        }
        let component: tenir_record::platform::Component =
            serde_json::from_value(component).unwrap();
        let mut fake = Fake::healthy(&packs);
        match seen {
            Some(seen) => fake.for_models = seen,
            None => fake.unreachable = true,
        }
        match checks(fake)
            .survey(&lab(), &component, packs.get(pack).unwrap())
            .await
        {
            Found::Nothing => None,
            Found::Foreign { difference } => Some(difference),
            Found::Adoptable { .. } => panic!("{pack} is never adopted"),
        }
    };
    for pack in ["cert-manager", "kserve", "keda"] {
        let with = |there: There| {
            let mut seen = nothing_for_models();
            match pack {
                "kserve" => seen.kserve = there,
                "keda" => seen.keda = there,
                _ => seen.cert_manager = there,
            }
            Some(seen)
        };
        assert_eq!(survey(pack, "", with(There::Nothing)).await, None);
        let usable = There::Usable {
            version: "v1.2.3".into(),
            namespace: "certs".into(),
        };
        let said = survey(pack, "", with(usable)).await.unwrap();
        assert!(
            said.contains("v1.2.3, in namespace certs, which came since this was planned"),
            "{said}"
        );
        assert_eq!(
            survey(pack, "", with(There::Unusable("it is broken".into())))
                .await
                .as_deref(),
            Some("it is broken")
        );
        let said = survey(pack, "", with(There::Tenirs)).await.unwrap();
        assert!(said.contains("is still on the cluster"), "{said}");
        let said = survey(pack, "", None).await.unwrap();
        assert!(said.contains("could not be read"), "{said}");
    }
    // A namespace that a removal would delete with everything in it.
    for (pack, namespace, what) in [
        ("kserve", "kserve", "KServe"),
        ("model-door", "tenir-models", "the door in front of models"),
        ("prometheus", "tenir-prometheus", "Tenir's Prometheus"),
        ("keda", "keda", "KEDA"),
    ] {
        let mut seen = nothing_for_models();
        assert_eq!(survey(pack, "", Some(seen.clone())).await, None);
        seen.namespaces = vec![namespace.into()];
        assert_eq!(
            survey(pack, "", Some(seen.clone())).await,
            Some(format!(
                "the cluster has a namespace {namespace} that Tenir did not make, and a removal of {what} would delete everything in it. Tenir installs nothing there: delete the namespace once nobody needs what is in it"
            ))
        );
        // It is in the way of its own pack alone.
        assert_eq!(survey("cert-manager", "", Some(seen)).await, None);
    }
    let [objectives, pools] = [
        "inferenceobjectives.llm-d.ai",
        "inferencepools.inference.networking.k8s.io",
    ];
    let with = |kinds: &[&str]| {
        let mut seen = nothing_for_models();
        seen.router_kinds = kinds.iter().map(ToString::to_string).collect();
        Some(seen)
    };
    let both = format!("{objectives},{pools}");
    assert_eq!(survey("kserve", pools, with(&[pools])).await, None);
    assert_eq!(
        survey("kserve", &both, with(&[objectives, pools])).await,
        None
    );
    for (there, named) in [
        (&[pools][..], ""),
        (&[pools], objectives),
        (&[objectives, pools], pools),
    ] {
        let said = survey("kserve", named, with(there)).await.unwrap();
        assert!(said.contains("which are not Tenir's"), "{said}");
    }
}

/// What the install step's check of its Job, and the words about its tries,
/// say of a Job found at `state`.
async fn installed(state: JobState) -> (CheckRecord, Vec<CheckRecord>) {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut fake = Fake::healthy(&packs);
    fake.job = state;
    let checks = checks(fake);
    let component = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap();
    let pack = packs.get("agent-substrate").unwrap();
    let step = pack
        .steps
        .install
        .iter()
        .find(|s| s.id.as_str() == "install")
        .unwrap();
    let mut found = checks.check(&lab(), component, pack, step).await;
    (
        found.remove(0),
        checks.tried(&lab(), component, pack, step).await,
    )
}

const LIMIT: Duration = Duration::from_secs(25 * 60);

#[tokio::test]
async fn a_job_that_failed_once_and_may_try_again_is_no_failed_check() {
    let (check, tried) = installed(JobState::Running {
        failed: 1,
        tries: 3,
        limit: LIMIT,
        late: false,
        last: Some("Error: rollout timed out".into()),
    })
    .await;
    assert_eq!(check.result, CheckResult::Unknown, "{check:?}");
    assert_eq!(
        check.evidence,
        "Job tenir-install/agent-substrate-install has not completed, and has 25m from its start: 1 of its 3 tries failed. The last failed try said: `Error: rollout timed out`"
    );
    assert_eq!(tried.len(), 1, "{tried:?}");
}

#[tokio::test]
async fn a_job_that_used_all_its_tries_is_a_failed_check_that_says_how_many() {
    let (check, tried) = installed(JobState::Failed {
        why: "Job has reached the specified backoff limit".into(),
        tries: 3,
        last: Some("Error: rollout timed out".into()),
    })
    .await;
    assert_eq!(check.result, CheckResult::Failed, "{check:?}");
    let want = "Job tenir-install/agent-substrate-install failed after 3 tries: Job has reached the specified backoff limit. The last failed try said: `Error: rollout timed out`";
    assert_eq!(check.evidence, want);
    assert_eq!(tried.len(), 1, "{tried:?}");
    assert_eq!(tried[0].name, "installed");
    assert_eq!(tried[0].evidence, want);
}

#[tokio::test]
async fn a_job_that_hangs_past_its_limit_is_a_failed_check() {
    let (check, tried) = installed(JobState::Running {
        failed: 0,
        tries: 3,
        limit: LIMIT,
        late: true,
        last: None,
    })
    .await;
    assert_eq!(check.result, CheckResult::Failed, "{check:?}");
    assert_eq!(
        check.evidence,
        "Job tenir-install/agent-substrate-install has not completed within 25m of its start"
    );
    assert!(tried.is_empty(), "no try of it failed: {tried:?}");
}

#[tokio::test]
async fn a_job_that_completed_passes_and_says_nothing_of_its_tries() {
    let (check, tried) = installed(JobState::Complete).await;
    assert_eq!(check.result, CheckResult::Passed, "{check:?}");
    assert!(tried.is_empty(), "{tried:?}");
}

/// What the step that rolls the worker pools proves, with every Deployment
/// ready, the old workers' too, and the pools' rolls as `rolls` says.
async fn rolled(rolls: Vec<(String, RollState)>) -> CheckRecord {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut fake = Fake::healthy(&packs);
    fake.rolls = rolls;
    let component = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap();
    let pack = packs.get("agent-substrate").unwrap();
    let step = pack
        .steps
        .upgrade
        .iter()
        .find(|s| s.id.as_str() == "worker-pools")
        .unwrap();
    let checks = checks(fake);
    checks.check(&lab(), component, pack, step).await.remove(0)
}

fn pool(name: &str, state: RollState) -> (String, RollState) {
    (format!("{name}/{name}"), state)
}

fn rolling(late: bool) -> RollState {
    RollState::Rolling {
        why: "1 of 2 workers are new".into(),
        limit: Duration::from_secs(120 * 60),
        late,
    }
}

#[tokio::test]
async fn workers_that_still_roll_are_waited_for() {
    let check = rolled(vec![pool("tenir-workers", rolling(false))]).await;
    assert_eq!(check.result, CheckResult::Unknown, "{check:?}");
    assert_eq!(
        check.evidence,
        "WorkerPool tenir-workers/tenir-workers: 1 of 2 workers are new, and the roll has 120m from its start"
    );
}

#[tokio::test]
async fn workers_that_have_rolled_pass() {
    let check = rolled(vec![pool("tenir-workers", RollState::Done { workers: 2 })]).await;
    assert_eq!(check.result, CheckResult::Passed, "{check:?}");
    assert!(
        check.evidence.contains("agent-substrate v1.0.1"),
        "{check:?}"
    );
}

#[tokio::test]
async fn workers_that_did_not_roll_in_time_or_failed_are_a_failed_check() {
    let late = rolled(vec![pool("tenir-workers", rolling(true))]).await;
    assert_eq!(late.result, CheckResult::Failed, "{late:?}");
    assert!(
        late.evidence.contains("120m from the roll's start"),
        "{late:?}"
    );
    let failed = RollState::Failed {
        why: "Kubernetes says that its roll failed".into(),
    };
    let failed = rolled(vec![pool("tenir-workers", failed)]).await;
    assert_eq!(failed.result, CheckResult::Failed, "{failed:?}");
    let none = rolled(Vec::new()).await;
    assert_eq!(none.result, CheckResult::Failed, "{none:?}");
}

/// Every pool rolls before the API server moves, a team's own too.
#[tokio::test]
async fn one_pool_that_still_rolls_holds_the_step() {
    let done = || pool("tenir-workers", RollState::Done { workers: 2 });
    let check = rolled(vec![done(), pool("claims", rolling(false))]).await;
    assert_eq!(check.result, CheckResult::Unknown, "{check:?}");
    let check = rolled(vec![pool("claims", rolling(false)), done()]).await;
    assert_eq!(check.result, CheckResult::Unknown, "{check:?}");
    let check = rolled(vec![
        pool("claims", rolling(true)),
        pool("a", rolling(false)),
    ])
    .await;
    assert_eq!(check.result, CheckResult::Failed, "{check:?}");
}

/// The keeper still waits for a step's objects when Kubernetes ends the
/// last try of its Job.
#[test]
fn a_new_install_s_job_ends_within_the_time_its_step_has() {
    let packs = Index::builtin().unwrap();
    let mut record = built(&packs);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform
        .components
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap()
        .parameters
        .insert("tryAgain".into(), Parameter::Flag(true));
    let tree = render(&record, &lab(), &packs, &ArgoCd).unwrap();
    let file = tree
        .files
        .iter()
        .find(|(path, _)| path.to_string().ends_with("agent-substrate/install.yaml"))
        .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
        .unwrap();
    let limit: u64 = file
        .lines()
        .find_map(|l| l.trim().strip_prefix("activeDeadlineSeconds: "))
        .expect("the install's Job has a limit")
        .parse()
        .unwrap();
    assert!(
        Duration::from_secs(limit) + Duration::from_secs(5 * 60) <= tenir_keeper::APPLY_WITHIN,
        "{limit}s leave the keeper no time to see the end"
    );
}

/// The lab record with an agent, and the keeper itself in the record, and a
/// cluster that runs it all: the door with its key relay on Tenir's own
/// image, the keeper on the same, and the door's routes held.
fn with_a_door(packs: &Index) -> (Snapshot, Fake) {
    let record = built_with(packs, "agents", &["tenir"]);
    let platform = &record.platforms[&lab()];
    assert!(
        platform.component("door").is_some(),
        "an agent brings the door"
    );
    let tenir = tenir_packs::render::door::tenir_image(platform, packs);
    assert_eq!(
        tenir, "ghcr.io/tenir-dev/tenir:0.3.0",
        "the keeper's own image"
    );
    let door = record
        .files
        .get("platform/lab/system/door/door.yaml")
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .expect("the door's Deployment is rendered");
    assert!(
        door.contains(&format!("image: {tenir}")),
        "the key relay runs Tenir's own image: {door}"
    );
    let config =
        String::from_utf8_lossy(&record.files["platform/lab/system/door/config.yaml"]).into_owned();
    // `routes-version: |`, then the version on the next line.
    let mut lines = config.lines();
    lines
        .find(|l| l.trim().starts_with("routes-version:"))
        .expect("the ConfigMap holds the routes' version");
    let version = lines.next().unwrap().trim().to_owned();
    assert_eq!(version.len(), 64, "{config}");
    let mut fake = Fake::healthy(packs);
    let envoy = packs.get("door").unwrap().images["envoy"]
        .as_str()
        .to_owned();
    fake.images.insert(
        ("tenir-door".into(), "door".into()),
        vec![envoy, tenir.clone()],
    );
    fake.images
        .insert(("tenir-system".into(), "tenir-keeper".into()), vec![tenir]);
    fake.sleeps.insert("worker".into(), 30);
    fake.config.insert(
        (
            "tenir-door".into(),
            "door-config".into(),
            "routes-version".into(),
        ),
        format!("{version}\n"),
    );
    fake.pods = vec![
        DoorPod::holding("door-7d9f-a", &version),
        DoorPod::holding("door-7d9f-b", &version),
    ];
    (record, fake)
}

#[tokio::test]
async fn tenir_s_own_image_passes_the_versions_check_of_the_door_and_the_keeper() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = with_a_door(&packs);
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    for name in ["door/versions", "tenir/versions", "door/ready"] {
        let found = row
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no {name} in {row:#?}"));
        assert_eq!(
            found.result,
            CheckResult::Passed,
            "{name}: {}",
            found.evidence
        );
    }
}

#[tokio::test]
async fn another_image_beside_the_door_still_fails_its_versions_check() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    let other = format!("ghcr.io/tenir-dev/tenir:0.2.0@sha256:{}", "b".repeat(64));
    fake.images
        .get_mut(&("tenir-door".to_owned(), "door".to_owned()))
        .unwrap()[1] = other.clone();
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/versions").unwrap();
    assert_eq!(found.result, CheckResult::Failed);
    assert!(
        found
            .evidence
            .contains(&format!("tenir-door/door runs {other}")),
        "an old release's relay is not Tenir's own image: {}",
        found.evidence
    );
}

/// Tenir's own image belongs in the keeper's Deployment and the door's, and
/// nowhere else: in any other component's workload it is an image no pack
/// pins, as it was before the door.
#[tokio::test]
async fn tenir_s_own_image_in_another_component_fails_its_versions_check() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    let tenir = tenir_packs::render::door::tenir_image(&record.platforms[&lab()], &packs);
    fake.images
        .get_mut(&("ate-system".to_owned(), "ate-controller".to_owned()))
        .unwrap()
        .push(tenir.clone());
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row
        .iter()
        .find(|r| r.name.ends_with("/versions") && r.result != CheckResult::Passed)
        .unwrap_or_else(|| panic!("no versions check fails: {row:#?}"));
    assert!(
        found
            .evidence
            .contains(&format!("ate-system/ate-controller runs {tenir}")),
        "{}: {}",
        found.name,
        found.evidence
    );
    for name in ["door/versions", "tenir/versions"] {
        let found = row.iter().find(|r| r.name == name).unwrap();
        assert_eq!(
            found.result,
            CheckResult::Passed,
            "{name}: {}",
            found.evidence
        );
    }
}

/// Any image in the door's pod but Envoy's, which the door pack pins, and
/// Tenir's own fails `door/versions`, whatever it is.
#[tokio::test]
async fn any_other_image_in_the_door_s_pod_fails_its_versions_check() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    let other = "registry.example.com/acme/sidecar:1".to_owned();
    fake.images
        .get_mut(&("tenir-door".to_owned(), "door".to_owned()))
        .unwrap()
        .push(other.clone());
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/versions").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert!(
        found
            .evidence
            .contains(&format!("tenir-door/door runs {other}")),
        "{}",
        found.evidence
    );
}

/// A look through the Service reaches one pod: the check asks each pod
/// behind it, so one pod that kept older files, or has none, fails it
/// whichever pod a look through the Service would have reached.
#[tokio::test]
async fn one_door_pod_that_kept_older_files_fails_the_routes_check() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    fake.pods[1].routes = "0".repeat(64);
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert!(
        found.evidence.contains("1 of the 2 pods")
            && found
                .evidence
                .contains("door-7d9f-b (10.0.0.2:8090/routes/")
            && found.evidence.contains("answered 404")
            && !found.evidence.contains("door-7d9f-a ("),
        "{}",
        found.evidence
    );
    // The same step's checks, looked at again, never pass on the other pod.
    let (record, mut fake) = with_a_door(&packs);
    fake.pods[0].routes = "0".repeat(64);
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert!(
        found.evidence.contains("door-7d9f-a ("),
        "{}",
        found.evidence
    );
    // No pod behind the Service holds anything.
    let (record, mut fake) = with_a_door(&packs);
    fake.pods.clear();
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert!(
        found.evidence.contains("no pod is behind"),
        "{}",
        found.evidence
    );
}

#[tokio::test]
async fn the_door_holds_the_routes_of_its_configmap_and_fetches_both_issuers_keys() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = with_a_door(&packs);
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    for name in ["door/routes", "door/pod-keys", "door/actor-keys"] {
        let found = row
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no {name} in {row:#?}"));
        assert_eq!(
            found.result,
            CheckResult::Passed,
            "{name}: {}",
            found.evidence
        );
    }
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert!(
        found.evidence.contains("each of the 2 pods")
            && found.evidence.contains("door-7d9f-a, door-7d9f-b")
            && found
                .evidence
                .contains("applied the listeners and clusters"),
        "{}",
        found.evidence
    );
    // Both pods kept older files: each answers 404 for these.
    let (record, mut fake) = with_a_door(&packs);
    for pod in &mut fake.pods {
        pod.routes = "0".repeat(64);
    }
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed);
    assert!(
        found.evidence.contains("2 of the 2 pods")
            && found.evidence.contains("answered 404")
            && found.evidence.contains("door-config"),
        "{}",
        found.evidence
    );
    // No version in the ConfigMap: nothing to hold.
    let (record, mut fake) = with_a_door(&packs);
    fake.config.clear();
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
}

/// What the three checks of Agent Substrate's pack say of a record with
/// agents, by their names.
async fn substrate_checks(fake: impl FnOnce(&mut Fake)) -> BTreeMap<String, CheckRecord> {
    let packs = Index::builtin().unwrap();
    let record = built_from(&packs, "agents");
    let mut probe = Fake::with_agents(&packs, &record);
    fake(&mut probe);
    let row = checks(probe).platform(&record, &lab(), &packs).await;
    row.into_iter()
        .filter(|r| {
            [
                "router-identities",
                "access-policies",
                "issuer-keys",
                "egress-trust",
            ]
            .iter()
            .any(|c| r.name == format!("agent-substrate/{c}"))
        })
        .map(|r| (r.name.trim_start_matches("agent-substrate/").to_owned(), r))
        .collect()
}

fn only(found: &BTreeMap<String, CheckRecord>, name: &str) -> CheckRecord {
    found
        .get(name)
        .unwrap_or_else(|| panic!("no {name} among {:?}", found.keys()))
        .clone()
}

#[tokio::test]
async fn a_router_that_lists_the_rendered_identities_and_policies_that_equal_them_pass() {
    let found = substrate_checks(|_| {}).await;
    assert_eq!(found.len(), 4, "{:?}", found.keys());
    for (name, record) in &found {
        assert_eq!(
            record.result,
            CheckResult::Passed,
            "{name}: {}",
            record.evidence
        );
    }
    assert!(
        only(&found, "router-identities")
            .evidence
            .contains("rendered values")
    );
}

#[tokio::test]
async fn an_identity_the_router_lacks_fails_the_check_and_is_named() {
    let found = substrate_checks(|f| {
        let args = f.router_args.as_mut().unwrap();
        let list = args.pop().unwrap();
        // The keeper's identity is not in the router's list.
        let kept: Vec<&str> = list
            .trim_start_matches("--ingress-allowed-spiffe-ids=")
            .split(',')
            .filter(|i| !i.ends_with("tenir-keeper"))
            .collect();
        args.push(format!("--ingress-allowed-spiffe-ids={}", kept.join(",")));
    })
    .await;
    let record = only(&found, "router-identities");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record
            .evidence
            .contains("lacks spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper"),
        "{}",
        record.evidence
    );
}

#[tokio::test]
async fn an_identity_the_router_lists_that_was_not_rendered_fails_the_check_and_is_named() {
    let found = substrate_checks(|f| {
        let last = f.router_args.as_mut().unwrap().last_mut().unwrap();
        last.push_str(",spiffe://cluster.local/ns/other/sa/intruder");
    })
    .await;
    let record = only(&found, "router-identities");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record
            .evidence
            .contains("has spiffe://cluster.local/ns/other/sa/intruder more than rendered"),
        "{}",
        record.evidence
    );
}

#[tokio::test]
async fn a_router_with_no_list_or_no_deployment_fails_and_an_unreachable_cluster_is_unknown() {
    let none = substrate_checks(|f| {
        f.router_args.as_mut().unwrap().pop();
    })
    .await;
    assert_eq!(only(&none, "router-identities").result, CheckResult::Failed);
    let gone = substrate_checks(|f| f.router_args = None).await;
    let record = only(&gone, "router-identities");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record.evidence.contains("does not exist"),
        "{}",
        record.evidence
    );
    let unreachable = substrate_checks(|f| f.unreachable = true).await;
    assert_eq!(
        only(&unreachable, "router-identities").result,
        CheckResult::Unknown
    );
    assert_eq!(
        only(&unreachable, "access-policies").result,
        CheckResult::Unknown
    );
}

#[tokio::test]
async fn the_order_of_roles_and_members_and_a_role_with_no_member_do_not_matter() {
    let found = substrate_checks(|f| {
        let global = f.policies.get_mut(&None).unwrap();
        global.reverse();
        global.push(("editor".into(), Vec::new()));
        // A member named twice is one member.
        let first = global[0].1.clone();
        global[0].1.extend(first);
        // The router's list, in another order.
        let last = f.router_args.as_mut().unwrap().last_mut().unwrap();
        let (flag, list) = last.split_once('=').unwrap();
        let mut ids: Vec<&str> = list.split(',').collect();
        ids.reverse();
        *last = format!("{flag}={}", ids.join(","));
    })
    .await;
    for name in ["router-identities", "access-policies"] {
        let record = only(&found, name);
        assert_eq!(
            record.result,
            CheckResult::Passed,
            "{name}: {}",
            record.evidence
        );
    }
}

#[tokio::test]
async fn a_policy_that_differs_fails_the_check_and_says_how() {
    // The global policy gained an owner; a team's editor is another account;
    // another team has no policy at all.
    let found = substrate_checks(|f| {
        f.policies
            .get_mut(&None)
            .unwrap()
            .iter_mut()
            .find(|(role, _)| role == "owner")
            .unwrap()
            .1
            .push("user:system:serviceaccount:default:intruder".into());
        let team = f.policies.keys().flatten().next().cloned().unwrap();
        f.policies.insert(
            Some(team),
            vec![(
                "editor".into(),
                vec!["user:system:serviceaccount:default:other".into()],
            )],
        );
    })
    .await;
    let record = only(&found, "access-policies");
    assert_eq!(record.result, CheckResult::Failed);
    let said = &record.evidence;
    assert!(
        said.contains("the global policy differs: role owner: has user:system:serviceaccount:default:intruder more than rendered"),
        "{said}"
    );
    assert!(
        said.contains("role editor: lacks user:system:serviceaccount:tenir-runs-"),
        "{said}"
    );
    assert!(
        said.contains("has user:system:serviceaccount:default:other more than rendered"),
        "{said}"
    );
}

#[tokio::test]
async fn a_team_s_atespace_with_no_policy_fails_the_check() {
    let found = substrate_checks(|f| {
        let team = f.policies.keys().flatten().next().cloned().unwrap();
        f.policies.remove(&Some(team));
    })
    .await;
    let record = only(&found, "access-policies");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record.evidence.contains("policy does not exist"),
        "{}",
        record.evidence
    );
}

#[tokio::test]
async fn a_role_the_global_policy_lacks_fails_the_check() {
    let found = substrate_checks(|f| {
        f.policies
            .get_mut(&None)
            .unwrap()
            .retain(|(role, _)| role != "viewer");
    })
    .await;
    let record = only(&found, "access-policies");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record
            .evidence
            .contains("role viewer: lacks user:system:serviceaccount:tenir-system:tenir-keeper"),
        "{}",
        record.evidence
    );
}

#[tokio::test]
async fn an_issuer_that_does_not_answer_or_has_no_key_fails_its_check() {
    let silent = substrate_checks(|f| {
        f.issuer = Err("TLS to idp.ate-system.svc: invalid certificate".into())
    })
    .await;
    let record = only(&silent, "issuer-keys");
    assert_eq!(record.result, CheckResult::Failed);
    assert!(
        record
            .evidence
            .contains("did not answer: TLS to idp.ate-system.svc"),
        "{}",
        record.evidence
    );
    let empty = substrate_checks(|f| f.issuer = Ok(0)).await;
    assert_eq!(only(&empty, "issuer-keys").result, CheckResult::Failed);
    let ok = substrate_checks(|_| {}).await;
    assert!(only(&ok, "issuer-keys").evidence.contains("2 key(s)"));
}

#[tokio::test]
async fn a_platform_with_tasks_alone_asks_none_of_them_and_its_steps_leave_no_record_of_them() {
    let packs = Index::builtin().unwrap();
    let record = built(&packs);
    let mut probe = Fake::healthy(&packs);
    // A probe that would fail every one of them, if it were asked.
    probe.router_args = None;
    probe.issuer = Err("not asked".into());
    let checks = checks(probe);
    let row = checks.platform(&record, &lab(), &packs).await;
    assert_eq!(failing(&row), Vec::<(String, String)>::new());
    assert!(
        !row.iter().any(|r| [
            "router-identities",
            "access-policies",
            "issuer-keys",
            "egress-trust"
        ]
        .iter()
        .any(|c| r.name.ends_with(c))),
        "{:?}",
        row.iter().map(|r| &r.name).collect::<Vec<_>>()
    );
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap()
        .clone();
    let pack = packs.get("agent-substrate").unwrap();
    for id in ["install", "access-policy"] {
        let step = pack
            .steps
            .install
            .iter()
            .find(|s| s.id.as_str() == id)
            .unwrap();
        let names: Vec<String> = checks
            .check(&lab(), &substrate, pack, step)
            .await
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(
            names.len(),
            step.checks.len() - if id == "install" { 2 } else { 1 },
            "{id}: {names:?}"
        );
        assert!(
            !names
                .iter()
                .any(|n| n == "router-identities" || n == "access-policies" || n == "issuer-keys")
        );
    }
}

#[tokio::test]
async fn the_steps_of_a_platform_with_agents_run_them() {
    let packs = Index::builtin().unwrap();
    let record = built_from(&packs, "agents");
    let checks = checks(Fake::with_agents(&packs, &record));
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap()
        .clone();
    let pack = packs.get("agent-substrate").unwrap();
    let step = pack
        .steps
        .install
        .iter()
        .find(|s| s.id.as_str() == "access-policy")
        .unwrap();
    let found = checks.check(&lab(), &substrate, pack, step).await;
    let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["access-policy", "access-policies"]);
    assert!(
        found.iter().all(|r| r.result == CheckResult::Passed),
        "{found:?}"
    );
}

#[tokio::test]
async fn an_egress_pod_that_merged_the_bundle_before_it_changed_fails_and_is_named() {
    let found = substrate_checks(|f| {
        // The authority was rotated after pod b started.
        f.bundle_changed = Some("2026-12-02T00:00:30Z".parse().unwrap());
    })
    .await;
    let record = only(&found, "egress-trust");
    assert_eq!(record.result, CheckResult::Failed);
    let said = &record.evidence;
    assert!(
        said.contains("trust bundle changed at 2026-12-02T00:00:30Z")
            && said.contains("atenet-egress-a merged it at 2026-12-02T00:00:00Z")
            && !said.contains("atenet-egress-b")
            && said.contains("restart that pod"),
        "{said}"
    );
    // Both are older than the bundle.
    let both = substrate_checks(|f| {
        f.bundle_changed = Some("2026-12-03T00:00:00Z".parse().unwrap());
    })
    .await;
    assert!(
        only(&both, "egress-trust")
            .evidence
            .contains("restart those pods")
    );
}

#[tokio::test]
async fn an_egress_pod_still_starting_or_none_at_all_is_not_a_pass() {
    let starting = substrate_checks(|f| f.egress_pods[0].1 = None).await;
    assert_eq!(only(&starting, "egress-trust").result, CheckResult::Unknown);
    let none = substrate_checks(|f| f.egress_pods.clear()).await;
    assert_eq!(only(&none, "egress-trust").result, CheckResult::Failed);
    let bundle = substrate_checks(|f| f.bundle_changed = None).await;
    assert_eq!(only(&bundle, "egress-trust").result, CheckResult::Failed);
    let unreachable = substrate_checks(|f| f.unreachable = true).await;
    // The stand-in's pods are read even then; only the error cases are the probe's.
    assert_ne!(
        only(&unreachable, "egress-trust").result,
        CheckResult::Failed
    );
}

/// Envoy applies listeners and clusters one at a time, and keeps the rest of
/// a file when it refuses one: a pod that holds the routes of the version
/// but refused one listener, or one cluster, of its files still fails the
/// check, which says which pod and which file is behind.
#[tokio::test]
async fn a_door_pod_that_refused_one_listener_or_one_cluster_fails_the_routes_check() {
    let packs = Index::builtin().unwrap();
    let before = "1".repeat(64);
    for (file, readout) in [
        ("listeners", "listener_manager.lds.version_text"),
        ("clusters", "cluster_manager.cds.version_text"),
    ] {
        let (record, mut fake) = with_a_door(&packs);
        let version = fake.pods[1].routes.clone();
        if file == "listeners" {
            fake.pods[1].listeners = before.clone();
        } else {
            fake.pods[1].clusters = before.clone();
        }
        let row = checks(fake).platform(&record, &lab(), &packs).await;
        let found = row.iter().find(|r| r.name == "door/routes").unwrap();
        assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
        assert!(
            found.evidence.contains("1 of the 2 pods")
                && found.evidence.contains("door-7d9f-b (10.0.0.2:8090/loaded)")
                && found.evidence.contains(&format!(
                    "the last {file} file its Envoy applied whole is {before}, not {version} ({readout})"
                ))
                && !found.evidence.contains("door-7d9f-a ("),
            "{file}: {}",
            found.evidence
        );
    }
    // A pod whose Envoy applied no file whole since it started.
    let (record, mut fake) = with_a_door(&packs);
    fake.pods[0].listeners = String::new();
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/routes").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert!(
        found.evidence.contains(
            "door-7d9f-a (10.0.0.1:8090/loaded): its Envoy applied no listeners file whole"
        ),
        "{}",
        found.evidence
    );
}

/// A pod that holds the routes of the version and answers anything but its
/// two readouts on `/loaded` fails the check, which says what it answered:
/// another status (a redirect among them, which the keeper does not
/// follow), a body with no readout, an empty one.
#[tokio::test]
async fn a_door_pod_whose_loaded_answer_is_not_the_two_readouts_fails_the_routes_check() {
    let packs = Index::builtin().unwrap();
    let at = "door-7d9f-b (10.0.0.2:8090/loaded)";
    let names_none = "its answer names no listener_manager.lds.version_text; its answer names no cluster_manager.cds.version_text";
    for (answer, want) in [
        (
            (404, "not found\n".to_owned()),
            format!("{at} answered 404"),
        ),
        ((503, String::new()), format!("{at} answered 503")),
        ((302, String::new()), format!("{at} answered 302")),
        (
            (
                200,
                "server.live: 1\nlistener_manager.lds.version_text_x: \"v\"\n".to_owned(),
            ),
            format!("{at}: {names_none}"),
        ),
        ((200, String::new()), format!("{at}: {names_none}")),
    ] {
        let (record, mut fake) = with_a_door(&packs);
        let code = answer.0;
        fake.pods[1].loaded = Some(answer);
        let row = checks(fake).platform(&record, &lab(), &packs).await;
        let found = row.iter().find(|r| r.name == "door/routes").unwrap();
        assert_eq!(
            found.result,
            CheckResult::Failed,
            "{code}: {}",
            found.evidence
        );
        assert!(
            found.evidence.contains("1 of the 2 pods")
                && found.evidence.contains(&want)
                && !found.evidence.contains("door-7d9f-a ("),
            "{code}: wanted {want:?} in {}",
            found.evidence
        );
    }
}

/// The listeners of the door in front of models are in the file its Envoy
/// starts with, so `/loaded` names no version of them: its routes check asks
/// for the clusters alone, and still fails a pod that refused one of them.
#[tokio::test]
async fn the_door_in_front_of_models_is_judged_by_its_clusters_alone() {
    let packs = Index::builtin().unwrap();
    let pack = packs.get("model-door").unwrap();
    let component = serde_json::from_value(serde_json::json!({
        "name": "model-door",
        "pack": "model-door",
        "version": pack.pin.version(),
        "reason": "A model needs it.",
    }))
    .unwrap();
    let (version, before) = ("2".repeat(64), "1".repeat(64));
    let routes = async |applied: &str| {
        let mut fake = Fake::healthy(&packs);
        fake.config.insert(
            (
                "tenir-models".into(),
                "door-routes".into(),
                "routes-version".into(),
            ),
            version.clone(),
        );
        let mut pod = DoorPod::holding("door-7d9f-a", &version);
        pod.loaded = Some((
            200,
            format!("cluster_manager.cds.version_text: \"{applied}\"\n"),
        ));
        fake.pods = vec![pod];
        let found = checks(fake)
            .check(&lab(), &component, pack, &pack.steps.install[0])
            .await;
        found
            .into_iter()
            .find(|record| record.name == "routes")
            .expect("the step asks for the routes")
    };
    let held = routes(&version).await;
    assert_eq!(held.result, CheckResult::Passed, "{}", held.evidence);
    assert!(
        held.evidence.contains("applied the clusters of"),
        "{}",
        held.evidence
    );
    let refused = routes(&before).await;
    assert_eq!(refused.result, CheckResult::Failed, "{}", refused.evidence);
    assert!(
        refused.evidence.contains(&format!(
            "the last clusters file its Envoy applied whole is {before}"
        )),
        "{}",
        refused.evidence
    );
}

/// A platform of tasks alone, with the keeper in the record: no door, and
/// the keeper's own Deployment runs Tenir's own image, which no pack pins.
/// `tenir/versions` passes on it.
#[tokio::test]
async fn tasks_alone_and_the_keeper_on_tenir_s_own_image_pass_the_versions_check() {
    let packs = Index::builtin().unwrap();
    let record = built_with(&packs, "lab", &["tenir"]);
    let platform = &record.platforms[&lab()];
    assert!(platform.component("door").is_none(), "no agent, no door");
    assert!(
        platform.component("tenir").is_some(),
        "the keeper is in the record"
    );
    let tenir = tenir_packs::render::door::tenir_image(platform, &packs);
    assert_eq!(
        tenir, "ghcr.io/tenir-dev/tenir:0.3.0",
        "the keeper's own image"
    );
    let mut fake = Fake::healthy(&packs);
    fake.images
        .insert(("tenir-system".into(), "tenir-keeper".into()), vec![tenir]);
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    assert!(
        row.iter().all(|r| !r.name.starts_with("door/")),
        "no door check: {row:#?}"
    );
    let found = row
        .iter()
        .find(|r| r.name == "tenir/versions")
        .unwrap_or_else(|| panic!("no tenir/versions in {row:#?}"));
    assert_eq!(found.result, CheckResult::Passed, "{}", found.evidence);
}

/// The router's template lists what the record renders, but a pod still
/// runs the list it had: the check is not yet a pass, and names that pod
/// and what it lists more than rendered.
#[tokio::test]
async fn a_router_pod_that_still_runs_an_older_list_is_not_yet_a_pass_and_is_named() {
    let found = substrate_checks(|f| {
        let args = f.router_args.clone().unwrap();
        let mut old = args.clone();
        old.last_mut()
            .unwrap()
            .push_str(",spiffe://cluster.local/ns/tenir-door/sa/door-old");
        f.router_pods = Some(vec![
            ("atenet-router-5c8d-a".into(), Some(args)),
            ("atenet-router-49f1-z".into(), Some(old)),
        ]);
        f.router_rolling = Some("1 old pods are left".into());
    })
    .await;
    let record = only(&found, "router-identities");
    assert_eq!(record.result, CheckResult::Unknown, "{}", record.evidence);
    let said = &record.evidence;
    assert!(
        said.contains("its roll is not done: 1 old pods are left")
            && said.contains("pod atenet-router-49f1-z's --ingress-allowed-spiffe-ids has spiffe://cluster.local/ns/tenir-door/sa/door-old more than rendered")
            && !said.contains("atenet-router-5c8d-a"),
        "{said}"
    );
}

/// A roll that is under way is never a pass, even when every pod listed
/// holds the list; one that Kubernetes says failed fails.
#[tokio::test]
async fn a_router_roll_under_way_is_not_a_pass_and_one_past_its_deadline_fails() {
    let rolling = substrate_checks(|f| {
        f.router_rolling = Some("Kubernetes has not looked at its new template yet".into());
    })
    .await;
    let record = only(&rolling, "router-identities");
    assert_eq!(record.result, CheckResult::Unknown, "{}", record.evidence);
    let stalled = substrate_checks(|f| {
        f.router_rolling = Some("1 of 2 pods are new".into());
        f.router_stalled =
            Some("ReplicaSet \"atenet-router-7f\" has timed out progressing.".into());
    })
    .await;
    let record = only(&stalled, "router-identities");
    assert_eq!(record.result, CheckResult::Failed, "{}", record.evidence);
    assert!(
        record.evidence.contains("Kubernetes says its roll failed"),
        "{}",
        record.evidence
    );
    let empty = substrate_checks(|f| f.router_pods = Some(Vec::new())).await;
    assert_eq!(
        only(&empty, "router-identities").result,
        CheckResult::Failed
    );
    let done = substrate_checks(|_| {}).await;
    let record = only(&done, "router-identities");
    assert_eq!(record.result, CheckResult::Passed);
    assert!(
        record
            .evidence
            .contains("in the template and in each of its pods (atenet-router-5c8d-a, atenet-router-5c8d-b), and its roll is done"),
        "{}",
        record.evidence
    );
}

/// Agent Substrate's API refusing the keeper a read is the missing viewer
/// grant once the access Job has completed, and unknown before.
#[tokio::test]
async fn a_refused_read_fails_naming_the_viewer_grant_once_the_access_job_completed() {
    let complete = substrate_checks(|f| f.refused = true).await;
    let record = only(&complete, "access-policies");
    assert_eq!(record.result, CheckResult::Failed, "{}", record.evidence);
    assert!(
        record.evidence.contains("refused the keeper's read")
            && record
                .evidence
                .contains("Job tenir-install/agent-substrate-access-policy has completed")
            && record.evidence.contains("viewer grant is missing"),
        "{}",
        record.evidence
    );
    let running = substrate_checks(|f| {
        f.refused = true;
        f.job = JobState::Running {
            failed: 0,
            tries: 4,
            limit: Duration::from_secs(1800),
            late: false,
            last: None,
        };
    })
    .await;
    let record = only(&running, "access-policies");
    assert_eq!(record.result, CheckResult::Unknown, "{}", record.evidence);
    assert!(
        record.evidence.contains("has not completed yet"),
        "{}",
        record.evidence
    );
}

/// A pod that stays in its init container past the limit fails the check,
/// named; one that started a minute ago is not yet a pass.
#[tokio::test]
async fn an_egress_pod_stuck_in_its_init_container_fails_and_is_named() {
    let stuck = substrate_checks(|f| {
        f.egress_pods[1].1 = None;
        f.egress_started = Some("2026-12-02T00:00:00Z".parse().unwrap());
    })
    .await;
    let record = only(&stuck, "egress-trust");
    assert_eq!(record.result, CheckResult::Failed, "{}", record.evidence);
    assert!(
        record.evidence.contains(
            "atenet-egress-b: merge-upstream-ca has not ended within 10m of the pod's start"
        ) && !record.evidence.contains("atenet-egress-a"),
        "{}",
        record.evidence
    );
    let starting = substrate_checks(|f| f.egress_pods[1].1 = None).await;
    let record = only(&starting, "egress-trust");
    assert_eq!(record.result, CheckResult::Unknown, "{}", record.evidence);
    assert!(record.evidence.contains("has 10m from the pod's start"));
}

/// The door's install step, as its checks are asked of the cluster.
async fn door_install(packs: &Index, record: &Snapshot, fake: Fake) -> Vec<CheckRecord> {
    let platform = &record.platforms[&lab()];
    let component = platform.component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    checks(fake).check(&lab(), component, pack, step).await
}

/// The kubelet's message for a pull that the registry refused.
const UNAUTHORIZED: &str = "failed to pull and unpack image \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to resolve reference \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to authorize: failed to fetch oauth token: unexpected status from GET request to https://robot:s3cr3t@ghcr.io/token?scope=repository%3Atenir%3Apull&service=ghcr.io: 401 Unauthorized";

/// A pod as Kubernetes gives it, with `labels`, its containers by name and
/// image, and the statuses of those that wait, by name, reason and message.
fn pod_of(
    name: &str,
    labels: serde_json::Value,
    containers: &[(&str, &str)],
    waiting: &[(&str, &str, &str)],
) -> Pod {
    let statuses: Vec<serde_json::Value> = containers
        .iter()
        .map(|(container, image)| {
            let state = match waiting.iter().find(|(c, _, _)| c == container) {
                Some((_, reason, message)) => {
                    serde_json::json!({ "waiting": { "reason": reason, "message": message } })
                }
                None => serde_json::json!({ "running": {} }),
            };
            serde_json::json!({
                "name": container, "image": image, "imageID": "",
                "ready": state.get("running").is_some(), "restartCount": 0, "state": state,
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": name, "labels": labels },
        "spec": { "containers": containers.iter().map(|(c, i)| serde_json::json!({ "name": c, "image": i })).collect::<Vec<_>>() },
        "status": { "phase": "Pending", "containerStatuses": statuses },
    }))
    .unwrap()
}

const TENIR: &str = "ghcr.io/tenir-dev/tenir:0.3.0";

fn envoy(packs: &Index) -> String {
    packs.get("door").unwrap().images["envoy"]
        .as_str()
        .to_owned()
}

/// A pod of the door whose containers wait as `waiting` says.
fn door_pod(packs: &Index, name: &str, waiting: &[(&str, &str, &str)]) -> Pod {
    let envoy = envoy(packs);
    pod_of(
        name,
        serde_json::json!({ "app.kubernetes.io/name": "door" }),
        &[("envoy", envoy.as_str()), ("key-relay", TENIR)],
        waiting,
    )
}

/// The door's account names the charter's pull Secret, and `pods` run in
/// its namespace.
fn door_with_pods(packs: &Index, pods: Vec<Pod>) -> (Snapshot, Fake) {
    let (record, mut fake) = with_a_door(packs);
    fake.pull_secrets.insert(
        ("tenir-door".into(), "door".into()),
        vec!["acme-registry-pull".into()],
    );
    fake.namespace_pods.insert("tenir-door".into(), pods);
    (record, fake)
}

/// What an operator reads while the door's relay cannot pull: the pod, the
/// image, the kubelet's message scrubbed of the URL's credentials and the
/// query's values, the Secret the charter names, and that the user makes
/// it only if it is not there.
const DOOR_WAITS: &str = "waits until no pod of tenir-door waits to pull Tenir's image: pod door-7d9f-a (key-relay) in namespace tenir-door cannot pull ghcr.io/tenir-dev/tenir:0.3.0: failed to pull and unpack image \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to resolve reference \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to authorize: failed to fetch oauth token: unexpected status from GET request to https://ghcr.io/token?scope=…&service=…: 401 Unauthorized. The charter's registry.pullSecret names the Secret acme-registry-pull: if it is not in namespace tenir-door, the user makes it there (Tenir writes none); the pull is retried by itself";

#[tokio::test]
async fn a_pull_secret_the_user_has_not_made_in_the_door_s_namespace_is_said_and_waited_for() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(
        &packs,
        vec![door_pod(
            &packs,
            "door-7d9f-a",
            &[("key-relay", "ErrImagePull", UNAUTHORIZED)],
        )],
    );
    let row = door_install(&packs, &record, fake).await;
    // The check comes before `ready`, and what comes after it is not asked
    // while the pull waits.
    assert_eq!(row.len(), 1, "{row:#?}");
    assert_eq!(row[0].name, "pull-secret");
    assert_eq!(
        row[0].result,
        CheckResult::Unknown,
        "a wait, not a failure of the step"
    );
    assert_eq!(row[0].evidence, DOOR_WAITS);
}

/// The same wait, asked while the GitOps engine does not yet report the
/// step applied: the record the keeper makes the step's status with.
#[tokio::test]
async fn the_door_s_pull_wait_is_found_before_the_step_is_applied() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(
        &packs,
        vec![door_pod(
            &packs,
            "door-7d9f-a",
            &[("key-relay", "ErrImagePull", UNAUTHORIZED)],
        )],
    );
    let component = record.platforms[&lab()].component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    let wait = checks(fake)
        .step_pull_wait(&lab(), component, pack, step)
        .await
        .expect("a wait");
    assert_eq!(
        (wait.name.as_str(), wait.result, wait.evidence.as_str()),
        ("pull-secret", CheckResult::Unknown, DOOR_WAITS)
    );
}

/// An upgrade of the door: the old pods still serve, a new one cannot pull
/// the new release's image. The same words, the same wait.
#[tokio::test]
async fn an_upgrade_s_new_door_pod_that_cannot_pull_is_said_while_old_pods_serve() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(
        &packs,
        vec![
            door_pod(&packs, "door-5c8d-a", &[]),
            door_pod(&packs, "door-5c8d-b", &[]),
            door_pod(
                &packs,
                "door-7d9f-a",
                &[("key-relay", "ErrImagePull", UNAUTHORIZED)],
            ),
        ],
    );
    let component = record.platforms[&lab()].component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack
        .steps
        .upgrade
        .iter()
        .find(|s| s.id.as_str() == "door")
        .unwrap();
    let checker = checks(fake);
    let wait = checker
        .step_pull_wait(&lab(), component, pack, step)
        .await
        .expect("a wait");
    assert_eq!(wait.evidence, DOOR_WAITS);
    let row = checker.check(&lab(), component, pack, step).await;
    assert_eq!(
        row.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["pull-secret"]
    );
    assert_eq!(row[0].evidence, DOOR_WAITS);
}

/// Envoy's image comes from where the release pins it, or the charter's
/// mirror: a door pod whose Envoy cannot pull is no wait for the user's
/// pull Secret, and is left to `ready` and the engine's words.
#[tokio::test]
async fn a_door_pod_whose_envoy_cannot_pull_says_nothing_of_the_pull_secret() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(
        &packs,
        vec![door_pod(
            &packs,
            "door-7d9f-a",
            &[("envoy", "ImagePullBackOff", "Back-off pulling image")],
        )],
    );
    let component = record.platforms[&lab()].component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    let checker = checks(fake);
    assert_eq!(
        checker.step_pull_wait(&lab(), component, pack, step).await,
        None
    );
    let row = checker.check(&lab(), component, pack, step).await;
    assert_eq!(row[0].name, "pull-secret");
    assert_eq!(row[0].result, CheckResult::Passed, "{}", row[0].evidence);
    assert_eq!(
        row[0].evidence,
        "no key-relay container of tenir-door waits to pull its image"
    );
    assert_eq!(row.len(), 5, "the other checks are asked: {row:#?}");
}

/// A key relay that serves no key says why, and the check's evidence
/// repeats it, on one line, of plain characters, so that the undo's pull
/// request and the decision say why the door failed.
#[tokio::test]
async fn a_key_check_that_fails_says_what_the_relay_said() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    fake.answers.insert(
        "/keys/pod".into(),
        (
            503,
            "serving no key set: the API server's discovery document names the issuer https://issuer.example/v1/clusters/c, not https://kubernetes.default.svc.cluster.local; the keys it serves are another issuer's\n".into(),
        ),
    );
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/pod-keys").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert_eq!(
        found.evidence,
        "http://door-status.tenir-door.svc:8090/keys/pod answered 503, saying: `serving no key set: the API server's discovery document names the issuer https://issuer.example/v1/clusters/c, not https://kubernetes.default.svc.cluster.local; the keys it serves are another issuer's`"
    );
    // What another pod says cannot format, link or mention, nor run on.
    let (record, mut fake) = with_a_door(&packs);
    fake.answers.insert(
        "/keys/actor".into(),
        (
            502,
            format!(
                "\n\n  <b>[click](https://x.example)</b> `@ops` #1 **now**\nsecond line {}",
                "z".repeat(400)
            ),
        ),
    );
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/actor-keys").unwrap();
    assert_eq!(found.result, CheckResult::Failed, "{}", found.evidence);
    assert_eq!(
        found.evidence,
        "http://door-status.tenir-door.svc:8090/keys/actor answered 502, saying: `?b??click?(https://x.example)?/b? ??ops? ?1 ??now??`"
    );
    let words = tenir_keeper::checks::platform::said(&"y".repeat(400)).unwrap();
    assert_eq!(words.len(), tenir_keeper::checks::platform::SAID_CHARS + 3);
    assert!(words.ends_with("..."));
    // An answer with no body says only its code, as before.
    let (record, mut fake) = with_a_door(&packs);
    fake.answers
        .insert("/keys/pod".into(), (503, "\r\n".into()));
    let row = checks(fake).platform(&record, &lab(), &packs).await;
    let found = row.iter().find(|r| r.name == "door/pod-keys").unwrap();
    assert_eq!(
        found.evidence,
        "http://door-status.tenir-door.svc:8090/keys/pod answered 503"
    );
}

#[tokio::test]
async fn once_the_user_has_made_the_pull_secret_the_door_s_install_goes_on() {
    let packs = Index::builtin().unwrap();
    // The kubelet retried the pull: no pod waits to pull any more.
    let (record, fake) = door_with_pods(&packs, vec![door_pod(&packs, "door-7d9f-a", &[])]);
    let row = door_install(&packs, &record, fake).await;
    let names: Vec<&str> = row.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        ["pull-secret", "ready", "routes", "pod-keys", "actor-keys"]
    );
    assert_eq!(failing(&row), Vec::<(String, String)>::new());
}

/// Without a pull Secret in the charter, the check reads the door's account
/// and lists no pods.
#[tokio::test]
async fn with_no_pull_secret_in_the_charter_the_door_lists_no_pods() {
    let packs = Index::builtin().unwrap();
    let (record, mut fake) = with_a_door(&packs);
    // Pods that wait for another reason are no pull Secret's wait.
    fake.namespace_pods.insert(
        "tenir-door".into(),
        vec![door_pod(
            &packs,
            "door-7d9f-a",
            &[("key-relay", "ErrImagePull", "not found")],
        )],
    );
    let checker = checks(fake);
    let platform = &record.platforms[&lab()];
    let component = platform.component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    let row = checker.check(&lab(), component, pack, step).await;
    assert_eq!(row[0].name, "pull-secret");
    assert_eq!(row[0].result, CheckResult::Passed, "{}", row[0].evidence);
    assert_eq!(row[0].evidence, "tenir-door/door names no pull Secret");
    assert_eq!(row.len(), 5, "{row:#?}");
    assert_eq!(
        checker.step_pull_wait(&lab(), component, pack, step).await,
        None
    );
    assert!(
        checker.probe.listed.lock().unwrap().is_empty(),
        "no pod is listed"
    );
}

/// A team's runs namespace: the session driver's pod, by its label, and a
/// task's pod of the team, which runs its owner's image.
fn runs_pods(driver_waits: bool) -> Vec<Pod> {
    use tenir_packs::render::session_driver::{NAME, POD_LABEL};
    let task = pod_of(
        "triage-28f1-x",
        serde_json::json!({ "app.kubernetes.io/name": "triage" }),
        &[("task", "ghcr.io/acme/triage:1.2.0")],
        &[(
            "task",
            "ImagePullBackOff",
            "Back-off pulling image \"ghcr.io/acme/triage:1.2.0\"",
        )],
    );
    let driver = pod_of(
        "session-driver-0",
        serde_json::json!({ POD_LABEL: NAME }),
        &[(NAME, TENIR)],
        if driver_waits {
            &[(NAME, "ErrImagePull", "manifest unknown")]
        } else {
            &[]
        },
    );
    vec![task, driver]
}

/// A task's pod that cannot pull its owner's image says nothing in an
/// agent's status: only the driver's pods, and Tenir's image, are read.
#[tokio::test]
async fn a_task_s_pod_that_cannot_pull_is_not_said_as_the_session_driver_s() {
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.namespace_pods
        .insert("tenir-runs-growth".into(), runs_pods(false));
    let checker = checks(fake);
    assert_eq!(
        checker
            .driver_pull_wait("tenir-runs-growth", "acme-registry-pull", TENIR)
            .await,
        None
    );
    assert_eq!(
        *checker.probe.listed.lock().unwrap(),
        [(
            "tenir-runs-growth".to_owned(),
            Some("app.kubernetes.io/name=session-driver".to_owned())
        )]
    );
}

#[tokio::test]
async fn a_session_driver_that_cannot_pull_tenir_s_image_is_said() {
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.namespace_pods
        .insert("tenir-runs-growth".into(), runs_pods(true));
    let checker = checks(fake);
    assert_eq!(
        checker
            .driver_pull_wait("tenir-runs-growth", "acme-registry-pull", TENIR)
            .await
            .as_deref(),
        Some(
            "its team's session driver cannot pull Tenir's image: pod session-driver-0 (session-driver) in namespace tenir-runs-growth cannot pull ghcr.io/tenir-dev/tenir:0.3.0: manifest unknown. The registry did not refuse the caller, so the pull Secret acme-registry-pull is not the cause: the image's name or tag, or the registry, is; the pull is retried by itself"
        ),
        "for a cause no pull Secret answers, the words name no Secret as the fix"
    );
    // A driver rendered with another image than Tenir's is not said.
    assert_eq!(
        checker
            .driver_pull_wait(
                "tenir-runs-growth",
                "acme-registry-pull",
                "ghcr.io/tenir-dev/tenir:0.4.0"
            )
            .await,
        None
    );
}

/// The kubelet's message is cut, kept on one line, and nothing in it that
/// could carry a credential is said.
#[test]
fn the_kubelet_s_message_is_cut_and_scrubbed() {
    use tenir_keeper::checks::platform::kubelet_message;
    assert_eq!(
        kubelet_message(
            "pull from https://user:p4ss@registry.example/v2/x?token=abc&x=1 failed:\n Authorization: Bearer eyJhbGciOi.payload.sig"
        ),
        "pull from https://registry.example/v2/x?token=…&x=… failed: Authorization: Bearer …"
    );
    let digest = format!("ghcr.io/tenir-dev/tenir@sha256:{}", "a".repeat(64));
    assert_eq!(
        kubelet_message(&format!("{digest}: not found")),
        format!("{digest}: not found")
    );
    assert_eq!(
        kubelet_message(&format!("token {} refused", "Zx9".repeat(12))),
        "token … refused"
    );
    // The end is kept, from the start of a word: the runtime names the
    // image before the cause.
    let long = format!("{} 401 Unauthorized", "x ".repeat(400));
    let cut = kubelet_message(&long);
    assert!(cut.chars().count() <= 301, "{cut}");
    assert!(cut.starts_with("…x x "), "{cut}");
    assert!(cut.ends_with("x 401 Unauthorized"), "{cut}");
}

/// What the scrubbing spares: a registry's host and a path, and words like
/// `no basic auth credentials`. What it takes out: a URL's user-info, a
/// query's values, a `Bearer` or `Basic` value, and long token-like words.
#[test]
fn the_scrubbing_keeps_a_registry_s_host_and_path_and_takes_out_credentials() {
    use tenir_keeper::checks::platform::kubelet_message;
    // ECR: a long host, and containerd's words for a pull without
    // credentials.
    let ecr = "failed to resolve reference \"123456789012.dkr.ecr.eu-west-1.amazonaws.com/tenir:0.3.0\": unexpected status from HEAD request to https://123456789012.dkr.ecr.eu-west-1.amazonaws.com/v2/tenir/manifests/0.3.0: 401 Unauthorized";
    assert_eq!(kubelet_message(ecr), ecr);
    let basic = "failed to resolve reference \"123456789012.dkr.ecr.eu-west-1.amazonaws.com/tenir:0.3.0\": pull access denied, repository does not exist or may require authorization: authorization failed: no basic auth credentials";
    assert_eq!(kubelet_message(basic), basic);
    // ghcr.io: a registry's path, and a long path word with no digit.
    let ghcr = "unexpected status from HEAD request to https://ghcr.io/v2/tenir-dev/agentservicesreleasecandidates/manifests/0.3.0: 403 Forbidden";
    assert_eq!(kubelet_message(ghcr), ghcr);
    // A challenge's realm is no credential.
    let realm = "www-authenticate: Basic realm=\"https://auth.example/token\"";
    assert_eq!(kubelet_message(realm), realm);
    // Each kind of credential.
    assert_eq!(
        kubelet_message("GET https://robot:s3cr3t@ghcr.io/token: 401 Unauthorized"),
        "GET https://ghcr.io/token: 401 Unauthorized"
    );
    assert_eq!(
        kubelet_message(
            "GET https://ghcr.io/token?scope=repository%3Atenir%3Apull&service=ghcr.io&token=abc123: 401 Unauthorized"
        ),
        "GET https://ghcr.io/token?scope=…&service=…&token=…: 401 Unauthorized"
    );
    assert_eq!(
        kubelet_message(
            "Authorization: Bearer eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJyb2JvdCJ9.c2lnbmF0dXJl refused"
        ),
        "Authorization: Bearer … refused"
    );
    assert_eq!(
        kubelet_message("Authorization: Basic cm9ib3Q6czNjcjN0 refused"),
        "Authorization: Basic … refused"
    );
    assert_eq!(
        kubelet_message("token ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 refused"),
        "token … refused"
    );
}

/// containerd's and CRI-O's texts, as the kubelet gives them: a refusal of
/// the caller, which a pull Secret answers, is told from any other failure
/// of a pull.
#[test]
fn each_runtime_s_refusal_of_the_caller_is_told_from_other_pull_failures() {
    use tenir_keeper::checks::platform::{PullCause, judge};
    let ghcr = "ghcr.io/tenir-dev/tenir:0.3.0";
    let hub = "docker.io/acme/tenir:0.3.0";
    let ecr = "123456789012.dkr.ecr.eu-west-1.amazonaws.com/tenir:0.3.0";
    let refusals = [
        // containerd: ghcr.io refuses an anonymous token.
        (
            ghcr,
            format!(
                "rpc error: code = Unknown desc = failed to pull and unpack image \"{ghcr}\": failed to resolve reference \"{ghcr}\": failed to authorize: failed to fetch anonymous token: unexpected status from GET request to https://ghcr.io/token?scope=repository%3Atenir-dev%2Ftenir%3Apull&service=ghcr.io: 401 Unauthorized"
            ),
        ),
        // containerd: Docker Hub, a private or missing repository.
        (
            hub,
            format!(
                "rpc error: code = Unknown desc = failed to pull and unpack image \"{hub}\": failed to resolve reference \"{hub}\": pull access denied, repository does not exist or may require authorization: server message: insufficient_scope: authorization failed"
            ),
        ),
        // containerd: ECR asks for basic auth, and the pull has none.
        (
            ecr,
            format!(
                "rpc error: code = Unknown desc = failed to pull and unpack image \"{ecr}\": failed to resolve reference \"{ecr}\": pull access denied, repository does not exist or may require authorization: authorization failed: no basic auth credentials"
            ),
        ),
        // containerd: a registry that forbids the caller.
        (
            ghcr,
            format!(
                "failed to pull and unpack image \"{ghcr}\": failed to resolve reference \"{ghcr}\": unexpected status from HEAD request to https://ghcr.io/v2/tenir-dev/tenir/manifests/0.3.0: 403 Forbidden"
            ),
        ),
        // CRI-O, through containers/image: the UNAUTHORIZED code's message.
        (
            ghcr,
            format!(
                "rpc error: code = Unknown desc = initializing source docker://{ghcr}: reading manifest 0.3.0 in ghcr.io/tenir-dev/tenir: authentication required"
            ),
        ),
        // CRI-O: the DENIED code's message.
        (
            hub,
            format!(
                "rpc error: code = Unknown desc = initializing source docker://{hub}: reading manifest 0.3.0 in docker.io/acme/tenir: requested access to the resource is denied"
            ),
        ),
        // CRI-O: a token the registry does not give for these credentials.
        (
            hub,
            format!(
                "rpc error: code = Unknown desc = initializing source docker://{hub}: unable to retrieve auth token: invalid username/password: unauthorized: incorrect username or password"
            ),
        ),
    ];
    for (image, text) in &refusals {
        assert_eq!(
            judge(image, Some(text)),
            PullCause::Refused(text.clone()),
            "{text}"
        );
    }
    let tagged = "ghcr.io/tenir-dev/tenir:401";
    let others = [
        // containerd: no such tag.
        (
            ghcr,
            format!(
                "rpc error: code = NotFound desc = failed to pull and unpack image \"{ghcr}\": failed to resolve reference \"{ghcr}\": {ghcr}: not found"
            ),
        ),
        // A tag that reads as a status is not one.
        (
            tagged,
            format!(
                "rpc error: code = NotFound desc = failed to pull and unpack image \"{tagged}\": failed to resolve reference \"{tagged}\": {tagged}: not found"
            ),
        ),
        // containerd: a host that does not resolve, and one that does not answer.
        (
            ghcr,
            format!(
                "rpc error: code = Unknown desc = failed to pull and unpack image \"{ghcr}\": failed to resolve reference \"{ghcr}\": failed to do request: Head \"https://ghcr.io/v2/tenir-dev/tenir/manifests/0.3.0\": dial tcp: lookup ghcr.io on 10.96.0.10:53: no such host"
            ),
        ),
        (
            ghcr,
            format!(
                "rpc error: code = DeadlineExceeded desc = failed to pull and unpack image \"{ghcr}\": failed to resolve reference \"{ghcr}\": failed to do request: Head \"https://ghcr.io/v2/tenir-dev/tenir/manifests/0.3.0\": dial tcp 140.82.121.34:443: i/o timeout"
            ),
        ),
        // containerd: Docker Hub's rate limit.
        (
            hub,
            format!(
                "failed to pull and unpack image \"{hub}\": failed to resolve reference \"{hub}\": unexpected status from HEAD request to https://registry-1.docker.io/v2/acme/tenir/manifests/0.3.0: 429 Too Many Requests"
            ),
        ),
        // CRI-O: no such tag, and no such host.
        (
            ghcr,
            "rpc error: code = Unknown desc = reading manifest 0.3.0 in ghcr.io/tenir-dev/tenir: manifest unknown".to_owned(),
        ),
        (
            ghcr,
            format!(
                "rpc error: code = Unknown desc = initializing source docker://{ghcr}: pinging container registry ghcr.io: Get \"https://ghcr.io/v2/\": dial tcp: lookup ghcr.io: no such host"
            ),
        ),
        // CRI-O: a registry that refuses the connection (RegistryUnavailable).
        (
            ghcr,
            format!(
                "image pull failed for {ghcr} because the registry is unavailable: pinging container registry ghcr.io: Get \"https://ghcr.io/v2/\": dial tcp 140.82.121.34:443: connect: connection refused"
            ),
        ),
    ];
    for (image, text) in &others {
        assert_eq!(
            judge(image, Some(text)),
            PullCause::Other(text.clone()),
            "{text}"
        );
    }
    assert_eq!(judge(ghcr, None), PullCause::NotKnownYet);
}

/// The door's relay, as the kubelet says it at each look.
fn relay_waits(packs: &Index, reason: &str, message: &str) -> Vec<Pod> {
    vec![door_pod(
        packs,
        "door-7d9f-a",
        &[("key-relay", reason, message)],
    )]
}

/// containerd's words when the registry has no such tag.
const NOT_FOUND: &str = "rpc error: code = NotFound desc = failed to pull and unpack image \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to resolve reference \"ghcr.io/tenir-dev/tenir:0.3.0\": ghcr.io/tenir-dev/tenir:0.3.0: not found";

/// The kubelet's message while it backs off, before Kubernetes 1.32: no
/// cause.
const BACK_OFF: &str = "Back-off pulling image \"ghcr.io/tenir-dev/tenir:0.3.0\"";

/// The door's install step's pull wait, at one look.
async fn door_pull_wait(
    checker: &PlatformChecks<Fake>,
    record: &Snapshot,
    packs: &Index,
) -> Option<CheckRecord> {
    let component = record.platforms[&lab()].component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    checker.step_pull_wait(&lab(), component, pack, step).await
}

/// The registry refused the caller, then the kubelet backs off and its
/// message has no cause: the cause last seen still holds the step, and is
/// said.
#[tokio::test]
async fn a_back_off_after_a_refusal_still_waits_for_the_secret() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(&packs, relay_waits(&packs, "ErrImagePull", UNAUTHORIZED));
    let mut checker = checks(fake);
    let first = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (first.result, first.evidence.as_str()),
        (CheckResult::Unknown, DOOR_WAITS)
    );
    checker.probe.namespace_pods.insert(
        "tenir-door".into(),
        relay_waits(&packs, "ImagePullBackOff", BACK_OFF),
    );
    let backing_off = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (backing_off.result, backing_off.evidence.as_str()),
        (CheckResult::Unknown, DOOR_WAITS)
    );
}

/// The registry has no such tag, then the kubelet backs off: the cause last
/// seen is no refusal, so the step's time runs, and the words name no
/// Secret as the fix.
#[tokio::test]
async fn a_back_off_after_not_found_does_not_wait() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(&packs, relay_waits(&packs, "ErrImagePull", NOT_FOUND));
    let mut checker = checks(fake);
    let said = "a pod of tenir-door cannot pull Tenir's image for a cause no pull Secret answers, and the step's time to apply runs: pod door-7d9f-a (key-relay) in namespace tenir-door cannot pull ghcr.io/tenir-dev/tenir:0.3.0: rpc error: code = NotFound desc = failed to pull and unpack image \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to resolve reference \"ghcr.io/tenir-dev/tenir:0.3.0\": ghcr.io/tenir-dev/tenir:0.3.0: not found. The registry did not refuse the caller, so the pull Secret acme-registry-pull is not the cause: the image's name or tag, or the registry, is; the pull is retried by itself";
    let first = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (first.result, first.evidence.as_str()),
        (CheckResult::Failed, said)
    );
    checker.probe.namespace_pods.insert(
        "tenir-door".into(),
        relay_waits(&packs, "ImagePullBackOff", BACK_OFF),
    );
    let backing_off = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (backing_off.result, backing_off.evidence.as_str()),
        (CheckResult::Failed, said)
    );
    // Once the step is applied, the check fails the step all the same.
    let component = record.platforms[&lab()].component("door").unwrap();
    let pack = packs.get("door").unwrap();
    let step = pack.steps.install.first().unwrap();
    let row = checker.check(&lab(), component, pack, step).await;
    assert_eq!(
        row.iter()
            .map(|r| (r.name.as_str(), r.result, r.evidence.as_str()))
            .collect::<Vec<_>>(),
        [("pull-secret", CheckResult::Failed, said)]
    );
}

/// A back-off whose cause the keeper never saw (it started before the
/// keeper looked): a wait for the Secret until a cause is seen, and the
/// words say the cause is not known yet.
#[tokio::test]
async fn a_back_off_whose_cause_was_never_seen_waits_and_says_so() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(&packs, relay_waits(&packs, "ImagePullBackOff", BACK_OFF));
    let mut checker = checks(fake);
    let wait = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (wait.result, wait.evidence.as_str()),
        (
            CheckResult::Unknown,
            "waits until no pod of tenir-door waits to pull Tenir's image: pod door-7d9f-a (key-relay) in namespace tenir-door cannot pull ghcr.io/tenir-dev/tenir:0.3.0: the kubelet backs off, and the cause is not known yet. The charter's registry.pullSecret names the Secret acme-registry-pull: if it is not in namespace tenir-door, the user makes it there (Tenir writes none); the pull is retried by itself"
        )
    );
    // The next failed pull says the cause.
    checker.probe.namespace_pods.insert(
        "tenir-door".into(),
        relay_waits(&packs, "ErrImagePull", NOT_FOUND),
    );
    let seen = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(seen.result, CheckResult::Failed, "{}", seen.evidence);
}

/// Since Kubernetes 1.32 the kubelet's back-off message carries the last
/// failed pull's reason and cause: it is judged by it, with nothing seen
/// before.
#[tokio::test]
async fn a_back_off_that_carries_its_cause_is_judged_by_it() {
    let packs = Index::builtin().unwrap();
    let (record, fake) = door_with_pods(
        &packs,
        relay_waits(
            &packs,
            "ImagePullBackOff",
            &format!("{BACK_OFF}: ErrImagePull: {NOT_FOUND}"),
        ),
    );
    let checker = checks(fake);
    let wait = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(wait.result, CheckResult::Failed, "{}", wait.evidence);
    assert!(
        wait.evidence
            .contains("cannot pull ghcr.io/tenir-dev/tenir:0.3.0: rpc error: code = NotFound"),
        "{}",
        wait.evidence
    );
    let (record, fake) = door_with_pods(
        &packs,
        relay_waits(
            &packs,
            "ImagePullBackOff",
            &format!("{BACK_OFF}: ErrImagePull: {UNAUTHORIZED}"),
        ),
    );
    let checker = checks(fake);
    let wait = door_pull_wait(&checker, &record, &packs).await.unwrap();
    assert_eq!(
        (wait.result, wait.evidence.as_str()),
        (CheckResult::Unknown, DOOR_WAITS)
    );
}

/// A team's session driver refused by the registry: its words name the
/// Secret the user makes, as the door's do.
#[tokio::test]
async fn a_session_driver_refused_by_the_registry_names_the_pull_secret() {
    use tenir_packs::render::session_driver::{NAME, POD_LABEL};
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.namespace_pods.insert(
        "tenir-runs-growth".into(),
        vec![pod_of(
            "session-driver-0",
            serde_json::json!({ POD_LABEL: NAME }),
            &[(NAME, TENIR)],
            &[(NAME, "ErrImagePull", UNAUTHORIZED)],
        )],
    );
    let checker = checks(fake);
    assert_eq!(
        checker
            .driver_pull_wait("tenir-runs-growth", "acme-registry-pull", TENIR)
            .await
            .as_deref(),
        Some(
            "its team's session driver waits until its pods can pull Tenir's image: pod session-driver-0 (session-driver) in namespace tenir-runs-growth cannot pull ghcr.io/tenir-dev/tenir:0.3.0: failed to pull and unpack image \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to resolve reference \"ghcr.io/tenir-dev/tenir:0.3.0\": failed to authorize: failed to fetch oauth token: unexpected status from GET request to https://ghcr.io/token?scope=…&service=…: 401 Unauthorized. The charter's registry.pullSecret names the Secret acme-registry-pull: if it is not in namespace tenir-runs-growth, the user makes it there (Tenir writes none); the pull is retried by itself"
        )
    );
}

/// A team's driver Lease, held by `holder`, lasting `seconds`, at version
/// 100; `renews` writes it again before every read.
fn driver_lease(holder: &str, seconds: i64, renews: bool) -> (LeaseRead, bool) {
    (
        LeaseRead {
            holder: holder.into(),
            version: "100".into(),
            seconds: Some(seconds),
        },
        renews,
    )
}

fn growth_lease() -> (String, String) {
    (
        "tenir-runs-growth".to_owned(),
        "tenir-session-driver".to_owned(),
    )
}

/// What the checker says of growth's driver: nothing when it leads.
async fn growth_down(checker: &PlatformChecks<Fake>) -> Vec<String> {
    checker
        .drivers_down(&[Name::new("growth").unwrap()])
        .await
        .into_iter()
        .map(|d| d.why)
        .collect()
}

/// A team's driver leads while its Lease has a holder that this keeper sees
/// renew it and a replica is ready; each other state says why it does not,
/// and a cluster that cannot be read is no leader either.
#[tokio::test]
async fn a_team_s_driver_leads_only_with_a_renewed_lease_and_a_ready_replica() {
    let packs = Index::builtin().unwrap();
    let lease = growth_lease();
    let driver = ("tenir-runs-growth".to_owned(), "session-driver".to_owned());

    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(lease.clone(), driver_lease("session-driver-0", 15, true));
    assert!(
        growth_down(&checks(fake)).await.is_empty(),
        "a renewed lease and a ready replica lead"
    );

    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(lease.clone(), driver_lease("", 15, true));
    assert!(growth_down(&checks(fake)).await[0].contains("has no holder"));

    let fake = Fake::healthy(&packs);
    assert!(
        growth_down(&checks(fake)).await[0]
            .contains("Lease tenir-runs-growth/tenir-session-driver does not exist")
    );

    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(lease.clone(), driver_lease("session-driver-0", 15, true));
    fake.ready.insert(driver.clone(), 0);
    assert!(growth_down(&checks(fake)).await[0].contains("0 of 1 replicas ready"));

    let mut fake = Fake::healthy(&packs);
    fake.missing.insert(driver);
    assert!(
        growth_down(&checks(fake)).await[0]
            .contains("Deployment tenir-runs-growth/session-driver does not exist")
    );

    let mut fake = Fake::healthy(&packs);
    fake.unreachable = true;
    assert!(growth_down(&checks(fake)).await[0].contains("could not be read"));
}

/// A holder that is not a ready pod of the driver's Deployment leads no
/// session, however fresh its lease: a pod that is gone, or does not serve.
#[tokio::test]
async fn a_lease_held_by_no_ready_pod_of_the_driver_does_not_lead() {
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.leases.insert(
        growth_lease(),
        driver_lease("session-driver-gone", 15, true),
    );
    fake.ready_pods.insert(
        "tenir-runs-growth".into(),
        vec!["session-driver-0".into(), "session-driver-1".into()],
    );
    assert_eq!(
        growth_down(&checks(fake)).await,
        [
            "Lease tenir-runs-growth/tenir-session-driver is held by session-driver-gone, which is not a ready pod of Deployment tenir-runs-growth/session-driver (ready: session-driver-0, session-driver-1)"
        ]
    );
    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(growth_lease(), driver_lease("session-driver-0", 15, true));
    fake.ready_pods
        .insert("tenir-runs-growth".into(), Vec::new());
    assert!(growth_down(&checks(fake)).await[0].ends_with("(none is ready)"));
}

/// The Deployment reads and the Lease does not: the driver is no leader,
/// and the words name the Lease's read.
#[tokio::test]
async fn a_driver_whose_lease_cannot_be_read_does_not_lead() {
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(growth_lease(), driver_lease("session-driver-0", 15, true));
    fake.leases_unreadable = true;
    let said = growth_down(&checks(fake)).await;
    assert_eq!(
        said,
        [
            "Lease tenir-runs-growth/tenir-session-driver could not be read: the API server did not answer"
        ]
    );
}

/// Whether a driver leads is judged by what this keeper sees change, on its
/// own clock, and never by the time the holder wrote: the keeper reads no
/// renewal time, so a holder whose clock is far ahead of the keeper's or
/// far behind it leads while it renews and stops leading once it stops.
/// A first look proves nothing: a lease that the keeper has not yet seen
/// written, nor unchanged for its duration, does not lead yet.
#[tokio::test]
async fn a_driver_is_judged_by_the_keeper_s_own_clock_whatever_the_holder_s() {
    let packs = Index::builtin().unwrap();
    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(growth_lease(), driver_lease("session-driver-0", 1, false));
    let checker = checks(fake);
    // First looks, all at one version: not yet seen renewed.
    let said = growth_down(&checker).await;
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains("held by session-driver-0, has not been seen renewed yet: this keeper has seen it at version 100 for 0 s of its 1 s, and looks again"),
        "{said:?}"
    );
    // Unchanged for its whole duration on the keeper's clock: stale.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let said = growth_down(&checker).await;
    assert!(
        said[0].contains("has not changed in the 1 s this keeper has seen it at version 100, and lasts 1 s: its holder stopped renewing it"),
        "{said:?}"
    );
    // The holder writes it again: it leads, from that look on.
    let mut fake = Fake::healthy(&packs);
    fake.leases
        .insert(growth_lease(), driver_lease("session-driver-0", 1, true));
    let checker = checks(fake);
    assert!(growth_down(&checker).await.is_empty());
    assert!(growth_down(&checker).await.is_empty());
}
