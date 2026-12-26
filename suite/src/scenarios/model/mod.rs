// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What every scenario of models asks of a model that serves, whoever wrote
//! the record's `platform.yaml`: the scenario itself, or the keeper.
//!
//! [`Served::in_record`] reads the model from the record, [`Callers::start`]
//! puts the callers' pods on the cluster, [`proven`] checks a version that is
//! being proven, and [`serves`] the model from the outside: its answers, its
//! refusals, its priorities, the router's choice, Prometheus' view of it, and
//! the ways around the door. [`argo`] says when Argo CD applied the record,
//! [`watch`] keeps what a run saw, [`words`] holds what a team is told of its
//! model to what it should read, [`heard`] keeps what the cluster refused the
//! keeper, [`proof`] reads the proof that the keeper runs, [`caller`] is a pod
//! that calls, [`asking`] one that asks all the time and has each request
//! counted, [`written`] brings a platform up without a keeper, and [`still`]
//! says what moved.

pub mod argo;
pub mod asking;
pub mod caller;
pub mod card;
pub mod heard;
pub mod leaving;
pub mod prometheus;
pub mod proof;
pub mod still;
pub mod watch;
pub mod words;
pub mod written;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{door, model, model_door};
use tenir_record::model::PlacedModel;
use tenir_record::platform::Platform;

use self::caller::Caller;
use self::watch::Trace;
use super::common::{self, lab};
use crate::cluster::{Cluster, wait_until};

pub const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// The namespaces and the kinds that only agents and tasks bring.
const OF_AGENTS: [&str; 5] = [
    "ate-system",
    "ax-system",
    "tenir-workers",
    "tenir-door",
    "tenir-install",
];
const KINDS_OF_AGENTS: &str = ".ate.dev";

/// The account that no model of the suite names.
const STRANGER: &str = "stranger";

pub fn minutes(n: u64) -> Duration {
    Duration::from_secs(60 * n)
}

/// A model of the record, and those of its versions that take the calls at one
/// of its addresses.
pub struct Served {
    pub model: PlacedModel,
    pub versions: Vec<Taking>,
    pub namespace: String,
    /// Where it is asked, below the door.
    pub address: String,
    /// Whether that is the own address of a version being proven, where its
    /// proof is answered and nobody else.
    alone: bool,
    /// The version of the door's routes that this platform renders.
    pub routes: String,
}

/// A version that takes calls, and the names of its objects.
pub struct Taking {
    pub name: String,
    pub router: String,
    /// What the door calls its servers, in its log and in its numbers.
    pub at_the_door: String,
    /// How many servers it has.
    pub copies: usize,
}

impl Served {
    /// The model as the head of the record's main branch places it.
    pub fn in_record(
        repository: &Path,
        packs: &Index,
        team: &str,
        model: &str,
        alone: Option<&str>,
    ) -> anyhow::Result<Self> {
        let record = common::head_record(repository)?;
        let platform = record
            .platforms
            .get(&lab())
            .context("the record has no platform.yaml")?;
        Self::of(platform, packs, team, model, alone)
    }

    /// At the model's own address, every version with a weight takes calls.
    /// With the id of a version that is being proven, `alone`, it is that
    /// version, at its address.
    pub fn of(
        platform: &Platform,
        packs: &Index,
        team: &str,
        model: &str,
        alone: Option<&str>,
    ) -> anyhow::Result<Self> {
        let model = platform
            .models
            .iter()
            .find(|m| m.team.to_string() == team && m.name.to_string() == model)
            .with_context(|| format!("the platform places no model {team}/{model}"))?;
        let versions: Vec<Taking> = model
            .versions
            .iter()
            .filter(|version| alone.map_or(version.weight > 0, |id| version.id == id))
            .map(|version| {
                let name = model_door::version_name(model, version);
                Taking {
                    router: model_door::router_service(model, version),
                    at_the_door: format!("{team}/{name}/pods"),
                    copies: version.replicas as usize,
                    name,
                }
            })
            .collect();
        ensure!(
            !versions.is_empty(),
            "no version of {team}/{} takes calls{}",
            model.name,
            alone.map_or(String::new(), |id| format!(" as {id}"))
        );
        Ok(Self {
            versions,
            namespace: model_door::models_namespace(&model.team),
            address: alone.map_or(format!("{team}/{}", model.name), |id| {
                format!("{team}/{}@{id}", model.name)
            }),
            alone: alone.is_some(),
            routes: model_door::routes_version(platform, packs),
            model: model.clone(),
        })
    }

    pub fn names(&self) -> String {
        let names: Vec<&str> = self.versions.iter().map(|v| v.name.as_str()).collect();
        names.join(", ")
    }

    /// The name that a request gives as its `model`.
    pub fn called(&self) -> String {
        self.model.served_name.to_string()
    }

    /// The model's classes, each with its priority at the router.
    pub fn priorities(&self) -> Vec<(String, i32)> {
        model::priorities(&self.model.classes)
            .into_iter()
            .map(|(class, priority)| (class.to_string(), priority))
            .collect()
    }

    /// Who is answered at the address, and one who is refused there.
    fn askers<'c, 'a>(&self, callers: &'c Callers<'a>) -> (&'c Caller<'a>, &'c Caller<'a>) {
        if self.alone {
            (&callers.beside, &callers.named)
        } else {
            (&callers.named, &callers.stranger)
        }
    }
}

/// The pods that call: one as an account that the model names, one as an
/// account that it does not name, and one beside the model, as the account of
/// the version's proof.
pub struct Callers<'a> {
    pub named: Caller<'a>,
    pub stranger: Caller<'a>,
    pub beside: Caller<'a>,
}

impl<'a> Callers<'a> {
    pub fn start(cluster: &'a Cluster, trace: &'a Trace, served: &Served) -> anyhow::Result<Self> {
        // A caller is written pod:<namespace>/<service account>.
        let (namespace, named) = served
            .model
            .callers
            .iter()
            .find_map(|caller| {
                let caller = caller.to_string();
                let (namespace, name) = caller.strip_prefix("pod:")?.split_once('/')?;
                Some((namespace.to_owned(), name.to_owned()))
            })
            .context("the model names no pod's account")?;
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
        let identity = |name: &str| {
            json!({
                "apiVersion": "v1",
                "kind": "ServiceAccount",
                "metadata": { "name": name, "namespace": namespace },
            })
        };
        let objects = json!({ "apiVersion": "v1", "kind": "List", "items": [
            { "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": namespace } },
            identity(&named),
            identity(STRANGER),
        ] });
        cluster.kubectl_with(&APPLY, Some(objects.to_string().as_bytes()))?;
        let start = |namespace: &str, runs_as: &str, name: &str| {
            Caller::start(cluster, trace, namespace, runs_as, name, &authority)
        };
        Ok(Self {
            named: start(&namespace, &named, &named)?,
            stranger: start(&namespace, STRANGER, STRANGER)?,
            // The pod of a real proof may have the account's name.
            beside: start(
                &served.namespace,
                model_door::PROOF_ACCOUNT,
                "beside-the-model",
            )?,
        })
    }
}

/// This checkout's image, loaded into the nodes under the name by which a
/// platform without the `tenir` component asks for the release's: the door's
/// key relay then runs this checkout, and no published image is read.
pub fn load_tenir_image(cluster: &Cluster, packs: &Index, trace: &Trace) -> anyhow::Result<()> {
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

/// The namespaces and the kinds on the cluster that only agents need.
pub fn brought_for_agents(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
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

/// Whether KServe says that each version is Ready and as many pods of its
/// server as it has copies are, or what is so instead. KServe's word alone is
/// not enough: it follows a Deployment that counts as available while one pod
/// is missing, and with one copy that is before there is any.
pub fn ready(cluster: &Cluster, served: &Served) -> Result<(), String> {
    for version in &served.versions {
        let text = cluster
            .kubectl(&[
                "-n",
                &served.namespace,
                "get",
                "llminferenceservices.serving.kserve.io",
                &version.name,
                "-o",
                "json",
            ])
            .map_err(|e| format!("{e:#}"))?;
        let object: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let conditions = &object["status"]["conditions"];
        if !conditions
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Ready" && c["status"] == "True")
        {
            return Err(format!("the conditions of {}: {conditions}", version.name));
        }
        let ready = copies_ready(cluster, &served.namespace, &version.name)
            .map_err(|e| format!("{e:#}"))?;
        if ready < version.copies {
            return Err(format!(
                "KServe says that {} is Ready, and {ready} of its server's {} pods are",
                version.name, version.copies
            ));
        }
    }
    Ok(())
}

/// How many copies of a version's server take calls.
pub fn copies_ready(cluster: &Cluster, namespace: &str, version: &str) -> anyhow::Result<usize> {
    let selector = of_the_server(version);
    let pods = cluster.kubectl(&[
        "-n", namespace, "get", "pods", "-l", &selector, "-o", "json",
    ])?;
    Ok(pods_ready(&serde_json::from_str(&pods)?))
}

/// The labels of the pods of a version's server.
pub fn of_the_server(version: &str) -> String {
    format!("app.kubernetes.io/name={version},kserve.io/component=workload")
}

/// How many of the pods in a list take calls: they are Ready, and nobody
/// deleted them.
fn pods_ready(list: &Value) -> usize {
    let pods = list["items"].as_array().into_iter().flatten();
    pods.filter(|pod| {
        let conditions = pod["status"]["conditions"].as_array();
        pod["metadata"]["deletionTimestamp"].is_null()
            && conditions
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "Ready" && c["status"] == "True")
    })
    .count()
}

/// Checks a version that is being proven: its proof alone is answered, at the
/// version's own address, by the pod that the router picked. The caller that
/// the model names is refused there, and told to wait at the model's address
/// when no other version serves.
pub async fn proven(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &Callers<'_>,
) -> anyhow::Result<()> {
    ensure!(served.alone, "{} is no version's address", served.address);
    door_holds(cluster, trace, &served.routes).await?;
    let called = served.called();
    let classes = served.priorities();
    let (class, _) = classes.first().context("the model has no class")?;
    let (proof, named) = served.askers(callers);
    proof
        .until(
            "the proof is answered",
            &served.address,
            &called,
            class,
            200,
        )
        .await?;
    let answer = proof.streams(&served.address, &called, class).await?;
    trace.say(format!(
        "CHECKED: while the version is proven, its proof is answered through the door: {}",
        answer.said
    ));
    refused(
        trace,
        named,
        &served.address,
        &called,
        class,
        403,
        "caller_not_allowed",
    )?;
    if served.model.versions.iter().all(|v| v.weight == 0) {
        let address = format!("{}/{}", served.model.team, served.model.name);
        refused(
            trace,
            named,
            &address,
            &called,
            class,
            404,
            "model_being_proven",
        )?;
    }
    picked(cluster, trace, served, &answer.answered).await
}

/// Checks that the door gives this caller no answer, for this reason.
pub fn refused(
    trace: &Trace,
    caller: &Caller<'_>,
    address: &str,
    called: &str,
    class: &str,
    status: u16,
    reason: &str,
) -> anyhow::Result<()> {
    let answer = caller.ask(address, called, class)?;
    let who = format!("{}/{} at {address}", caller.namespace, caller.name);
    ensure!(
        answer.code == 0 && answer.status == status && answer.refusal() == reason,
        "{who} is to get {status}, {reason}, and got: {}",
        answer.told()
    );
    trace.say(format!("CHECKED: {who} is refused ({status}, {reason})"));
    Ok(())
}

/// Checks what takes calls at an address, from the outside:
///
/// - who may call gets an answer that comes piece by piece, in each class;
/// - who may not is refused;
/// - each class reaches the routers as its own priority, and as no other;
/// - each answered request went to the pod that the router picked;
/// - Prometheus reads the door, the routers and the servers, and holds the
///   numbers that Tenir judges a model by;
/// - no pod reaches a server or a router around the door.
pub async fn serves(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &Callers<'_>,
) -> anyhow::Result<()> {
    door_holds(cluster, trace, &served.routes).await?;
    let (address, called) = (&served.address, served.called());
    let (caller, stranger) = served.askers(callers);
    let classes = served.priorities();
    let (first, _) = classes.first().context("the model has no class")?;

    refused(
        trace,
        stranger,
        address,
        &called,
        first,
        403,
        "caller_not_allowed",
    )?;

    let mut answered = Vec::new();
    for (class, priority) in &classes {
        let before = numbers(cluster, served).await?;
        let mut asked = Vec::new();
        if answered.is_empty() {
            let answer = caller
                .until("the caller is answered", address, &called, class, 200)
                .await?;
            asked.extend(answer.id());
        }
        let answer = caller.streams(address, &called, class).await?;
        asked.extend(answer.answered);
        trace.say(format!(
            "CHECKED: {}/{} gets an answer through the door piece by piece, in the class {class}: {}",
            caller.namespace, caller.name, answer.said
        ));
        let after = wait_until(
            &format!("the routers count the class {class} as priority {priority}"),
            minutes(2),
            || async {
                let now = match numbers(cluster, served).await {
                    Ok(now) => now,
                    Err(e) => return Ok(Err(format!("{e:#}"))),
                };
                Ok(counted_as(&before, &now, &classes, *priority, asked.len())?.map(|()| now))
            },
        )
        .await?;
        trace.seen("router-metrics.txt", &after);
        answered.extend(asked);
    }
    trace.say(format!(
        "CHECKED: each class reaches the routers as its own priority, and moves no other: {}",
        classes
            .iter()
            .map(|(class, priority)| format!("{class} {priority}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));

    picked(cluster, trace, served, &answered).await?;
    let (doors, _) = door_pods(cluster)?;
    for pod in &doors {
        let numbers = text(
            cluster,
            model_door::NAMESPACE,
            &format!("pod/{pod}"),
            door::STATUS_PORT,
            model_door::STATUS_METRICS,
        )
        .await?;
        trace.seen(&format!("door/{pod}-metrics.txt"), &numbers);
    }
    prometheus::holds(cluster, trace, served, doors.len()).await?;
    around_the_door(cluster, trace, served, &[&callers.named, &callers.beside]).await
}

/// Does it again after a pause when it fails, four times in all: a
/// port-forward can end before it forwarded, or lose its pod.
pub async fn again<T, F, Fut>(what: &str, mut act: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    for pause in [2, 5, 10] {
        match act().await {
            Ok(done) => return Ok(done),
            Err(e) => println!("  {what}, tried again in {pause} s: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
    act().await.with_context(|| what.to_owned())
}

/// The status and the text at a port of a pod or a Service, asked once, for a
/// wait that looks again by itself. A port-forward enters the pod, so no
/// policy stands in its way.
async fn glance(
    cluster: &Cluster,
    namespace: &str,
    target: &str,
    port: u16,
    path: &str,
) -> anyhow::Result<(u16, String)> {
    let forward = cluster.port_forward(namespace, target, port)?;
    let answer = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?
        .get(format!("http://127.0.0.1:{}{path}", forward.port))
        .send()
        .await?;
    Ok((answer.status().as_u16(), answer.text().await?))
}

/// The text there, asked again when it does not come with 200.
async fn text(
    cluster: &Cluster,
    namespace: &str,
    target: &str,
    port: u16,
    path: &str,
) -> anyhow::Result<String> {
    let what = format!("reading {path} of {namespace}/{target}:{port}");
    again(&what, || async {
        let (status, text) = glance(cluster, namespace, target, port, path).await?;
        ensure!(status == 200, "HTTP {status}: {text}");
        Ok(text)
    })
    .await
}

/// Waits until each pod of the door answers that it holds these routes. The
/// door's pods load them at different moments after Argo CD applied them, and
/// a question goes to any of the pods.
pub async fn door_holds(cluster: &Cluster, trace: &Trace, version: &str) -> anyhow::Result<()> {
    let path = format!("{}{version}", door::STATUS_ROUTES);
    let pods = wait_until(
        &format!("every pod of the door holds the routes {version}"),
        minutes(5),
        || async {
            let (pods, wanted) = match door_pods(cluster) {
                Ok(found) => found,
                Err(e) => return Ok(Err(format!("{e:#}"))),
            };
            if pods.len() != wanted {
                return Ok(Err(format!("{} of {wanted} pods run", pods.len())));
            }
            for pod in &pods {
                let target = format!("pod/{pod}");
                match glance(
                    cluster,
                    model_door::NAMESPACE,
                    &target,
                    door::STATUS_PORT,
                    &path,
                )
                .await
                {
                    Ok((200, _)) => {}
                    Ok((status, _)) => return Ok(Err(format!("{pod} answers {status}"))),
                    Err(e) => return Ok(Err(format!("{pod}: {e:#}"))),
                }
            }
            Ok(Ok(pods))
        },
    )
    .await?;
    trace.say(format!(
        "the door's pods hold the routes {version}: {}",
        pods.join(", ")
    ));
    Ok(())
}

/// Waits until Prometheus reads everything of the model again.
pub async fn read_by_prometheus(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
) -> anyhow::Result<()> {
    let (doors, _) = door_pods(cluster)?;
    prometheus::holds(cluster, trace, served, doors.len()).await
}

/// The door's pods that run and stay, and how many there are to be.
fn door_pods(cluster: &Cluster) -> anyhow::Result<(Vec<String>, usize)> {
    let get = |args: &[&str]| -> anyhow::Result<Value> {
        let within = ["-n", model_door::NAMESPACE, "get", "-o", "json"];
        let text = cluster.kubectl(&[&within[..], args].concat())?;
        Ok(serde_json::from_str(&text)?)
    };
    let deployment = get(&["deployment", model_door::DEPLOYMENT])?;
    let wanted = deployment["spec"]["replicas"]
        .as_u64()
        .context("the door's Deployment has no replicas")?;
    let pods = get(&["pods", "-l", &door_label()])?;
    let running = staying(&pods)
        .filter_map(|pod| Some(pod["metadata"]["name"].as_str()?.to_owned()))
        .collect();
    Ok((running, usize::try_from(wanted)?))
}

fn door_label() -> String {
    format!("app.kubernetes.io/name={}", model_door::DEPLOYMENT)
}

/// Checks in the door's log that the router picked a pod for each of these
/// requests, by its id, and that this pod answered. Without a pick the door
/// would still answer, from any pod of the model.
async fn picked(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    answered: &[String],
) -> anyhow::Result<()> {
    // The door writes its log a while after the answer.
    let elsewhere = wait_until(
        "the door's log has each answered request",
        minutes(2),
        || async {
            let log = cluster.kubectl(&[
                "-n",
                model_door::NAMESPACE,
                "logs",
                "-l",
                &door_label(),
                "-c",
                "envoy",
                "--tail=-1",
            ]);
            Ok(match log {
                Ok(log) => picks(&log, answered),
                Err(e) => Err(format!("{e:#}")),
            })
        },
    )
    .await?;
    for tried_again in &elsewhere {
        trace.say(tried_again);
    }
    let count = answered.len();
    trace.say(if served.versions.iter().all(|version| version.copies < 2) {
        format!(
            "CHECKED: the router picked a pod for each of {count} answered requests; with one pod to pick from, this does not show that the door follows the pick"
        )
    } else {
        format!(
            "CHECKED: for each of {} of {count} answered requests, the pod that the router picked is the one that answered",
            count - elsewhere.len()
        )
    });
    Ok(())
}

/// Whether the log shows each of these requests at the pod picked for it. The
/// requests that the door tried again, and that ended at another pod, are told
/// and are no error: the first pod may have gone.
fn picks(log: &str, answered: &[String]) -> Result<Vec<String>, String> {
    let lines: BTreeMap<String, Value> = log
        .lines()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).ok()?;
            Some((line["id"].as_str()?.to_owned(), line))
        })
        .collect();
    let (mut elsewhere, mut wrong) = (Vec::new(), Vec::new());
    for id in answered {
        let Some(line) = lines.get(id) else {
            wrong.push(format!("the request {id} is not in the door's log"));
            continue;
        };
        let (picked, pod) = (&line["picked"], &line["pod"]);
        let tries = line["attempts"].as_u64().unwrap_or(1);
        let is_set = picked.as_str().is_some_and(|p| !p.is_empty() && p != "-");
        if is_set && picked == pod {
            continue;
        }
        let said = format!("the router picked {picked} for {id}, and {pod} answered");
        if is_set && tries > 1 {
            elsewhere.push(format!("{said}, at try {tries}"));
        } else {
            wrong.push(said);
        }
    }
    if wrong.is_empty() {
        Ok(elsewhere)
    } else {
        Err(wrong.join("; "))
    }
}

/// The own numbers of every router, one after the other.
async fn numbers(cluster: &Cluster, served: &Served) -> anyhow::Result<String> {
    let mut numbers = String::new();
    for version in &served.versions {
        let router = format!("svc/{}", version.router);
        numbers += &text(cluster, &served.namespace, &router, 9090, "/metrics").await?;
    }
    Ok(numbers)
}

/// Whether the routers counted these requests with this priority, or what they
/// counted so far; an error when another priority of the model's moved, since
/// nobody asked in another class.
fn counted_as(
    before: &str,
    now: &str,
    classes: &[(String, i32)],
    priority: i32,
    requests: usize,
) -> anyhow::Result<Result<(), String>> {
    let rise = |priority| counted(now, priority) - counted(before, priority);
    for (class, other) in classes.iter().filter(|(_, other)| *other != priority) {
        ensure!(
            rise(*other) == 0.0,
            "requests of the priority {priority} were counted as {other}, which is {class}"
        );
    }
    let risen = rise(priority);
    Ok(if risen >= requests as f64 {
        Ok(())
    } else {
        Err(format!("{risen} of {requests} requests counted"))
    })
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
/// in the namespace of the team's models, tries every server and every router
/// themselves.
///
/// Each of them listens: it is asked first by a way that enters its pod. Then
/// only a try that runs out of time counts as held off by the policies, since
/// a closed port would refuse at once.
async fn around_the_door(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &[&Caller<'_>],
) -> anyhow::Result<()> {
    let mut tries = Vec::new();
    for version in &served.versions {
        let servers = of_the_server(&version.name);
        for (pod, ip) in running(cluster, &served.namespace, &servers, version.copies)? {
            let port = model_door::POD_PORT;
            let target = format!("pod/{pod}");
            let engine = text(cluster, &served.namespace, &target, port, "/metrics").await?;
            trace.seen(&format!("servers/{pod}-metrics.txt"), &engine);
            ensure!(
                engine.contains("vllm:num_requests_waiting"),
                "{pod} shows none of the numbers that the router reads"
            );
            tries.push(format!("http://{ip}:{port}/v1/models"));
        }
        let routers = format!("app.kubernetes.io/name={}", version.router);
        for (pod, ip) in running(cluster, &served.namespace, &routers, 1)? {
            let target = format!("pod/{pod}");
            text(cluster, &served.namespace, &target, 9090, "/metrics").await?;
            tries.push(format!("http://{ip}:{}/", model_door::ROUTER_PORT));
            tries.push(format!("http://{ip}:9090/metrics"));
        }
    }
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
    trace.say("CHECKED: neither the model's own caller nor a pod beside the model reaches a server or a router around the door: every try runs out of time");
    Ok(())
}

/// The name and the address of every pod with this label that runs: at least
/// as many as there are to be.
fn running(
    cluster: &Cluster,
    namespace: &str,
    label: &str,
    wanted: usize,
) -> anyhow::Result<Vec<(String, String)>> {
    let list = cluster.kubectl(&["-n", namespace, "get", "pods", "-l", label, "-o", "json"])?;
    let list: Value = serde_json::from_str(&list)?;
    let pods: Vec<(String, String)> = staying(&list)
        .filter_map(|pod| {
            Some((
                pod["metadata"]["name"].as_str()?.to_owned(),
                pod["status"]["podIP"].as_str()?.to_owned(),
            ))
        })
        .collect();
    ensure!(
        pods.len() >= wanted,
        "{} of {wanted} pods run with the label {label}",
        pods.len()
    );
    Ok(pods)
}

/// The pods of a list that run and are not being ended.
fn staying(list: &Value) -> impl Iterator<Item = &Value> {
    list["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| {
            pod["metadata"]["deletionTimestamp"].is_null() && pod["status"]["phase"] == "Running"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pod_counts_once_it_is_ready_and_until_it_is_deleted() {
        let pod = |ready: &str, deleted: Value| {
            json!({
                "metadata": { "deletionTimestamp": deleted },
                "status": { "conditions": [
                    { "type": "PodScheduled", "status": "True" },
                    { "type": "Ready", "status": ready },
                ] },
            })
        };
        let gone = json!("2027-01-01T00:00:00Z");
        let pods = [
            pod("True", Value::Null),
            pod("False", Value::Null),
            pod("True", gone),
            json!({ "metadata": {}, "status": { "phase": "Pending" } }),
        ];
        assert_eq!(pods_ready(&json!({ "items": pods })), 1);
        assert_eq!(pods_ready(&json!({ "items": [] })), 0);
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

    /// Every class is asked alone, so two that changed places show: together
    /// they would add up.
    #[test]
    fn a_class_is_counted_as_its_own_priority_and_no_other() {
        let numbers = |of_100: u32, of_90: u32| {
            [(100, of_100), (90, of_90), (0, of_100 + of_90)]
                .map(|(priority, count)| {
                    format!("llm_d_epp_request_total{{priority=\"{priority}\"}} {count}\n")
                })
                .concat()
        };
        let classes = [("chat".to_owned(), 100), ("agent".to_owned(), 90)];
        let after = |now: String, priority| counted_as(&numbers(3, 1), &now, &classes, priority, 2);
        assert_eq!(after(numbers(5, 1), 100).unwrap(), Ok(()));
        assert_eq!(after(numbers(3, 3), 90).unwrap(), Ok(()));
        assert_eq!(
            after(numbers(4, 1), 100).unwrap(),
            Err("1 of 2 requests counted".to_owned())
        );
        // Swapped, and one of the two in the wrong class.
        assert_eq!(
            after(numbers(3, 3), 100).unwrap_err().to_string(),
            "requests of the priority 100 were counted as 90, which is agent"
        );
        assert!(after(numbers(5, 1), 90).is_err());
        assert!(after(numbers(5, 2), 100).is_err());
    }

    #[test]
    fn an_answered_request_went_to_the_pod_that_was_picked() {
        let log = r#"[2026-12-24 05:30:00.000][1][info][main] starting
{"id":"a","attempts":1,"picked":"10.244.0.32:8000","pod":"10.244.0.32:8000"}
{"id":"b","attempts":1,"picked":"10.244.0.32:8000","pod":"10.244.0.33:8000"}
{"id":"c","attempts":1,"picked":null,"pod":"10.244.0.32:8000"}
{"id":"d","attempts":0,"picked":null,"pod":null}
{"id":"f","attempts":2,"picked":"10.244.0.32:8000","pod":"10.244.0.33:8000"}
{"id":"g","attempts":2,"picked":null,"pod":"10.244.0.33:8000"}
"#;
        let of = |id: &str| picks(log, &[id.to_owned()]);
        assert_eq!(of("a"), Ok(vec![]));
        let other = "the router picked \"10.244.0.32:8000\" for";
        assert_eq!(
            of("b"),
            Err(format!("{other} b, and \"10.244.0.33:8000\" answered"))
        );
        // Tried again, it may end at another pod; it was picked for all the same.
        assert_eq!(
            of("f"),
            Ok(vec![format!(
                "{other} f, and \"10.244.0.33:8000\" answered, at try 2"
            )])
        );
        for id in ["c", "d", "g"] {
            assert!(of(id).is_err(), "{id}");
        }
        assert_eq!(
            of("e"),
            Err("the request e is not in the door's log".to_owned())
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
}
