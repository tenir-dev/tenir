// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the scenarios that run the keeper share: the build record, Tenir's
//! install, the keeper as the suite runs it, and the record it leaves.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tenir_cluster::Reader;
use tenir_cluster::gitops::argo::ArgoCd as Engine;
use tenir_githost::Files;
use tenir_githost::local::LocalHost;
use tenir_keeper::checks::platform::PlatformChecks;
use tenir_keeper::checks::probe::{Canary, KubeProbe};
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::{GitDir, Keeper};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::platform::Platform;
use tenir_record::{Name, Snapshot};

use crate::cluster::Cluster;
use crate::images;
use crate::keeper::SuiteProbe;
use crate::record::{IN_CLUSTER_URL, Record};

/// The build, in the order the plan gives it.
pub const BUILD: [&str; 4] = ["argo-cd", "agent-substrate", "tenir-workers", "ax"];

pub type SuiteKeeper<'r, 'c> =
    Keeper<LocalHost, GitDir, Engine<'r>, PlatformChecks<SuiteProbe<'c>>>;

pub fn lab() -> Name {
    Name::new("lab").expect("a name")
}

pub fn packs() -> anyhow::Result<Index> {
    crate::packs::index()
}

fn fixture(dir: &Path) -> anyhow::Result<Files> {
    fn walk(root: &Path, dir: &Path, out: &mut Files) -> anyhow::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                walk(root, &path, out)?;
            } else {
                let relative = path
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, Some(std::fs::read(&path)?));
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files)?;
    // The fixtures name the suite's registry at its usual port.
    let registry = crate::images::registry();
    if registry != "localhost:5001" {
        for bytes in files.values_mut().flatten() {
            if let Ok(text) = std::str::from_utf8(bytes)
                && text.contains("localhost:5001")
            {
                *bytes = text.replace("localhost:5001", &registry).into_bytes();
            }
        }
    }
    Ok(files)
}

/// The charter and the accepted workload of fixtures/records/build.
pub fn build_files() -> anyhow::Result<Files> {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/records/build"))
}

/// The charter of fixtures/records/first-task, without a workload.
pub fn first_task_files() -> anyhow::Result<Files> {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/records/first-task"))
}

/// The charter and the accepted agent of fixtures/records/agent-first, whose
/// image the scenario names once it has pushed it.
pub fn agent_first_files() -> anyhow::Result<Files> {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/records/agent-first"))
}

/// The charter and the accepted model of fixtures/records/model-served.
pub fn model_served_files() -> anyhow::Result<Files> {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/records/model-served"))
}

/// The charter of fixtures/records/service-first, and the files of its two
/// services, whose image the scenario names once it has pushed it.
pub fn service_first_files() -> anyhow::Result<Files> {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/records/service-first"))
}

pub fn inputs() -> anyhow::Result<Inputs> {
    Ok(Inputs {
        keeper_image: std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?,
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: IN_CLUSTER_URL.into(),
        default_storage_class: Some("standard".into()),
        gitops_present: false,
        today: Some(jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()),
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    })
}

/// The objects of `tenir install` for a cluster without a GitOps engine
/// that the suite applies. The suite runs the keeper itself, so the
/// keeper's Deployment and the credential placeholders stay out. Argo CD's
/// own Secrets stay: its server refuses to start without `argocd-secret`.
fn install_objects(image: &str, charter: Option<&Path>) -> anyhow::Result<Vec<Value>> {
    let tenir = std::env::var("TENIR_SUITE_TENIR").context("TENIR_SUITE_TENIR is not set")?;
    let out = Command::new(&tenir)
        .args([
            "install",
            "--cluster",
            "lab",
            "--repository",
            IN_CLUSTER_URL,
        ])
        .args(["--gitops", "none", "--image", image])
        .args(
            charter
                .into_iter()
                .flat_map(|at| [OsStr::new("--charter"), at.as_os_str()]),
        )
        .output()
        .context("tenir install")?;
    ensure!(
        out.status.success(),
        "tenir install: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let objects: Vec<Value> = serde_saphyr::from_multiple(&String::from_utf8(out.stdout)?)?;
    Ok(objects
        .into_iter()
        .filter(|o| !o.is_null() && applied_by_the_suite(o))
        .collect())
}

fn manifests<'a>(objects: impl IntoIterator<Item = &'a Value>) -> anyhow::Result<String> {
    let mut manifests = String::new();
    for object in objects {
        manifests.push_str("---\n");
        manifests.push_str(&serde_saphyr::to_string(object)?);
    }
    Ok(manifests)
}

const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// The keeper's account, and what it may read across the cluster, as
/// `tenir install` makes them, without the rest of Tenir: for a scenario
/// that reads as the keeper before anything else installs Tenir.
pub fn install_keeper_account(cluster: &Cluster, image: &str) -> anyhow::Result<()> {
    let objects = install_objects(image, None)?;
    let account: Vec<&Value> = objects.iter().filter(|o| keeper_account(o)).collect();
    ensure!(
        account.len() == 4,
        "tenir install gave {} of the keeper's namespace, account, ClusterRole and binding",
        account.len()
    );
    cluster.kubectl_with(&APPLY, Some(manifests(account)?.as_bytes()))?;
    Ok(())
}

/// Whether an object of `tenir install` is the keeper's namespace, its
/// account, or the reader role and its binding.
fn keeper_account(object: &Value) -> bool {
    let name = object["metadata"]["name"].as_str().unwrap_or("");
    match object["kind"].as_str().unwrap_or("") {
        "Namespace" => name == "tenir-system",
        "ServiceAccount" => name == "tenir-keeper",
        "ClusterRole" | "ClusterRoleBinding" => name == "tenir-reader",
        _ => false,
    }
}

/// The image names Argo CD's workloads take when the suite applies `tenir
/// install` over an Argo CD that a scenario before left.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArgoImages {
    /// `tenir install`'s own, upstream's. Argo CD restarts onto them, and
    /// again at the keeper's argo-cd step, which pins the same images to the
    /// charter's registry: the path of a first install, which the scenarios
    /// that prove the build take.
    Installed,
    /// The ones Argo CD runs, where they are the same images by digest, so
    /// that neither the install nor the argo-cd step restarts it: for the
    /// scenarios that only need Tenir installed.
    Running,
}

/// `tenir install` for a cluster without a GitOps engine, applied twice as
/// it says, without what [`install_objects`] leaves out.
pub fn install_tenir(cluster: &Cluster, image: &str, argo: ArgoImages) -> anyhow::Result<()> {
    install_tenir_alone(cluster, image, argo, None)?;
    put_snapshot_keys(cluster)
}

/// [`install_tenir`] without the keys of the store that Agent Substrate
/// keeps its snapshots in: for a cluster that has neither. `charter` is the
/// file that `tenir install` is given as the record's.
pub fn install_tenir_alone(
    cluster: &Cluster,
    image: &str,
    argo: ArgoImages,
    charter: Option<&Path>,
) -> anyhow::Result<()> {
    let mut objects = install_objects(image, charter)?;
    if argo == ArgoImages::Running {
        let running: Value = serde_json::from_str(&cluster.kubectl(&[
            "-n",
            "argocd",
            "get",
            "deployments,statefulsets",
            "-o",
            "json",
        ])?)?;
        keep_running_images(&mut objects, &running);
    }
    let manifests = manifests(&objects)?;
    let _ = cluster.kubectl_with(&APPLY, Some(manifests.as_bytes()));
    cluster.kubectl(&[
        "wait",
        "--for=condition=Established",
        "--timeout=2m",
        "crd/applications.argoproj.io",
        "crd/appprojects.argoproj.io",
    ])?;
    cluster.kubectl_with(&APPLY, Some(manifests.as_bytes()))?;
    for workload in [
        "deployment/argocd-server",
        "deployment/argocd-repo-server",
        "statefulset/argocd-application-controller",
    ] {
        cluster.kubectl(&[
            "-n",
            "argocd",
            "rollout",
            "status",
            workload,
            "--timeout=10m",
        ])?;
    }
    Ok(())
}

/// The keys of the suite's S3 store, `tenir-any-s3`, in the Secret both
/// object-store sidecars read, made with kubectl as ops make it: the suite's
/// charter names the bucket in the form of Tenir 0.8.0 and 0.8.1, whose Secret is
/// `ate-snapshot-store-keys`. `suite/cluster/up.sh` makes the store and the
/// keys file.
pub fn put_snapshot_keys(cluster: &Cluster) -> anyhow::Result<()> {
    let keys = std::env::var("TENIR_SUITE_WORK")
        .map(|work| PathBuf::from(work).join("snapshot-keys"))
        .context("TENIR_SUITE_WORK is not set")?;
    ensure!(
        keys.is_file(),
        "{} is not there: suite/cluster/up.sh makes the S3 store and its keys",
        keys.display()
    );
    let namespace = cluster.kubectl(&[
        "create",
        "namespace",
        "ate-system",
        "--dry-run=client",
        "-o",
        "yaml",
    ])?;
    cluster.kubectl_with(&APPLY, Some(namespace.as_bytes()))?;
    let from = format!("--from-env-file={}", keys.display());
    let secret = cluster.kubectl(&[
        "-n",
        "ate-system",
        "create",
        "secret",
        "generic",
        "ate-snapshot-store-keys",
        &from,
        "--dry-run=client",
        "-o",
        "yaml",
    ])?;
    cluster.kubectl_with(&APPLY, Some(secret.as_bytes()))?;
    Ok(())
}

/// Gives each container of Argo CD's workloads in `objects` the image that
/// `running`, a list of the cluster's Deployments and StatefulSets in
/// Argo CD's namespace, runs it with, where the two are the same image by
/// digest under other names. Any other image stays as it is.
fn keep_running_images(objects: &mut [Value], running: &Value) {
    const CONTAINERS: [&str; 2] = ["containers", "initContainers"];
    let key = |workload: &Value, container: &Value| {
        (
            workload["kind"].as_str().unwrap_or_default().to_owned(),
            workload["metadata"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            container["name"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let mut images = BTreeMap::new();
    for workload in running["items"].as_array().into_iter().flatten() {
        for list in CONTAINERS {
            for container in workload["spec"]["template"]["spec"][list]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(image) = container["image"].as_str() {
                    images.insert(key(workload, container), image.to_owned());
                }
            }
        }
    }
    let digest = |image: &str| image.split_once('@').map(|(_, d)| d.to_owned());
    for workload in objects
        .iter_mut()
        .filter(|o| o["metadata"]["namespace"] == "argocd")
    {
        let shape = workload.clone();
        for list in CONTAINERS {
            // A pointer, as indexing a value to change it would add the
            // fields it does not have to every object that is no workload.
            let Some(containers) = workload
                .pointer_mut(&format!("/spec/template/spec/{list}"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for container in containers {
                let Some(live) = images.get(&key(&shape, container)) else {
                    continue;
                };
                let installed = container["image"].as_str().unwrap_or_default();
                if digest(installed).is_some() && digest(installed) == digest(live) {
                    container["image"] = Value::String(live.clone());
                }
            }
        }
    }
}

/// `files` with each charter naming the suite's registry under its address
/// on the cluster's network instead of this machine's `localhost:5001`, for
/// its wraps and its mirror alike: a worker of Agent Substrate fetches an
/// actor's image (a wrapped task, AX's task runner) from its own pod, where
/// `localhost:5001` is the pod itself, and the nodes' mapping of that name
/// does not apply. The address is one that this machine, the nodes' runtime
/// and a worker's fetch all reach (`suite/cluster/registry-address.sh`).
pub fn charters_at_the_cluster_registry(files: Files) -> anyhow::Result<Files> {
    Ok(charters_renamed(
        files,
        &crate::images::registry(),
        &crate::images::cluster_registry()?,
    ))
}

/// `files` with the registry `here` named `there` in each charter alone.
fn charters_renamed(mut files: Files, here: &str, there: &str) -> Files {
    let (here, there) = (format!("{here}/"), format!("{there}/"));
    for (path, bytes) in &mut files {
        if !path.starts_with("charter/") {
            continue;
        }
        if let Some(bytes) = bytes
            && let Ok(text) = std::str::from_utf8(bytes)
            && text.contains(&here)
        {
            *bytes = text.replace(&here, &there).into_bytes();
        }
    }
    files
}

/// What a scenario before may have left that a fresh record does not hold:
/// AX and the worker pool. The keeper surveys `ax-system`, finds an AX its
/// record does not hold and calls it foreign, so the build stops at once.
/// Both packs lay down a namespace and everything else of them in it; the
/// only objects outside the two namespaces are AX's ClusterRole and
/// ClusterRoleBinding `ax-server`, which a build applies again and the
/// survey does not read, so they stay. Agent Substrate (`ate-system`) stays:
/// a build takes it over, and `substrate-upgrade` removes it when it needs
/// the cluster without it.
///
/// Argo CD would lay both down again from the last record while they go, so
/// its automated sync is off until the next install applies it anew. The
/// workers go before their namespace ([`delete_namespaces`] says why).
pub fn take_the_task_side_away(cluster: &Cluster) -> anyhow::Result<()> {
    let argo = [
        "-n",
        "argocd",
        "get",
        "applications.argoproj.io",
        "-o",
        "name",
    ];
    // On a cluster that never had Argo CD there is no such kind.
    for application in cluster.kubectl(&argo).unwrap_or_default().lines() {
        cluster.kubectl(&[
            "-n",
            "argocd",
            "patch",
            application,
            "--type=merge",
            "-p",
            r#"{"spec":{"syncPolicy":{"automated":null}}}"#,
        ])?;
    }
    let workers = ["-n", "tenir-workers"];
    let _ = cluster.kubectl(
        &[
            &workers[..],
            &["delete", "workerpools.ate.dev", "--all", "--timeout=3m"],
        ]
        .concat(),
    );
    let _ = cluster.kubectl(
        &[
            &workers[..],
            &["wait", "--for=delete", "pod", "--all", "--timeout=3m"],
        ]
        .concat(),
    );
    let both = [
        "namespace",
        "ax-system",
        "tenir-workers",
        "--ignore-not-found",
    ];
    // A sync that was under way may still have made one again.
    for _ in 0..3 {
        delete_namespaces(cluster, &["ax-system", "tenir-workers"])?;
        if cluster
            .kubectl(&[&["get"], &both[..], &["-o", "name"]].concat())?
            .trim()
            .is_empty()
        {
            println!("  no AX and no worker pool on the cluster");
            return Ok(());
        }
    }
    bail!("Argo CD lays down again the AX or the worker pool that the scenario before left")
}

/// Deletes `namespaces` and waits, ten minutes at most, until they are gone.
///
/// Kubernetes looks at a namespace that goes once, and again only after half
/// the time its pods may take to stop: minutes, for a worker. The worker pool
/// comes back within seconds of its deletion now and then, so its namespace
/// goes with new pods in it: they stopped in ten seconds, and the namespace
/// stayed two to five minutes more. A change of the namespace makes Kubernetes
/// look at once, so each look here is a change of its annotation.
pub fn delete_namespaces(cluster: &Cluster, namespaces: &[&str]) -> anyhow::Result<()> {
    let began = Instant::now();
    let delete = ["delete", "namespace", "--ignore-not-found", "--wait=false"];
    cluster.kubectl(&[&delete[..], namespaces].concat())?;
    loop {
        let get = ["get", "namespace", "--ignore-not-found", "-o", "name"];
        let left = cluster.kubectl(&[&get[..], namespaces].concat())?;
        if left.trim().is_empty() {
            return Ok(());
        }
        ensure!(
            began.elapsed() < Duration::from_secs(600),
            "still there ten minutes after their deletion: {}",
            left.split_whitespace().collect::<Vec<_>>().join(", ")
        );
        for namespace in left.split_whitespace() {
            let looked = format!("suite.tenir.dev/looked={}", began.elapsed().as_millis());
            // It may go between the two.
            let _ = cluster.kubectl(&["annotate", "--overwrite", namespace, &looked]);
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// A fresh record from the build fixture, the pack images the plan needs in
/// the kind registry, Tenir installed as `tenir install` has it, and, when
/// `publish`, the record on the cluster's Git server.
pub fn prepare(cluster: &Cluster, publish: bool) -> anyhow::Result<(Record, Inputs)> {
    prepare_from(cluster, build_files()?, publish, ArgoImages::Installed)
}

/// As [`prepare`], from other files, with Argo CD's images as `argo` says.
pub fn prepare_from(
    cluster: &Cluster,
    files: Files,
    publish: bool,
    argo: ArgoImages,
) -> anyhow::Result<(Record, Inputs)> {
    let files = charters_at_the_cluster_registry(files)?;
    let sources = files
        .iter()
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let (snapshot, errors) = Snapshot::from_files(sources);
    ensure!(errors.is_empty(), "the build record: {errors:?}");
    let inputs = inputs()?;
    let packs = packs()?;
    let planned = plan(&snapshot, &lab(), &packs, &inputs);
    // The first-task record names no component yet. Copy every image the
    // release pins, so a step that renders one later can pull it.
    if let Some(registry) = snapshot
        .charters
        .get(&lab())
        .and_then(|c| c.registry())
        .and_then(|registry| registry.mirror())
    {
        images::copy_all(&tenir_packs::mirror::release_copies(
            &packs, registry, false,
        ))?;
    } else {
        images::copy_all(&planned.copies)?;
    }
    let record = Record::create(&files)?;
    if publish {
        record.publish(cluster)?;
        take_the_task_side_away(cluster)?;
    }
    install_tenir(cluster, &inputs.keeper_image, argo)?;
    println!("  Tenir is installed");
    Ok((record, inputs))
}

/// What the platform renders to when Agent Substrate is all it has.
pub fn substrate_alone() -> anyhow::Result<Generated> {
    let files = build_files()?;
    let sources = files
        .iter()
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let (mut record, _) = tenir_record::Snapshot::from_files(sources);
    let packs = packs()?;
    let planned = plan(&record, &lab(), &packs, &inputs()?);
    let substrate = planned
        .components
        .iter()
        .find(|p| p.component.name.as_str() == "agent-substrate")
        .context("Agent Substrate in the plan")?;
    record.platforms.insert(
        lab(),
        Platform {
            kind: tenir_record::platform::PlatformKind::Platform,
            version: tenir_record::Version::V1alpha1,
            cluster: lab(),
            release: env!("CARGO_PKG_VERSION").into(),
            build: None,
            components: vec![substrate.component.clone()],
            workloads: Vec::new(),
            agents: Vec::new(),
            models: Vec::new(),
            retired_models: Vec::new(),
            former_callers: Vec::new(),
            services: Vec::new(),
        },
    );
    render(&record, &lab(), &packs, &ArgoCd).map_err(|e| anyhow::anyhow!("{e:?}"))
}

/// Whether a change of the build waits for ops under the suite's
/// charters: a first build, whose steps are platform-install, and its undo,
/// which removes components; each install step and each adoption, which
/// are platform-install; and not the end of a build or an install, which
/// changes no class, nor the record of a decline.
pub fn a_build_step_for_ops(title: &str) -> bool {
    let ends = title.ends_with(": done") || title.ends_with(": declined");
    ((title.starts_with("Build the platform ") || title.starts_with("Install ")) && !ends)
        || title.starts_with("Adopt ")
}

/// The keeper as the suite runs it, with the bare repository it works on
/// and the directory that holds it.
pub fn keeper<'r, 'c>(
    cluster: &'c Cluster,
    reader: &'r Reader,
    record: Record,
    inputs: Inputs,
) -> anyhow::Result<(SuiteKeeper<'r, 'c>, PathBuf, TempDir)> {
    let bare = record.host.repository().to_owned();
    let Record { host, dir } = record;
    Ok((keeper_on(cluster, reader, host, inputs)?, bare, dir))
}

/// The keeper as the suite runs it, on the record `host` holds.
pub fn keeper_on<'r, 'c>(
    cluster: &'c Cluster,
    reader: &'r Reader,
    host: LocalHost,
    inputs: Inputs,
) -> anyhow::Result<SuiteKeeper<'r, 'c>> {
    let bare = host.repository().to_owned();
    let mut checks = PlatformChecks::new(SuiteProbe {
        kube: KubeProbe {
            reader: reader.clone(),
            canary: Canary::new(String::new()),
            substrate: None,
        },
        cluster,
        api: crate::substrate::Api::default(),
    });
    checks.attempts = 30;
    // The keeper reads the issuer the API server names, as in its pod: the
    // door it installs trusts it (suite/cluster/up.sh, TENIR_SUITE_ISSUER).
    let keeper = Keeper::new(lab(), host, GitDir(bare.clone()), packs()?)
        .with(Engine::new(reader), checks, inputs)
        .with_issuers(std::sync::Arc::new(tenir_keeper::issuer::ClusterIssuer {
            reader: reader.clone(),
        }));
    Ok(keeper)
}

/// The suite applies Argo CD's own objects, including the empty Secret its
/// server requires, and leaves out the keeper Deployment and Tenir's
/// credential placeholders.
fn applied_by_the_suite(object: &Value) -> bool {
    let name = object["metadata"]["name"].as_str().unwrap_or("");
    let keeper = object["kind"] == "Deployment" && name == "tenir-keeper";
    let placeholder = object["kind"] == "Secret" && name.starts_with("tenir");
    !keeper && !placeholder
}

/// The record at the head of main.
pub fn head_record(bare: &Path) -> anyhow::Result<Snapshot> {
    let head = Command::new("git")
        .arg("-C")
        .arg(bare)
        .args(["rev-parse", "main"])
        .output()?;
    let (snapshot, errors) = Snapshot::from_git(bare, String::from_utf8(head.stdout)?.trim())?;
    ensure!(errors.is_empty(), "the record: {errors:?}");
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(kind: &str, name: &str) -> Value {
        serde_json::json!({ "kind": kind, "metadata": { "name": name } })
    }

    /// The charters name the registry under its address on the cluster's
    /// network, wraps and mirror alike; nothing else of the record changes.
    #[test]
    fn the_charters_alone_name_the_cluster_s_registry() {
        let mut files = Files::new();
        files.insert(
            "charter/lab.yaml".into(),
            Some(
                b"registry:\n  wraps: localhost:5001/tenir\n  mirror: localhost:5001/tenir\nmustReuse: { registry: localhost:5001/tenir }\n"
                    .to_vec(),
            ),
        );
        let workload = b"image: localhost:5001/tenir/samples/echo:suite\n".to_vec();
        files.insert(
            "workloads/growth/echo/workload.yaml".into(),
            Some(workload.clone()),
        );
        let renamed = charters_renamed(files, "localhost:5001", "172.18.0.4:5000");
        assert_eq!(
            String::from_utf8(renamed["charter/lab.yaml"].clone().unwrap()).unwrap(),
            "registry:\n  wraps: 172.18.0.4:5000/tenir\n  mirror: 172.18.0.4:5000/tenir\nmustReuse: { registry: 172.18.0.4:5000/tenir }\n"
        );
        assert_eq!(
            renamed["workloads/growth/echo/workload.yaml"],
            Some(workload)
        );
    }

    #[test]
    fn argo_cd_s_own_secret_is_applied() {
        assert!(applied_by_the_suite(&object("Secret", "argocd-secret")));
        assert!(applied_by_the_suite(&object(
            "Secret",
            "argocd-notifications-secret"
        )));
        assert!(applied_by_the_suite(&object("Deployment", "argocd-server")));
    }

    fn workload(kind: &str, namespace: &str, name: &str, image: &str) -> Value {
        serde_json::json!({
            "kind": kind,
            "metadata": { "name": name, "namespace": namespace },
            "spec": { "template": { "spec": {
                "initContainers": [{ "name": "copyutil", "image": image }],
                "containers": [{ "name": name, "image": image }],
            } } },
        })
    }

    fn images(object: &Value) -> Vec<&str> {
        let spec = &object["spec"]["template"]["spec"];
        [&spec["initContainers"][0], &spec["containers"][0]]
            .iter()
            .map(|c| c["image"].as_str().unwrap_or_default())
            .collect()
    }

    #[test]
    fn argo_cd_keeps_the_names_it_runs_its_images_by() {
        let upstream = "quay.io/argoproj/argocd:v3.6.1@sha256:aaa";
        let mirrored = "localhost:5001/tenir/argocd:v3.6.1@sha256:aaa";
        let running = serde_json::json!({ "items": [
            workload("Deployment", "argocd", "argocd-server", mirrored),
            workload("StatefulSet", "argocd", "argocd-application-controller", "localhost:5001/tenir/argocd:v3.6.0@sha256:bbb"),
        ] });
        let mut objects = vec![
            workload("Deployment", "argocd", "argocd-server", upstream),
            // Another image than the one it runs: a new install's.
            workload(
                "StatefulSet",
                "argocd",
                "argocd-application-controller",
                upstream,
            ),
            // Not running yet.
            workload("Deployment", "argocd", "argocd-repo-server", upstream),
            // Not Argo CD's.
            workload("Deployment", "tenir-system", "argocd-server", upstream),
            // No workload: it stays exactly as it is.
            serde_json::json!({
                "kind": "ConfigMap",
                "metadata": { "name": "argocd-cm", "namespace": "argocd" },
                "data": {},
            }),
        ];
        let config = objects[4].clone();
        keep_running_images(&mut objects, &running);
        assert_eq!(images(&objects[0]), [mirrored, mirrored]);
        assert_eq!(images(&objects[1]), [upstream, upstream]);
        assert_eq!(images(&objects[2]), [upstream, upstream]);
        assert_eq!(images(&objects[3]), [upstream, upstream]);
        assert_eq!(objects[4], config);
    }

    #[test]
    fn the_keeper_and_its_placeholders_stay_out() {
        assert!(!applied_by_the_suite(&object("Deployment", "tenir-keeper")));
        assert!(!applied_by_the_suite(&object("Secret", "tenir-github-app")));
        assert!(!applied_by_the_suite(&object(
            "Secret",
            "tenir-record-repository"
        )));
    }
}
