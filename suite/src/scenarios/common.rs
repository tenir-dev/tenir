// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the scenarios that run the keeper share: the build record, Tenir's
//! install, the keeper as the suite runs it, and the record it leaves.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, ensure};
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

pub fn inputs() -> anyhow::Result<Inputs> {
    Ok(Inputs {
        keeper_image: std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?,
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: IN_CLUSTER_URL.into(),
        kind_cluster: Some(
            std::env::var("TENIR_SUITE_CLUSTER").unwrap_or_else(|_| "tenir-suite".into()),
        ),
        default_storage_class: Some("standard".into()),
        gitops_present: false,
        today: Some(jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()),
        also: Vec::new(),
        registry_endpoints: Vec::new(),
    })
}

/// The objects of `tenir install` for a cluster without a GitOps engine
/// that the suite applies. The suite runs the keeper itself, so the
/// keeper's Deployment and the credential placeholders stay out. Argo CD's
/// own Secrets stay: its server refuses to start without `argocd-secret`.
fn install_objects(image: &str) -> anyhow::Result<Vec<Value>> {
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
    let objects = install_objects(image)?;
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

/// `tenir install` for a cluster without a GitOps engine, applied twice as
/// it says, without what [`install_objects`] leaves out.
pub fn install_tenir(cluster: &Cluster, image: &str) -> anyhow::Result<()> {
    let objects = install_objects(image)?;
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

/// A fresh record from the build fixture, the pack images the plan needs in
/// the kind registry, Tenir installed, and, when `publish`, the record on
/// the cluster's Git server.
pub fn prepare(cluster: &Cluster, publish: bool) -> anyhow::Result<(Record, Inputs)> {
    prepare_from(cluster, build_files()?, publish)
}

/// As [`prepare`], from other files.
pub fn prepare_from(
    cluster: &Cluster,
    files: Files,
    publish: bool,
) -> anyhow::Result<(Record, Inputs)> {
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
        .and_then(|c| c.must_reuse.registry.as_ref())
    {
        images::copy_all(&tenir_packs::mirror::release_copies(&packs, registry))?;
    } else {
        images::copy_all(&planned.copies)?;
    }
    let record = Record::create(&files)?;
    if publish {
        record.publish(cluster)?;
    }
    install_tenir(cluster, &inputs.keeper_image)?;
    println!("  Tenir is installed");
    Ok((record, inputs))
}

/// Whether a change of the build waits for ops under the suite's
/// charters: each install step and each adoption, which are
/// platform-install, and not the end of an install, which changes no class.
pub fn a_build_step_for_ops(title: &str) -> bool {
    (title.starts_with("Install ") && !title.ends_with(": done")) || title.starts_with("Adopt ")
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
    let mut checks = PlatformChecks::new(SuiteProbe {
        kube: KubeProbe {
            reader: reader.clone(),
            canary: Canary::new(String::new()),
        },
        cluster,
    });
    checks.attempts = 30;
    let keeper = Keeper::new(lab(), host, GitDir(bare.clone()), packs()?).with(
        Engine::new(reader),
        checks,
        inputs,
    );
    Ok((keeper, bare, dir))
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

    #[test]
    fn argo_cd_s_own_secret_is_applied() {
        assert!(applied_by_the_suite(&object("Secret", "argocd-secret")));
        assert!(applied_by_the_suite(&object(
            "Secret",
            "argocd-notifications-secret"
        )));
        assert!(applied_by_the_suite(&object("Deployment", "argocd-server")));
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
