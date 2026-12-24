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
//! - while it is proven, its proof is answered, and its caller is told to wait
//!   and refused at the version's own address;
//! - then it serves, as [`model::serves`] checks from the outside: answers
//!   piece by piece, refusals, priorities, the router's choice, Prometheus and
//!   the ways around the door;
//! - no pod of the cluster fails, restarts again and again, or is replaced
//!   when nobody touches it.
//!
//! llm-d's inference simulator stands in for the model server, on a GPU that
//! does not exist ([`crate::packs::simulated_engine`]). Everything else is
//! what a cluster of a user would run. The keeper takes no part yet: models
//! are off in what Tenir ships, where the gate refuses them, and nothing here
//! asks the gate.
//!
//! What it saw is kept under `<work>/model-served`, whether it passes or not.

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tenir_githost::Files;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, model_door, render};
use tenir_record::model::{ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::platform::{Component, Parameter, Platform, PlatformKind};
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot, Version};

use super::common::{self, ArgoImages, lab};
use super::model::watch::{Load, Trace, pods, unsteady};
use super::model::{self, APPLY, Callers, Served, minutes};
use crate::cluster::{Cluster, wait_until};
use crate::images;
use crate::record::{IN_CLUSTER_URL, Record};

const TEAM: &str = "support";
const MODEL: &str = "support-assistant";
/// The claim that the model's source names, and the class of
/// `suite/cluster/models-up.sh`, whose volume holds the files.
const CLAIM: &str = "files";
const CLASS: &str = "suite-models";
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

/// Argo CD's applications once what models need is in the record.
const APPLICATIONS: [&str; 4] = ["tenir-system", "tenir-serving", "tenir-models", TASKS];

/// The application of the tasks, and the one error that is taken from it. A
/// record without tasks has no folder for them, and Argo CD says so for as
/// long as there is none. When Tenir no longer leaves it that way, this goes,
/// with [`has_no_tasks`] and [`Tasks`].
const TASKS: &str = "tenir-apps";
const NO_TASKS: &str = "platform/lab/apps: app path does not exist";

/// The namespaces and the kinds that only agents and tasks bring.
const OF_AGENTS: [&str; 5] = [
    "ate-system",
    "ax-system",
    "tenir-workers",
    "tenir-door",
    "tenir-install",
];
const KINDS_OF_AGENTS: &str = ".ate.dev";

/// The priorities of the model's three classes at the router: two with a
/// promise, and one without.
const PRIORITIES: [i32; 3] = [100, 90, -10];

/// How long the cluster is left alone while its restarts are counted.
const QUIET: Duration = Duration::from_secs(60);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "model-served")?;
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
    let files = rendered(&charter, start, &packs)?;
    trace.keep("1-argo-cd", &files);
    let record = Record::create(&files)?;
    let publish = || async { record.publish(cluster) };
    let head = model::again("publishing the record", publish).await?;
    common::install_tenir_alone(
        cluster,
        &common::inputs()?.keeper_image,
        ArgoImages::Installed,
    )?;
    settled(cluster, &head, &["tenir-system"], minutes(10)).await?;

    trace.part("what models need");
    let step = async |name: &str, platform: Platform, message: &str| -> anyhow::Result<String> {
        let files = rendered(&charter, platform, &packs)?;
        trace.keep(name, &files);
        record.commit(&files, message)?;
        model::again("publishing the record", publish).await
    };
    let routes = model_door::routes_version(&whole, &packs);
    let head = step("2-what-models-need", whole, "Install what models need").await?;
    let tasks = settled(cluster, &head, &APPLICATIONS, minutes(15)).await?;
    model::door_holds(cluster, trace, &routes).await?;
    let brought = brought_for_agents(cluster)?;
    ensure!(
        brought.is_empty(),
        "the platform for models has what only agents need: {}",
        brought.join(", ")
    );
    trace.say("CHECKED: the platform settled with cert-manager, KServe, the models' door and Prometheus, and with nothing that only agents need");
    trace.say(match tasks {
        Tasks::HaveNoFolder => format!(
            "EXCEPT: {TASKS}, which Argo CD cannot compare in a record without tasks: {NO_TASKS}"
        ),
        Tasks::Settled => {
            format!(
                "{TASKS} settled too, so the scenario need not make an exception of it any more"
            )
        }
    });

    trace.part("the model, from its files to Ready");
    let place = async |name: &str, phase, weight, message: &str| -> anyhow::Result<_> {
        let platform = platform(&packs, &needs, vec![placed(&charter, phase, weight)?])?;
        let head = step(name, platform, message).await?;
        let served = Served::in_record(record.host.repository(), &packs, TEAM, MODEL)?;
        Ok((head, served))
    };
    let (head, served) = place(
        "3-proving",
        ModelPhase::Proving,
        0,
        "Place the model support-assistant",
    )
    .await?;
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
    let callers = Callers::start(cluster, trace, &served)?;
    model::door_holds(cluster, trace, &served.routes).await?;
    proven(cluster, trace, &served, &callers).await?;

    trace.part("the version serves");
    let (head, served) = place(
        "4-serving",
        ModelPhase::Serving,
        100,
        "Serve the model support-assistant",
    )
    .await?;
    settled(cluster, &head, &APPLICATIONS, minutes(10)).await?;
    ensure!(
        served.priorities().iter().map(|(_, p)| *p).eq(PRIORITIES),
        "the model's classes are {:?}",
        served.priorities()
    );
    model::serves(cluster, trace, &served, &callers).await?;

    trace.part("a quiet minute");
    let before = pods(cluster)?;
    let began = load.elapsed();
    tokio::time::sleep(QUIET).await;
    let after = pods(cluster)?;
    let wrong = unsteady(&before, &after);
    ensure!(
        wrong.is_empty(),
        "the cluster's pods are not steady: {}",
        wrong.join("; ")
    );
    let restarted: Vec<String> = after
        .iter()
        .filter(|(_, pod)| pod.restarts > 0)
        .map(|(name, _)| name.clone())
        .collect();
    trace.say(format!(
        "CHECKED: of the cluster's {} pods, none failed, was replaced or restarted in a minute, and none restarted more than once; restarted once since the start: {}",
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

/// While the version is proven, its proof alone is answered, at the version's
/// own address: the caller that the model names is refused there, and told to
/// wait at the model's.
async fn proven(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &Callers<'_>,
) -> anyhow::Result<()> {
    let (at_the_version, called) = (served.address_of_version(), served.called());
    let answer = callers
        .beside
        .until(
            "the proof is answered",
            &at_the_version,
            &called,
            "chat",
            200,
        )
        .await?;
    trace.say(format!(
        "CHECKED: while the version is proven, its proof is answered through the door: {}",
        answer.streamed()?
    ));
    for (address, status, refusal) in [
        (&at_the_version, 403, "caller_not_allowed"),
        (&served.address(), 404, "model_being_proven"),
    ] {
        let told = callers.named.ask(address, &called, "chat")?;
        ensure!(
            told.status == status && told.refusal() == refusal,
            "while the version is proven, the model's own caller got HTTP {} at {address}: {}",
            told.status,
            told.body()
        );
        trace.say(format!(
            "CHECKED: while the version is proven, the model's own caller gets {status}, {refusal}, at {address}"
        ));
    }
    model::picked(cluster, trace, &[answer.id()?]).await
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

/// How the application of the tasks is once the others settled.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tasks {
    Settled,
    HaveNoFolder,
}

/// Waits until Argo CD holds each of `applications` at `revision`, applied
/// and healthy, but for the one exception of [`has_no_tasks`].
async fn settled(
    cluster: &Cluster,
    revision: &str,
    applications: &[&str],
    limit: Duration,
) -> anyhow::Result<Tasks> {
    let what = format!("Argo CD settled at {}", &revision[..8.min(revision.len())]);
    wait_until(&what, limit, || async {
        let read = cluster
            .kubectl(&["-n", "argocd", "get", "applications", "-o", "json"])
            .and_then(|text| Ok(serde_json::from_str::<Value>(&text)?));
        Ok(match read {
            Ok(list) => settled_in(&list, revision, applications),
            Err(e) => Err(format!("{e:#}")),
        })
    })
    .await
}

/// Whether the applications are settled, or what keeps them from it, in Argo
/// CD's own words.
fn settled_in(list: &Value, revision: &str, applications: &[&str]) -> Result<Tasks, String> {
    let mut why = Vec::new();
    let mut tasks = Tasks::Settled;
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
        if *name == TASKS && has_no_tasks(status) {
            tasks = Tasks::HaveNoFolder;
            continue;
        }
        let (sync, health) = (&status["sync"], &status["health"]);
        let operation = &status["operationState"];
        if sync["status"] == "Synced"
            && sync["revision"] == revision
            && health["status"] == "Healthy"
            // Argo CD applies nothing, and has no operation, for an
            // application that was as it should be from the start.
            && (operation.is_null() || operation["phase"] == "Succeeded")
        {
            continue;
        }
        let word = |v: &Value| v.as_str().unwrap_or("-").to_owned();
        let mut line = format!(
            "{name} is {} at {}, {}, its sync {}: {}",
            word(&sync["status"]),
            word(&sync["revision"]),
            word(&health["status"]),
            word(&operation["phase"]),
            word(&operation["message"]),
        );
        for condition in status["conditions"].as_array().into_iter().flatten() {
            line.push_str(&format!("; {}", word(&condition["message"])));
        }
        why.push(line);
    }
    if why.is_empty() {
        Ok(tasks)
    } else {
        Err(why.join("; "))
    }
}

/// Whether all that Argo CD holds against the application is that the record
/// has no folder of tasks ([`NO_TASKS`]).
fn has_no_tasks(status: &Value) -> bool {
    let Some([only]) = status["conditions"].as_array().map(Vec::as_slice) else {
        return false;
    };
    only["type"] == "ComparisonError"
        && only["message"]
            .as_str()
            .is_some_and(|message| message.trim_end().ends_with(NO_TASKS))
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
        let whole = platform(&packs, &needs, vec![serving.clone()]).expect("a platform");
        let served = Served::of(&whole, &packs, TEAM, MODEL).expect("the model");
        assert_eq!(served.address(), "support/support-assistant");
        assert!(served.priorities().iter().map(|(_, p)| *p).eq(PRIORITIES));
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
        assert_eq!(settled_in(&done, "abc", &apps), Ok(Tasks::Settled));
        for not_yet in [
            one("Synced", "before", "Healthy", "Succeeded"),
            one("OutOfSync", "abc", "Healthy", "Succeeded"),
            one("Synced", "abc", "Progressing", "Succeeded"),
            one("Synced", "abc", "Healthy", "Running"),
        ] {
            assert!(settled_in(&not_yet, "abc", &apps).is_err(), "{not_yet}");
        }
        assert_eq!(
            settled_in(&one("OutOfSync", "abc", "Missing", "Failed"), "abc", &apps).unwrap_err(),
            "tenir-system is OutOfSync at abc, Missing, its sync Failed: one or more objects failed"
        );
        assert_eq!(
            settled_in(&done, "abc", &["tenir-models"]).unwrap_err(),
            "tenir-models is not there"
        );
    }

    /// The tasks' application may lack its folder, and nothing else; no other
    /// application may.
    #[test]
    fn only_the_tasks_may_have_no_folder() {
        let list = |name: &str, conditions: Value| {
            json!({ "items": [{ "metadata": { "name": name }, "status": {
                "sync": { "status": "Unknown" },
                "health": { "status": "Healthy" },
                "conditions": conditions,
            } }] })
        };
        let error = |message: &str| json!({ "type": "ComparisonError", "message": message });
        let missing = error(
            "Failed to load target state: rpc error: code = Unknown desc = platform/lab/apps: app path does not exist",
        );
        let no_folder = json!([missing.clone()]);
        assert_eq!(
            settled_in(&list(TASKS, no_folder.clone()), "abc", &[TASKS]),
            Ok(Tasks::HaveNoFolder)
        );
        for other in [
            json!([]),
            json!([error("platform/lab/models: app path does not exist")]),
            json!([error("the repository does not answer")]),
            json!([missing.clone(), { "type": "SyncError", "message": "failed" }]),
            json!([{ "type": "SyncError", "message": NO_TASKS }]),
        ] {
            let list = list(TASKS, other);
            assert!(settled_in(&list, "abc", &[TASKS]).is_err(), "{list}");
        }
        let system = list("tenir-system", no_folder);
        let why = settled_in(&system, "abc", &["tenir-system"]).unwrap_err();
        assert!(why.ends_with(NO_TASKS), "{why}");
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
