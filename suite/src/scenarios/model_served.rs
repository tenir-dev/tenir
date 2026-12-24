// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One model, served and called, on a cluster that has nothing for agents.
//!
//! The record's charter lets a team serve models and allows nothing else.
//! The scenario writes `platform.yaml` as the keeper would, one step at a
//! time, Tenir's own code renders it, and Argo CD applies it from Git:
//!
//! 1. Argo CD, after `tenir install`;
//! 2. cert-manager, KServe, the models' door and Prometheus;
//! 3. a model with one version that is being proven, whose files are in a
//!    volume already;
//! 4. the same version, serving.
//!
//! It checks that:
//!
//! - the platform settles with everything models need and nothing agents need;
//! - the model reads Ready;
//! - while it is proven, its proof is answered and its caller is told to wait;
//! - then the caller that the model names gets a streamed answer;
//! - a caller that it does not name is refused;
//! - the class that a request names reaches the router as its priority;
//! - no pod reaches the model's server or its router around the door;
//! - nothing in the cluster restarts in a loop.
//!
//! llm-d's inference simulator stands in for the model server, on a GPU that
//! does not exist ([`crate::packs::simulated_engine`]). Everything else is
//! what a cluster of a user would run. The keeper takes no part yet: models
//! are off in what Tenir ships, where the gate refuses them, and nothing here
//! asks the gate.
//!
//! What it saw is kept under `<work>/model-served`, whether it passes or not.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tenir_githost::Files;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, model, model_door, render};
use tenir_record::model::{ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::platform::{Component, Parameter, Platform, PlatformKind};
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot, Version};

use super::common::{self, ArgoImages, lab};
use crate::cluster::{Cluster, wait_until};
use crate::images;
use crate::record::{IN_CLUSTER_URL, Record};

const TEAM: &str = "support";
const MODEL: &str = "support-assistant";
/// The claim that the model's source names, and the class of
/// `suite/cluster/models-up.sh`, whose volume holds the files.
const CLAIM: &str = "files";
const CLASS: &str = "suite-models";
/// The callers' namespace, the account that the model names, and one that it
/// does not.
const CALLERS: &str = "support-apps";
const NAMED: &str = "assistant";
const STRANGER: &str = "stranger";
/// What the callers' pods run: curl's own image.
const CURL: &str = "quay.io/curl/curl:8.24.0@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c";

/// What models need, beside the GitOps engine.
const FOR_MODELS: [(&str, &str); 4] = [
    (
        "cert-manager",
        "KServe's webhook and the models' door take their certificates from cert-manager.",
    ),
    ("kserve", "Models run under KServe."),
    ("model-door", "Models are served through the door."),
    ("prometheus", "Tenir reads the models' numbers from it."),
];

/// Argo CD's applications once what models need is in the record. The fourth,
/// `tenir-apps`, has nothing to apply in a record without tasks.
const APPLICATIONS: [&str; 3] = ["tenir-system", "tenir-serving", "tenir-models"];

/// The namespaces and the kinds that only agents and tasks bring.
const OF_AGENTS: [&str; 5] = [
    "ate-system",
    "ax-system",
    "tenir-workers",
    "tenir-door",
    "tenir-install",
];
const KINDS_OF_AGENTS: &str = ".ate.dev";

const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// How long the cluster is left alone while its restarts are counted.
const QUIET: Duration = Duration::from_secs(60);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster)?;
    let load = Load::start(cluster);
    let outcome = scenario(cluster, &trace, &load).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.part("what is kept of the run");
    load.told(&trace, "the whole scenario", Duration::ZERO);
    trace.collect(cluster);
    trace.times();
    outcome
}

async fn scenario(cluster: &Cluster, trace: &Trace, load: &Load) -> anyhow::Result<()> {
    trace.part("the images");
    crate::packs::simulated_engine(
        &std::env::var("TENIR_SUITE_ENGINE").context("TENIR_SUITE_ENGINE is not set")?,
    )?;
    let packs = common::packs()?;
    let charter = common::charters_at_the_cluster_registry(common::model_served_files()?)?;
    let start = platform(&packs, &["argo-cd"], Vec::new())?;
    let needs: Vec<&str> = ["argo-cd"]
        .into_iter()
        .chain(FOR_MODELS.map(|(name, _)| name))
        .collect();
    let whole = platform(&packs, &needs, Vec::new())?;
    let (snapshot, _) = Snapshot::from_files(present(&charter));
    let mirror = snapshot
        .charters
        .get(&lab())
        .and_then(|c| c.registry())
        .and_then(|r| r.mirror())
        .context("the charter names no mirror")?;
    images::copy_all(&tenir_packs::mirror::copies(&packs, &whole, mirror))?;
    load_tenir_image(cluster, &packs, trace)?;

    trace.part("Argo CD, from the record");
    let record = Record::create(&rendered(&charter, start, &packs)?)?;
    let head = record.publish(cluster)?;
    common::install_tenir_alone(
        cluster,
        &common::inputs()?.keeper_image,
        ArgoImages::Installed,
    )?;
    settled(cluster, &head, &["tenir-system"], minutes(10)).await?;

    trace.part("what models need");
    let step = |platform, message: &str| -> anyhow::Result<String> {
        let files = rendered(&charter, platform, &packs)?;
        trace.keep(&files);
        record.commit(&files, message)?;
        record.publish(cluster)
    };
    let head = step(whole, "Install what models need")?;
    settled(cluster, &head, &APPLICATIONS, minutes(15)).await?;
    let brought = brought_for_agents(cluster)?;
    ensure!(
        brought.is_empty(),
        "the platform for models has what only agents need: {}",
        brought.join(", ")
    );
    trace.say("CHECKED: the platform settled with cert-manager, KServe, the models' door and Prometheus, and with nothing that only agents need");

    trace.part("the model, from its files to Ready");
    let proving = placed(&charter, ModelPhase::Proving, 0)?;
    let version = proving.versions[0].clone();
    let served = Served::of(&proving, &version);
    let head = step(
        platform(&packs, &needs, vec![proving.clone()])?,
        "Place the model support-assistant",
    )?;
    wait_until("the namespace of the team's models", minutes(5), || async {
        Ok(cluster
            .kubectl(&["get", "namespace", &served.namespace, "-o", "name"])
            .map(drop)
            .map_err(|e| format!("{e:#}")))
    })
    .await?;
    cluster.kubectl_with(&APPLY, Some(claim(&served.namespace).as_bytes()))?;
    wait_until("the model reads Ready", minutes(10), || async {
        Ok(ready(cluster, &served))
    })
    .await?;
    settled(cluster, &head, &APPLICATIONS, minutes(5)).await?;
    trace.say(format!(
        "CHECKED: the model reads Ready, as {}",
        served.name
    ));

    trace.part("the proof's way in");
    let authority = cluster.kubectl(&[
        "-n",
        model_door::NAMESPACE,
        "get",
        "configmap",
        model_door::CA_CONFIG_MAP,
        "-o",
        "jsonpath={.data.ca\\.crt}",
    ])?;
    ensure!(
        authority.contains("BEGIN CERTIFICATE"),
        "the door's authority is not in the ConfigMap {}",
        model_door::CA_CONFIG_MAP
    );
    let accounts = json!({ "apiVersion": "v1", "kind": "List", "items": [
        { "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": CALLERS } },
        { "apiVersion": "v1", "kind": "ServiceAccount", "metadata": { "name": NAMED, "namespace": CALLERS } },
        { "apiVersion": "v1", "kind": "ServiceAccount", "metadata": { "name": STRANGER, "namespace": CALLERS } },
    ] });
    cluster.kubectl_with(&APPLY, Some(accounts.to_string().as_bytes()))?;
    let named = Caller::start(cluster, trace, CALLERS, NAMED, &authority)?;
    let stranger = Caller::start(cluster, trace, CALLERS, STRANGER, &authority)?;
    let proof = Caller::start(
        cluster,
        trace,
        &served.namespace,
        model_door::PROOF_ACCOUNT,
        &authority,
    )?;
    let at_the_version = format!("{TEAM}/{MODEL}@{}", version.id);
    let at_the_model = format!("{TEAM}/{MODEL}");
    let answer = proof
        .until("the proof is answered", &at_the_version, "chat", 200)
        .await?;
    trace.say(format!(
        "CHECKED: while the version is proven, its proof is answered through the door: {}",
        streamed(&answer)?
    ));
    let answer = named
        .until(
            "the caller is told that the model is being proven",
            &at_the_model,
            "chat",
            404,
        )
        .await?;
    ensure!(
        answer.code() == "model_being_proven",
        "the model's caller was told, while it is proven: {}",
        answer.body
    );
    trace.say(
        "CHECKED: while the version is proven, the model's own caller is told so and waits (404)",
    );

    trace.part("the version serves");
    let serving = placed(&charter, ModelPhase::Serving, 100)?;
    let head = step(
        platform(&packs, &needs, vec![serving])?,
        "Serve the model support-assistant",
    )?;
    settled(cluster, &head, &APPLICATIONS, minutes(10)).await?;
    let answer = named
        .until("the named caller is answered", &at_the_model, "chat", 200)
        .await?;
    trace.say(format!(
        "CHECKED: the caller that the model names, pod:{CALLERS}/{NAMED}, gets a streamed answer through the door: {}",
        streamed(&answer)?
    ));

    trace.part("who is refused, and what the router is told");
    let answer = stranger.ask(&at_the_model, "chat")?;
    ensure!(
        answer.status == 403 && answer.code() == "caller_not_allowed",
        "an account that the model does not name got HTTP {}: {}",
        answer.status,
        answer.body
    );
    trace.say(format!(
        "CHECKED: pod:{CALLERS}/{STRANGER}, which it does not name, is refused (403, caller_not_allowed)"
    ));
    let classes = model::priorities(&proving.classes);
    ensure!(classes.len() == 3, "the model has {classes:?}");
    let before = numbers(cluster, &served).await?;
    for (class, _) in &classes {
        let answer = named.ask(&at_the_model, class.as_str())?;
        streamed(&answer).with_context(|| format!("the class {class}"))?;
    }
    let after = wait_until(
        "the router counts one request more for each class",
        minutes(1),
        || async {
            let now = numbers(cluster, &served).await?;
            let missing: Vec<String> = classes
                .iter()
                .filter(|(_, priority)| {
                    counted(&now, *priority) != counted(&before, *priority) + 1.0
                })
                .map(|(class, priority)| {
                    format!(
                        "{class}, priority {priority}: {} before and {} now",
                        counted(&before, *priority),
                        counted(&now, *priority)
                    )
                })
                .collect();
            Ok(if missing.is_empty() {
                Ok(now)
            } else {
                Err(missing.join("; "))
            })
        },
    )
    .await?;
    trace.write("router-metrics.txt", &after);
    trace.say(format!(
        "CHECKED: the class that a request names reaches the router as its priority: {}",
        classes
            .iter()
            .map(|(class, priority)| format!("{class} {priority}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));

    trace.part("the ways around the door");
    around_the_door(cluster, trace, &served, &[&named, &proof]).await?;

    trace.part("a quiet minute");
    let before = pods(cluster)?;
    let began = load.elapsed();
    tokio::time::sleep(QUIET).await;
    let after = pods(cluster)?;
    let looping = in_a_loop(&before, &after);
    ensure!(
        looping.is_empty(),
        "pods that restart in a loop: {}",
        looping.join("; ")
    );
    let restarted: Vec<String> = after
        .iter()
        .filter(|(_, pod)| pod.restarts > 0)
        .map(|(name, pod)| format!("{name} {}", pod.restarts))
        .collect();
    trace.say(format!(
        "CHECKED: of the cluster's {} pods, none restarts in a loop; restarted since the start: {}",
        after.len(),
        if restarted.is_empty() {
            "none".to_owned()
        } else {
            restarted.join(", ")
        }
    ));
    load.told(trace, "the quiet minute, with one model that serves", began);
    Ok(())
}

fn minutes(n: u64) -> Duration {
    Duration::from_secs(60 * n)
}

fn present(files: &Files) -> BTreeMap<String, Vec<u8>> {
    files
        .iter()
        .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
        .collect()
}

/// A platform of these components, each at the version its pack pins.
fn platform(packs: &Index, names: &[&str], models: Vec<PlacedModel>) -> anyhow::Result<Platform> {
    let components = names
        .iter()
        .map(|name| {
            let pack = packs.get(name).with_context(|| format!("no pack {name}"))?;
            let reason = FOR_MODELS
                .iter()
                .find(|(n, _)| n == name)
                .map_or("The cluster has no GitOps engine.", |(_, reason)| *reason);
            let parameters = if *name == "argo-cd" {
                BTreeMap::from([(
                    "recordRepository".to_owned(),
                    Parameter::Text(IN_CLUSTER_URL.to_owned()),
                )])
            } else {
                BTreeMap::new()
            };
            Ok(Component {
                name: Name::new(*name)?,
                pack: Name::new(*name)?,
                version: pack.pin.version().to_owned(),
                parameters,
                reason: reason.to_owned(),
                workloads: Vec::new(),
                pin: None,
                change: None,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(Platform {
        kind: PlatformKind::Platform,
        version: Version::V1alpha1,
        cluster: lab(),
        release: env!("CARGO_PKG_VERSION").to_owned(),
        build: None,
        components,
        workloads: Vec::new(),
        agents: Vec::new(),
        models,
    })
}

/// The accepted model of the record as the platform holds it, with one
/// version.
fn placed(files: &Files, phase: ModelPhase, weight: u32) -> anyhow::Result<PlacedModel> {
    let (record, errors) = Snapshot::from_files(present(files));
    ensure!(errors.is_empty(), "the record: {errors:?}");
    let workload = WorkloadRef {
        team: Name::new(TEAM)?,
        name: Name::new(MODEL)?,
    };
    let accepted = record
        .workloads
        .values()
        .map(|dir| &dir.workload)
        .find(|w| w.model.is_some())
        .context("the record has no model")?;
    let source = accepted.model.as_ref().expect("a model").source.clone();
    let mut version = ModelVersion {
        id: String::new(),
        source,
        gpu: ModelGpu {
            kind: Name::new("simulated")?,
            count: 1,
        },
        max_model_len: 8192,
        router: Router::CacheAware,
        cpu_tier: None,
        kv_cache: None,
        mtp: None,
        replicas: 1,
        weight,
        phase,
    };
    version.id = version.computed_id();
    PlacedModel::of(&workload, accepted, vec![version], None).map_err(anyhow::Error::msg)
}

/// The record with this platform and everything Tenir renders from it.
fn rendered(charter: &Files, platform: Platform, packs: &Index) -> anyhow::Result<Files> {
    let mut files = charter.clone();
    files.insert(
        format!("platform/{}/platform.yaml", lab()),
        Some(serde_saphyr::to_string(&platform)?.into_bytes()),
    );
    let (record, errors) = Snapshot::from_files(present(&files));
    ensure!(errors.is_empty(), "the record: {errors:?}");
    let generated =
        render(&record, &lab(), packs, &ArgoCd).map_err(|e| anyhow::anyhow!("rendering: {e:?}"))?;
    files.extend(
        generated
            .files
            .into_iter()
            .map(|(path, bytes)| (path.to_string(), Some(bytes))),
    );
    Ok(files)
}

/// The claim of the volume that holds the model's files, as the team's own
/// person makes it.
fn claim(namespace: &str) -> String {
    json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": { "name": CLAIM, "namespace": namespace },
        "spec": {
            "storageClassName": CLASS,
            "accessModes": ["ReadWriteMany"],
            "resources": { "requests": { "storage": "1Gi" } },
        },
    })
    .to_string()
}

/// This checkout's image, loaded into the nodes under the name by which a
/// platform without the `tenir` component asks for the release's: the door's
/// key relay then runs this checkout, and no published image is read.
fn load_tenir_image(cluster: &Cluster, packs: &Index, trace: &Trace) -> anyhow::Result<()> {
    let named = tenir_packs::mirror::tenir_image(packs, tenir_packs::mirror::TENIR_REPOSITORY)
        .context("the tenir pack pins no release")?;
    let built = std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?;
    let docker = |args: &[&str]| -> anyhow::Result<()> {
        let out = Command::new("docker").args(args).output()?;
        ensure!(
            out.status.success(),
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(())
    };
    docker(&["pull", "--quiet", &built])?;
    docker(&["tag", &built, &named])?;
    let nodes = cluster.kubectl(&["get", "nodes", "-o", "jsonpath={.items[*].metadata.name}"])?;
    for node in nodes.split_whitespace() {
        let mut save = Command::new("docker")
            .args(["save", &named])
            .stdout(Stdio::piped())
            .spawn()?;
        let import = Command::new("docker")
            .args(["exec", "-i", node, "ctr", "--namespace=k8s.io"])
            .args(["images", "import", "--all-platforms", "-"])
            .stdin(save.stdout.take().context("docker save's output")?)
            .output()?;
        ensure!(
            save.wait()?.success() && import.status.success(),
            "loading {named} into {node}: {}",
            String::from_utf8_lossy(&import.stderr).trim()
        );
    }
    trace.say(format!("the nodes hold this checkout's {built} as {named}"));
    Ok(())
}

/// Waits until Argo CD holds each of `applications` at `revision`, applied
/// and healthy.
async fn settled(
    cluster: &Cluster,
    revision: &str,
    applications: &[&str],
    limit: Duration,
) -> anyhow::Result<()> {
    let what = format!("Argo CD settled at {}", &revision[..8.min(revision.len())]);
    wait_until(&what, limit, || async {
        let read = cluster
            .kubectl(&["-n", "argocd", "get", "applications", "-o", "json"])
            .and_then(|text| Ok(serde_json::from_str::<Value>(&text)?));
        Ok(match read {
            Ok(list) => match unsettled(&list, revision, applications) {
                Some(why) => Err(why),
                None => Ok(()),
            },
            Err(e) => Err(format!("{e:#}")),
        })
    })
    .await
}

/// What keeps the applications from being settled, in Argo CD's own words.
fn unsettled(list: &Value, revision: &str, applications: &[&str]) -> Option<String> {
    let mut why = Vec::new();
    for name in applications {
        let Some(status) = list["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["metadata"]["name"] == *name)
            .map(|a| &a["status"])
        else {
            why.push(format!("{name} is not there"));
            continue;
        };
        let (sync, health) = (&status["sync"], &status["health"]);
        let operation = &status["operationState"];
        if sync["status"] == "Synced"
            && sync["revision"] == revision
            && health["status"] == "Healthy"
            && operation["phase"] == "Succeeded"
        {
            continue;
        }
        let word = |v: &Value| v.as_str().unwrap_or("-").to_owned();
        why.push(format!(
            "{name} is {} at {}, {}, its sync {}: {}",
            word(&sync["status"]),
            word(&sync["revision"]),
            word(&health["status"]),
            word(&operation["phase"]),
            word(&operation["message"]),
        ));
    }
    (!why.is_empty()).then(|| why.join("; "))
}

/// The namespaces and the kinds on the cluster that only agents need.
fn brought_for_agents(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    let names = |kind: &str| -> anyhow::Result<Vec<String>> {
        let out = cluster.kubectl(&["get", kind, "-o", "name"])?;
        Ok(out
            .lines()
            .filter_map(|line| Some(line.rsplit_once('/')?.1.to_owned()))
            .collect())
    };
    Ok(of_agents(&names("namespaces")?, &names("crds")?))
}

fn of_agents(namespaces: &[String], kinds: &[String]) -> Vec<String> {
    let namespaces = namespaces
        .iter()
        .filter(|n| OF_AGENTS.contains(&n.as_str()) || n.starts_with("tenir-runs-"));
    let kinds = kinds.iter().filter(|k| k.ends_with(KINDS_OF_AGENTS));
    namespaces.chain(kinds).cloned().collect()
}

/// The names of the placed version's objects.
struct Served {
    namespace: String,
    name: String,
    pods: String,
    router: String,
}

impl Served {
    fn of(model: &PlacedModel, version: &ModelVersion) -> Self {
        Self {
            namespace: model_door::models_namespace(&model.team),
            name: model_door::version_name(model, version),
            pods: model_door::pods_service(model, version),
            router: model_door::router_service(model, version),
        }
    }
}

/// Whether KServe says that the version is Ready, or what it says instead.
fn ready(cluster: &Cluster, served: &Served) -> Result<(), String> {
    let text = cluster
        .kubectl(&[
            "-n",
            &served.namespace,
            "get",
            "llminferenceservices.serving.kserve.io",
            &served.name,
            "-o",
            "json",
        ])
        .map_err(|e| format!("{e:#}"))?;
    let object: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let conditions = &object["status"]["conditions"];
    let is_ready = conditions
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["type"] == "Ready" && c["status"] == "True");
    if is_ready {
        Ok(())
    } else {
        Err(format!("its conditions: {conditions}"))
    }
}

/// The router's own numbers. A port-forward enters the pod, so no policy
/// stands in its way.
async fn numbers(cluster: &Cluster, served: &Served) -> anyhow::Result<String> {
    let router = format!("svc/{}", served.router);
    metrics(cluster, &served.namespace, &router, 9090).await
}

async fn metrics(
    cluster: &Cluster,
    namespace: &str,
    target: &str,
    port: u16,
) -> anyhow::Result<String> {
    let forward = cluster.port_forward(namespace, target, port)?;
    let answer = reqwest::get(format!("http://127.0.0.1:{}/metrics", forward.port)).await?;
    Ok(answer.error_for_status()?.text().await?)
}

/// How many requests the router counted with this priority.
fn counted(metrics: &str, priority: i32) -> f64 {
    let label = format!("priority=\"{priority}\"");
    metrics
        .lines()
        .filter(|line| line.starts_with("llm_d_epp_request_total{") && line.contains(&label))
        .filter_map(|line| line.rsplit(' ').next()?.parse::<f64>().ok())
        .sum()
}

/// From the callers' pods, one of them the model's own named caller and one
/// in the namespace of the team's models, tries the model's server and its
/// router themselves.
///
/// Both listen: they are asked first by a way that enters their pods. Then
/// only a try that runs out of time counts as held off by the policies, since
/// a closed port would refuse at once.
async fn around_the_door(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &[&Caller<'_>],
) -> anyhow::Result<()> {
    let engine = metrics(
        cluster,
        &served.namespace,
        &format!("svc/{}", served.pods),
        model_door::POD_PORT,
    )
    .await
    .context("the model's server, asked in its own pod")?;
    trace.write("engine-metrics.txt", &engine);
    ensure!(
        engine.contains("vllm:num_requests_waiting"),
        "the simulator shows none of the numbers that the router reads"
    );
    let address = |label: &str| -> anyhow::Result<String> {
        let ip = cluster.kubectl(&[
            "-n",
            &served.namespace,
            "get",
            "pods",
            "-l",
            label,
            "--field-selector=status.phase=Running",
            "-o",
            "jsonpath={.items[0].status.podIP}",
        ])?;
        ensure!(
            !ip.trim().is_empty(),
            "no running pod has the label {label}"
        );
        Ok(ip.trim().to_owned())
    };
    let server = address(&format!(
        "app.kubernetes.io/name={},kserve.io/component=workload",
        served.name
    ))?;
    let router = address(&format!("app.kubernetes.io/name={}", served.router))?;
    let tries = [
        format!("http://{server}:{}/v1/models", model_door::POD_PORT),
        format!("http://{router}:{}/", model_door::ROUTER_PORT),
        format!("http://{router}:9090/metrics"),
    ];
    let mut reached = Vec::new();
    for caller in callers {
        for url in &tries {
            let (code, status) = caller.reach(url)?;
            let line = format!(
                "{}/{} at {url}: curl ended with {code}, HTTP {status}",
                caller.namespace, caller.name
            );
            trace.say(&line);
            // 28 is curl's own word for a try that ran out of time.
            if code != 28 {
                reached.push(line);
            }
        }
    }
    ensure!(
        reached.is_empty(),
        "a pod got around the door: {}",
        reached.join("; ")
    );
    trace.say("CHECKED: neither the model's own caller nor a pod beside the model reaches its server or its router around the door: every try runs out of time");
    Ok(())
}

/// One pod of the cluster, as its restarts are counted.
#[derive(Debug, Clone, PartialEq)]
struct Pod {
    restarts: u64,
    waits: Option<String>,
}

fn pods(cluster: &Cluster) -> anyhow::Result<BTreeMap<String, Pod>> {
    let list = cluster.kubectl(&["get", "pods", "-A", "-o", "json"])?;
    Ok(pods_of(&serde_json::from_str(&list)?))
}

fn pods_of(list: &Value) -> BTreeMap<String, Pod> {
    let mut pods = BTreeMap::new();
    for pod in list["items"].as_array().into_iter().flatten() {
        let (metadata, status) = (&pod["metadata"], &pod["status"]);
        let name = format!(
            "{}/{}",
            metadata["namespace"].as_str().unwrap_or_default(),
            metadata["name"].as_str().unwrap_or_default()
        );
        let containers: Vec<&Value> = ["initContainerStatuses", "containerStatuses"]
            .iter()
            .filter_map(|list| status[*list].as_array())
            .flatten()
            .collect();
        pods.insert(
            name,
            Pod {
                restarts: containers
                    .iter()
                    .filter_map(|c| c["restartCount"].as_u64())
                    .sum(),
                waits: containers
                    .iter()
                    .find_map(|c| c["state"]["waiting"]["reason"].as_str())
                    .map(str::to_owned),
            },
        );
    }
    pods
}

/// The pods that restarted between two looks, and those that wait to be
/// started again or for an image that does not come.
fn in_a_loop(before: &BTreeMap<String, Pod>, after: &BTreeMap<String, Pod>) -> Vec<String> {
    after
        .iter()
        .filter_map(|(name, pod)| {
            let was = before.get(name).map_or(0, |p| p.restarts);
            if pod.restarts > was {
                return Some(format!("{name} restarted {} times", pod.restarts - was));
            }
            let waits = pod.waits.as_deref()?;
            waits
                .ends_with("BackOff")
                .then(|| format!("{name} is in {waits}"))
        })
        .collect()
}

/// A pod that calls the door as one service account.
struct Caller<'a> {
    cluster: &'a Cluster,
    trace: &'a Trace,
    namespace: String,
    /// The pod's name, which is that of its service account.
    name: String,
}

/// What a request through the door came to.
#[derive(Debug, Clone, Default)]
struct Answer {
    status: u16,
    /// Seconds until the first byte of the answer, and until its last.
    first: f64,
    whole: f64,
    body: String,
}

impl Answer {
    /// The door's word for why it gave no answer.
    fn code(&self) -> String {
        let body: Value = serde_json::from_str(&self.body).unwrap_or_default();
        body["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

impl<'a> Caller<'a> {
    /// The account's pod, with its token for the door and the certificate of
    /// the door's authority.
    fn start(
        cluster: &'a Cluster,
        trace: &'a Trace,
        namespace: &str,
        account: &str,
        authority: &str,
    ) -> anyhow::Result<Self> {
        let pod = json!({ "apiVersion": "v1", "kind": "List", "items": [
            {
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": { "name": model_door::CA_CONFIG_MAP, "namespace": namespace },
                "data": { "ca.crt": authority },
            },
            {
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": { "name": account, "namespace": namespace, "labels": { "app": "caller" } },
                "spec": {
                    "serviceAccountName": account,
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 1,
                    "securityContext": {
                        "runAsNonRoot": true, "runAsUser": 10001, "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "caller",
                        "image": CURL,
                        "command": ["sleep", "86400"],
                        "resources": {
                            "requests": { "cpu": "10m", "memory": "16Mi" },
                            "limits": { "memory": "64Mi" },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "door", "mountPath": "/run/door", "readOnly": true }],
                    }],
                    "volumes": [{ "name": "door", "projected": { "sources": [
                        { "serviceAccountToken": {
                            "audience": model_door::AUDIENCE, "expirationSeconds": 3600, "path": "token",
                        } },
                        { "configMap": { "name": model_door::CA_CONFIG_MAP } },
                    ] } }],
                },
            },
        ] });
        cluster.kubectl_with(&APPLY, Some(pod.to_string().as_bytes()))?;
        cluster.kubectl(&[
            "-n",
            namespace,
            "wait",
            "--for=condition=Ready",
            &format!("pod/{account}"),
            "--timeout=3m",
        ])?;
        Ok(Self {
            cluster,
            trace,
            namespace: namespace.to_owned(),
            name: account.to_owned(),
        })
    }

    fn sh(&self, script: &str, arguments: &[&str]) -> anyhow::Result<String> {
        let mut args = vec![
            "-n",
            &self.namespace,
            "exec",
            &self.name,
            "--",
            "sh",
            "-c",
            script,
            "caller",
        ];
        args.extend(arguments);
        self.cluster.kubectl_within(&args, Duration::from_secs(90))
    }

    /// Asks for a streamed chat completion of 64 tokens at `address`, such as
    /// `support/assistant`, in a class. The token stays in the pod: the script
    /// reads it there.
    fn ask(&self, address: &str, class: &str) -> anyhow::Result<Answer> {
        const SCRIPT: &str = r#"d=$(mktemp -d)
curl --silent --show-error --no-buffer --max-time 60 --cacert /run/door/ca.crt \
  -o "$d/body" -w '%{http_code} %{time_starttransfer} %{time_total}' \
  -H "Authorization: Bearer $(cat /run/door/token)" -H 'Content-Type: application/json' \
  -H "$2" --data-binary "$3" "$1" > "$d/said" 2> "$d/error"
echo "$? $(cat "$d/said")"
cat "$d/error" "$d/body" 2>/dev/null
rm -rf "$d"
"#;
        let url = format!("https://{}/{address}/v1/chat/completions", model_door::HOST);
        let class = format!("{}: {class}", model_door::CLASS_HEADER);
        let body = json!({
            "model": MODEL,
            "messages": [{ "role": "user", "content": "Where is my order?" }],
            "max_tokens": 64,
            "ignore_eos": true,
            "stream": true,
            "stream_options": { "include_usage": true },
        })
        .to_string();
        let out = self.sh(SCRIPT, &[&url, &class, &body])?;
        let (code, answer) = answer_of(&out);
        self.trace.write(
            &format!("answers/{:03}-{}.txt", self.trace.next(), self.name),
            &format!(
                "{}/{} asked {url}\n{class}\n{body}\n\n{out}",
                self.namespace, self.name
            ),
        );
        ensure!(
            code == 0,
            "{}/{} asked {url}, and curl ended with {code}: {}",
            self.namespace,
            self.name,
            answer.body.trim()
        );
        Ok(answer)
    }

    /// Asks every five seconds until the door answers with `status`: it reads
    /// new routes a while after Argo CD applied them.
    async fn until(
        &self,
        what: &str,
        address: &str,
        class: &str,
        status: u16,
    ) -> anyhow::Result<Answer> {
        wait_until(what, minutes(3), || async {
            Ok(match self.ask(address, class) {
                Ok(answer) if answer.status == status => Ok(answer),
                Ok(answer) => Err(format!("HTTP {}: {}", answer.status, answer.body)),
                Err(e) => Err(format!("{e:#}")),
            })
        })
        .await
    }

    /// Tries an address for five seconds, without a token: curl's exit code
    /// and the HTTP status.
    fn reach(&self, url: &str) -> anyhow::Result<(i32, String)> {
        let out = self.sh(
            "code=$(curl --silent -o /dev/null -w '%{http_code}' --max-time 5 \"$1\"); echo \"$? $code\"",
            &[url],
        )?;
        let mut words = out.split_whitespace();
        let code = words.next().unwrap_or_default();
        let code = code
            .parse()
            .with_context(|| format!("not curl's exit code: {out:?}"))?;
        Ok((code, words.next().unwrap_or("-").to_owned()))
    }
}

/// Curl's exit code and the answer, from what the caller's script prints.
fn answer_of(out: &str) -> (i32, Answer) {
    let (first, body) = out.split_once('\n').unwrap_or((out, ""));
    let mut words = first.split_whitespace();
    let code = words.next().and_then(|w| w.parse().ok()).unwrap_or(-1);
    let mut number = || {
        words
            .next()
            .and_then(|w| w.parse::<f64>().ok())
            .unwrap_or_default()
    };
    let answer = Answer {
        status: number() as u16,
        first: number(),
        whole: number(),
        body: body.to_owned(),
    };
    (code, answer)
}

/// What a streamed answer was, in words; an error when it did not come piece
/// by piece to its end.
///
/// 64 tokens 20 ms apart take 1.3 s, so an answer that something held back
/// until it was whole shows by its first byte.
fn streamed(answer: &Answer) -> anyhow::Result<String> {
    ensure!(
        answer.status == 200,
        "HTTP {}: {}",
        answer.status,
        answer.body
    );
    let events: Vec<&str> = answer
        .body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .collect();
    ensure!(
        events.last() == Some(&"[DONE]"),
        "the answer did not come to its end: {}",
        answer.body
    );
    let pieces = events
        .iter()
        .filter_map(|event| serde_json::from_str::<Value>(event).ok())
        .filter(|event| {
            event["choices"][0]["delta"]["content"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        })
        .count();
    if pieces < 10 {
        bail!("the answer came in {pieces} pieces: {}", answer.body);
    }
    ensure!(
        answer.whole - answer.first > 0.5,
        "the answer was held back until it was whole: its first byte came after {:.2} s of {:.2} s",
        answer.first,
        answer.whole
    );
    Ok(format!(
        "{pieces} pieces, the first after {:.2} s, the last after {:.2} s",
        answer.first, answer.whole
    ))
}

/// What the node uses, looked at every ten seconds as its kubelet counts it.
struct Load {
    began: Instant,
    stop: Arc<AtomicBool>,
    looks: Arc<Mutex<Vec<Look>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    at: Duration,
    /// Thousandths of a CPU, and MiB of memory that cannot be given back.
    cpu: f64,
    memory: f64,
}

impl Load {
    fn start(cluster: &Cluster) -> Self {
        let load = Self {
            began: Instant::now(),
            stop: Arc::default(),
            looks: Arc::default(),
        };
        let own = Cluster {
            work: cluster.work.clone(),
            kubeconfig: cluster.kubeconfig.clone(),
            context: cluster.context.clone(),
        };
        let (began, stop, looks) = (load.began, load.stop.clone(), load.looks.clone());
        std::thread::spawn(move || {
            let mut node = None;
            while !stop.load(Ordering::SeqCst) {
                if node.is_none() {
                    node = own
                        .kubectl(&["get", "nodes", "-o", "jsonpath={.items[0].metadata.name}"])
                        .ok();
                }
                let summary = node.as_ref().and_then(|node| {
                    let path = format!("/api/v1/nodes/{node}/proxy/stats/summary");
                    let text = own.kubectl(&["get", "--raw", &path]).ok()?;
                    serde_json::from_str::<Value>(&text).ok()
                });
                if let Some((cpu, memory)) = summary.as_ref().and_then(used) {
                    let at = began.elapsed();
                    let mut looks = looks.lock().unwrap_or_else(|p| p.into_inner());
                    looks.push(Look { at, cpu, memory });
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        });
        load
    }

    fn elapsed(&self) -> Duration {
        self.began.elapsed()
    }

    /// Says what the node used since `from`, and keeps every look so far.
    fn told(&self, trace: &Trace, over: &str, from: Duration) {
        let looks = self.looks.lock().unwrap_or_else(|p| p.into_inner());
        let mut table = String::from("seconds,cpu_millicores,memory_mib\n");
        for look in looks.iter() {
            table.push_str(&format!(
                "{},{:.0},{:.0}\n",
                look.at.as_secs(),
                look.cpu,
                look.memory
            ));
        }
        trace.write("load.csv", &table);
        trace.say(load_of(&looks, over, from));
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The node's CPU and memory in a kubelet's summary.
fn used(summary: &Value) -> Option<(f64, f64)> {
    let node = &summary["node"];
    Some((
        node["cpu"]["usageNanoCores"].as_f64()? / 1e6,
        node["memory"]["workingSetBytes"].as_f64()? / f64::from(1 << 20),
    ))
}

fn load_of(looks: &[Look], over: &str, from: Duration) -> String {
    let within: Vec<&Look> = looks.iter().filter(|look| look.at >= from).collect();
    if within.is_empty() {
        return format!("USED, over {over}: not measured");
    }
    let of = |value: fn(&Look) -> f64| {
        let most = within.iter().map(|l| value(l)).fold(0.0, f64::max);
        let mean = within.iter().map(|l| value(l)).sum::<f64>() / within.len() as f64;
        (mean, most)
    };
    let (cpu, memory) = (of(|l| l.cpu / 1000.0), of(|l| l.memory / 1024.0));
    format!(
        "USED, over {over}: {:.2} CPUs on average and {:.2} at most, {:.1} GiB of memory on average and {:.1} at most ({} looks)",
        cpu.0,
        cpu.1,
        memory.0,
        memory.1,
        within.len()
    )
}

/// What the scenario saw, under `<work>/model-served`.
struct Trace {
    dir: PathBuf,
    lines: Mutex<Vec<String>>,
    parts: Mutex<Vec<(String, Instant)>>,
    answers: Mutex<u32>,
}

impl Trace {
    fn start(cluster: &Cluster) -> anyhow::Result<Self> {
        let dir = cluster.work.join("model-served");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            lines: Mutex::default(),
            parts: Mutex::default(),
            answers: Mutex::default(),
        })
    }

    /// A line of the scenario's own output, printed and kept with its time.
    fn say(&self, line: impl AsRef<str>) {
        let line = line.as_ref();
        println!("  {line}");
        let at = jiff::Timestamp::now().strftime("%H:%M:%S");
        let mut lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        lines.push(format!("{at} {line}"));
        self.write("summary.txt", &(lines.join("\n") + "\n"));
    }

    /// Begins a part of the scenario, and ends the one before.
    fn part(&self, name: &str) {
        self.say(format!("-- {name}"));
        let mut parts = self.parts.lock().unwrap_or_else(|p| p.into_inner());
        parts.push((name.to_owned(), Instant::now()));
    }

    /// Says how long each part took, up to now.
    fn times(&self) {
        let parts = self.parts.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for (i, (name, began)) in parts.iter().enumerate() {
            let ended = parts.get(i + 1).map_or_else(Instant::now, |next| next.1);
            self.say(format!("TOOK: {} s, {name}", (ended - *began).as_secs()));
        }
    }

    /// The number of the next answer that is kept.
    fn next(&self) -> u32 {
        let mut answers = self.answers.lock().unwrap_or_else(|p| p.into_inner());
        *answers += 1;
        *answers
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.dir.join(path);
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&file, text) {
            println!("  could not keep {path}: {e}");
        }
    }

    /// The record's files, as they are committed.
    fn keep(&self, files: &Files) {
        for (path, bytes) in present(files) {
            self.write(&format!("record/{path}"), &String::from_utf8_lossy(&bytes));
        }
    }

    /// What kubectl printed, or why it printed nothing, kept at `path`.
    fn kubectl(&self, cluster: &Cluster, path: &str, args: &[&str]) {
        let text = match cluster.kubectl_within(args, minutes(1)) {
            Ok(out) => out,
            Err(e) => format!("kubectl {}: {e:#}\n", args.join(" ")),
        };
        self.write(path, &text);
    }

    /// Every pod's logs, every Event, and every object of the kinds that
    /// Tenir or an operator makes here. No Secret is read.
    fn collect(&self, cluster: &Cluster) {
        const KINDS: &str = "deployments,statefulsets,daemonsets,replicasets,jobs,pods,services,endpointslices,configmaps,serviceaccounts,roles,rolebindings,networkpolicies,resourcequotas,persistentvolumeclaims,poddisruptionbudgets";
        self.kubectl(
            cluster,
            "cluster/pods.txt",
            &["get", "pods", "-A", "-o", "wide"],
        );
        self.kubectl(cluster, "cluster/nodes.txt", &["describe", "nodes"]);
        for (file, kinds) in [
            ("applications", "applications.argoproj.io"),
            (
                "models",
                "llminferenceservices.serving.kserve.io,llminferenceserviceconfigs.serving.kserve.io,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai",
            ),
            (
                "certificates",
                "certificates.cert-manager.io,certificaterequests.cert-manager.io,issuers.cert-manager.io",
            ),
            (
                "volumes-and-namespaces",
                "persistentvolumes,storageclasses,namespaces",
            ),
        ] {
            self.kubectl(
                cluster,
                &format!("cluster/{file}.yaml"),
                &["get", kinds, "-A", "-o", "yaml"],
            );
        }
        if let Ok(node) = cluster.kubectl(&["describe", "nodes"]) {
            for line in requested(&node) {
                self.say(format!("ASKED FOR, of the node: {line}"));
            }
        }
        let namespaces = cluster
            .kubectl(&[
                "get",
                "namespaces",
                "-o",
                "jsonpath={.items[*].metadata.name}",
            ])
            .unwrap_or_default();
        for namespace in namespaces.split_whitespace() {
            let within = ["-n", namespace];
            self.kubectl(
                cluster,
                &format!("events/{namespace}.txt"),
                &[
                    &within[..],
                    &["get", "events", "--sort-by=.lastTimestamp", "-o", "wide"],
                ]
                .concat(),
            );
            self.kubectl(
                cluster,
                &format!("objects/{namespace}.yaml"),
                &[&within[..], &["get", KINDS, "-o", "yaml"]].concat(),
            );
            let pods = cluster
                .kubectl(
                    &[
                        &within[..],
                        &["get", "pods", "-o", "jsonpath={range .items[*]}{.metadata.name} {.status.containerStatuses[*].restartCount}{\"\\n\"}{end}"],
                    ]
                    .concat(),
                )
                .unwrap_or_default();
            for line in pods.lines() {
                let mut words = line.split_whitespace();
                let Some(pod) = words.next() else { continue };
                let logs = ["logs", pod, "--all-containers", "--prefix", "--timestamps"];
                self.kubectl(
                    cluster,
                    &format!("logs/{namespace}/{pod}.log"),
                    &[&within[..], &logs].concat(),
                );
                if words.any(|restarts| restarts != "0") {
                    self.kubectl(
                        cluster,
                        &format!("logs/{namespace}/{pod}.previous.log"),
                        &[&within[..], &logs, &["--previous"]].concat(),
                    );
                }
            }
        }
    }
}

/// The lines of `kubectl describe nodes` that say what the pods of the node
/// ask for, with the resources' names.
fn requested(described: &str) -> Vec<String> {
    described
        .lines()
        .skip_while(|line| !line.starts_with("Allocated resources:"))
        .take_while(|line| !line.starts_with("Events:"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| {
            ["cpu ", "memory ", "nvidia.com/gpu "]
                .iter()
                .any(|resource| line.starts_with(resource))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record of each step loads and renders, with every image from the
    /// charter's registry but Tenir's own, which the scenario loads into the
    /// node, and nothing for agents.
    #[test]
    fn each_step_renders() {
        let packs = Index::builtin().expect("the packs");
        let charter = common::model_served_files().expect("the fixture");
        let needs: Vec<&str> = ["argo-cd"]
            .into_iter()
            .chain(FOR_MODELS.map(|(name, _)| name))
            .collect();
        let proving = placed(&charter, ModelPhase::Proving, 0).expect("a model");
        let serving = placed(&charter, ModelPhase::Serving, 100).expect("a model");
        let served = Served::of(&serving, &serving.versions[0]);
        assert_eq!(served.namespace, "tenir-models-support");
        let tenir = tenir_packs::mirror::tenir_image(&packs, tenir_packs::mirror::TENIR_REPOSITORY)
            .expect("a release");
        for (names, models) in [
            (&needs[..1], vec![]),
            (&needs[..], vec![]),
            (&needs[..], vec![proving]),
            (&needs[..], vec![serving]),
        ] {
            let with_models = !models.is_empty();
            let platform = platform(&packs, names, models).expect("a platform");
            let files = present(&rendered(&charter, platform, &packs).expect("it renders"));
            let mut images = Vec::new();
            for (path, bytes) in &files {
                if !path.ends_with(".yaml") || !path.starts_with("platform/lab/") {
                    continue;
                }
                for line in String::from_utf8_lossy(bytes).lines() {
                    let line = line.trim().trim_start_matches("- ");
                    if let Some(image) = line.strip_prefix("image: ") {
                        images.push(image.trim_matches('"').to_owned());
                    }
                }
            }
            for image in &images {
                assert!(
                    image.starts_with(&format!("{}/tenir/", images::registry())) || *image == tenir,
                    "{image} is not in the suite's registry"
                );
            }
            assert_eq!(names.len() > 1, images.contains(&tenir));
            let server = format!(
                "platform/lab/models/{TEAM}/{MODEL}/{}-server.yaml",
                served.name.rsplit('-').next().unwrap()
            );
            assert_eq!(with_models, files.contains_key(&server), "{server}");
        }
    }

    #[test]
    fn a_settled_application_is_applied_and_healthy_at_the_commit() {
        let one = |sync: &str, revision: &str, health: &str, phase: &str| {
            json!({ "items": [{ "metadata": { "name": "tenir-system" }, "status": {
                "sync": { "status": sync, "revision": revision },
                "health": { "status": health },
                "operationState": { "phase": phase, "message": "one or more objects failed" },
            } }] })
        };
        let apps = ["tenir-system"];
        let done = one("Synced", "abc", "Healthy", "Succeeded");
        assert_eq!(unsettled(&done, "abc", &apps), None);
        for not_yet in [
            one("Synced", "before", "Healthy", "Succeeded"),
            one("OutOfSync", "abc", "Healthy", "Succeeded"),
            one("Synced", "abc", "Progressing", "Succeeded"),
            one("Synced", "abc", "Healthy", "Running"),
        ] {
            assert!(unsettled(&not_yet, "abc", &apps).is_some(), "{not_yet}");
        }
        assert_eq!(
            unsettled(&one("OutOfSync", "abc", "Missing", "Failed"), "abc", &apps).unwrap(),
            "tenir-system is OutOfSync at abc, Missing, its sync Failed: one or more objects failed"
        );
        assert_eq!(
            unsettled(&done, "abc", &["tenir-models"]).unwrap(),
            "tenir-models is not there"
        );
    }

    #[test]
    fn what_agents_need_is_told_from_what_models_need() {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(
            of_agents(
                &names(&["tenir-models", "tenir-models-support", "tenir-system"]),
                &names(&["llminferenceservices.serving.kserve.io"])
            )
            .is_empty()
        );
        assert_eq!(
            of_agents(
                &names(&["ate-system", "tenir-runs-support"]),
                &names(&["workerpools.ate.dev"])
            ),
            ["ate-system", "tenir-runs-support", "workerpools.ate.dev"]
        );
    }

    #[test]
    fn the_router_counts_requests_by_priority() {
        let metrics = r#"# TYPE llm_d_epp_request_total counter
llm_d_epp_request_total{fairness_id="a",model_name="m",priority="100",target_model_name="m"} 2
llm_d_epp_request_total{fairness_id="b",model_name="m",priority="100",target_model_name="m"} 1
llm_d_epp_request_total{fairness_id="a",model_name="m",priority="-10",target_model_name="m"} 4
llm_d_epp_request_error_total{fairness_id="a",model_name="m",priority="100",target_model_name="m"} 9
"#;
        assert_eq!(counted(metrics, 100), 3.0);
        assert_eq!(counted(metrics, -10), 4.0);
        assert_eq!(counted(metrics, 10), 0.0);
    }

    fn an_answer(pieces: usize, first: f64, end: &str) -> Answer {
        let piece = r#"data: {"choices":[{"delta":{"content":"word "}}]}"#;
        let body = vec![piece; pieces].join("\n\n") + end;
        answer_of(&format!("0 200 {first} 1.6\n{body}")).1
    }

    #[test]
    fn a_streamed_answer_comes_piece_by_piece_to_its_end() {
        let said = streamed(&an_answer(64, 0.25, "\n\ndata: [DONE]\n\n")).expect("streamed");
        assert_eq!(
            said,
            "64 pieces, the first after 0.25 s, the last after 1.60 s"
        );
        // Cut off, whole at once, and held back until it was whole.
        assert!(streamed(&an_answer(64, 0.25, "")).is_err());
        assert!(streamed(&an_answer(1, 0.25, "\n\ndata: [DONE]\n\n")).is_err());
        assert!(streamed(&an_answer(64, 1.59, "\n\ndata: [DONE]\n\n")).is_err());
        let (code, refused) =
            answer_of("0 403 0.01 0.01\n{\"error\":{\"code\":\"caller_not_allowed\"}}");
        assert_eq!(
            (code, refused.status, refused.code().as_str()),
            (0, 403, "caller_not_allowed")
        );
        assert!(streamed(&refused).is_err());
    }

    #[test]
    fn a_pod_that_restarts_or_waits_to_is_in_a_loop() {
        let look = |restarts: u64, waits: Option<&str>| {
            let state = waits.map_or(
                json!({ "running": {} }),
                |reason| json!({ "waiting": { "reason": reason } }),
            );
            pods_of(&json!({ "items": [{
                "metadata": { "namespace": "kserve", "name": "controller" },
                "status": { "containerStatuses": [{ "restartCount": restarts, "state": state }] },
            }] }))
        };
        assert!(in_a_loop(&look(1, None), &look(1, None)).is_empty());
        assert_eq!(
            in_a_loop(&look(1, None), &look(3, None)),
            ["kserve/controller restarted 2 times"]
        );
        assert_eq!(
            in_a_loop(&look(3, None), &look(3, Some("CrashLoopBackOff"))),
            ["kserve/controller is in CrashLoopBackOff"]
        );
    }

    #[test]
    fn the_load_is_told_with_its_peak_and_what_pods_ask_for() {
        let summary = json!({ "node": {
            "cpu": { "usageNanoCores": 1_500_000_000u64 },
            "memory": { "workingSetBytes": 2_147_483_648u64 },
        } });
        assert_eq!(used(&summary), Some((1500.0, 2048.0)));
        let look = |at, cpu, memory| Look {
            at: Duration::from_secs(at),
            cpu,
            memory,
        };
        let looks = [
            look(0, 3000.0, 1024.0),
            look(10, 500.0, 2048.0),
            look(20, 1500.0, 4096.0),
        ];
        assert_eq!(
            load_of(&looks, "a minute", Duration::from_secs(10)),
            "USED, over a minute: 1.00 CPUs on average and 1.50 at most, 3.0 GiB of memory on average and 4.0 at most (2 looks)"
        );
        let described = "Capacity:\n  cpu:  4\nAllocated resources:\n  (Total limits may be over 100 percent.)\n  Resource  Requests  Limits\n  cpu       1550m (38%)  100m (2%)\n  memory    1486Mi (9%)  0 (0%)\nEvents:\n  cpu nothing\n";
        assert_eq!(
            requested(described),
            ["cpu 1550m (38%) 100m (2%)", "memory 1486Mi (9%) 0 (0%)"]
        );
    }
}
