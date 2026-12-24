// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate's upgrade on the suite cluster, in upstream's order. The
//! platform is built with the previous pins of Agent Substrate and of its
//! workers, kept under `suite/packs/previous`, and keeps a sample workload. An
//! Agent Substrate that an earlier scenario left is taken away first. Then the release that moves them becomes available, and the keeper moves
//! both: every step's Job runs, the workers move and the database is backed up
//! before the API server moves. The scenario sees that the new API server and
//! the install's Job, which deploys every part, came after the backup, and that
//! the cluster ends on the new images with the workload running.

use std::time::Duration;

use anyhow::{Context, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use serde_json::{Value, json};
use tenir_record::changelog::Outcome;

use super::common::{self, lab};
use super::task::{Setup, echo};
use crate::cluster::Cluster;

/// The packs whose previous release the platform is built with.
pub(super) const PACKS: [&str; 2] = ["agent-substrate", "worker-pool"];
/// The namespace and the name of the Job that takes Agent Substrate away.
const REMOVER: (&str, &str) = ("tenir-suite", "agent-substrate-away");
/// Agent Substrate's upgrade steps, in upstream's order.
pub(super) const STEPS: &[&str] = &[
    "certificates",
    "node-agent",
    "pause",
    "worker-pools",
    "backup",
    "api-server",
    "controller",
    "network",
    "sandbox-config",
    "rest",
    "installer",
];

/// The label that names a worker's pool on each of its pods: Agent
/// Substrate's, which the keeper's check of a roll selects the workers by.
pub(super) const WORKER_LABEL: &str = "ate.dev/worker-pool";

/// The pool's workers that stay, each with its containers' images: the pods
/// labelled with their pool, as the keeper's own check of a roll selects
/// them, but those marked for deletion, which are leaving. The namespace
/// holds other pods too: on a platform with agents, the Job
/// `tenir-workers-hook` of the worker-pool pack, which gives the workers
/// their preStop hook. An old worker whose preStop still holds its end is
/// marked for deletion, so it is left out rather than waited for.
pub(super) fn pool_workers(cluster: &Cluster) -> anyhow::Result<Vec<(String, String)>> {
    let pods: Value = serde_json::from_str(&cluster.kubectl(&[
        "-n",
        "tenir-workers",
        "get",
        "pods",
        "-l",
        WORKER_LABEL,
        "-o",
        "json",
    ])?)?;
    Ok(pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| pod["metadata"]["deletionTimestamp"].is_null())
        .map(|pod| {
            let images: Vec<&str> = pod["spec"]["containers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["image"].as_str())
                .collect();
            (
                pod["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                images.join(" "),
            )
        })
        .collect())
}

/// When the install's Job was made: a changed Job is made again.
pub(super) const INSTALL_JOB: &[&str] = &[
    "-n",
    "tenir-install",
    "get",
    "job",
    "agent-substrate-install",
    "-o",
    "jsonpath={.metadata.creationTimestamp}",
];

/// The versions that the record has Agent Substrate and its workers at.
pub(super) fn versions(record: &tenir_record::Snapshot) -> anyhow::Result<[&str; 2]> {
    let of = |name: &str| {
        let found = record.platforms[&lab()].component(name);
        Ok::<_, anyhow::Error>(found.with_context(|| name.to_owned())?.version.as_str())
    };
    Ok([of("agent-substrate")?, of("tenir-workers")?])
}

/// Takes away the Agent Substrate that an earlier scenario left, with upstream's
/// installer, since Tenir takes over no release but the one it pins. The
/// installer runs in the suite's own namespace, where Argo CD prunes nothing,
/// with the image and the settings of the install's Job.
pub(super) async fn take_substrate_away(cluster: &Cluster) -> anyhow::Result<()> {
    let reader = cluster.reader().await?;
    if reader
        .get_in::<Deployment>("ate-system", "ate-api-server")
        .await?
        .is_none()
    {
        return Ok(());
    }
    cluster.kubectl(&[
        "delete",
        "namespace",
        "ax-system",
        "tenir-workers",
        "--ignore-not-found",
        "--timeout=10m",
    ])?;
    let tree = common::substrate_alone()?;
    let install = tree
        .files
        .iter()
        .find(|(p, _)| p.to_string() == "platform/lab/system/agent-substrate/install.yaml")
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .context("the install's Job")?;
    let mut objects: Vec<Value> = serde_saphyr::from_multiple(&install)?;
    objects.retain(|o| ["ConfigMap", "Job"].contains(&o["kind"].as_str().unwrap_or_default()));
    for object in &mut objects {
        object["metadata"]["namespace"] = REMOVER.0.into();
        if object["kind"] == "Job" {
            object["metadata"]["name"] = REMOVER.1.into();
            let pod = &mut object["spec"]["template"]["spec"];
            pod["serviceAccountName"] = REMOVER.1.into();
            pod["containers"][0]["args"] = json!([
                "--no-dev-env",
                "delete",
                "ate-system",
                "--config",
                "/settings/substrate-install.yaml"
            ]);
        }
    }
    objects.insert(
        0,
        json!({ "apiVersion": "v1", "kind": "ServiceAccount",
            "metadata": { "name": REMOVER.1, "namespace": REMOVER.0 } }),
    );
    objects.insert(
        1,
        json!({ "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
            "metadata": { "name": REMOVER.1 },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "cluster-admin" },
            "subjects": [{ "kind": "ServiceAccount", "name": REMOVER.1, "namespace": REMOVER.0 }] }),
    );
    let list = json!({ "apiVersion": "v1", "kind": "List", "items": objects });
    cluster.kubectl_with(
        &["apply", "--server-side", "--force-conflicts", "-f", "-"],
        Some(list.to_string().as_bytes()),
    )?;
    let job = format!("job/{}", REMOVER.1);
    cluster.kubectl(&[
        "-n",
        REMOVER.0,
        "wait",
        "--for=condition=Complete",
        "--timeout=20m",
        &job,
    ])?;
    cluster.kubectl(&["-n", REMOVER.0, "delete", &job])?;
    cluster.kubectl(&["delete", "clusterrolebinding", REMOVER.1])?;
    println!("  the Agent Substrate that was there is gone");
    // They went with the namespace.
    common::put_snapshot_keys(cluster)
}

/// Copies every image the release of `packs` pins into the mirror that
/// `record`'s charter names.
pub(super) fn copy_release(
    packs: &tenir_packs::Index,
    record: &tenir_record::Snapshot,
) -> anyhow::Result<()> {
    let registry = record.charters[&lab()].registry();
    let registry = registry
        .and_then(|registry| registry.mirror())
        .context("the charter's mirror")?;
    crate::images::copy_all(&tenir_packs::mirror::release_copies(packs, registry, false))
}

/// The version of Agent Substrate that `packs` pin, and the digests of the
/// images of its API server and of the worker pool's workers.
pub(super) fn release_of(packs: &tenir_packs::Index) -> anyhow::Result<(String, [String; 2])> {
    let pack = |name: &str| packs.get(name).context("the new packs");
    let substrate = pack("agent-substrate")?;
    let image = |key: &str, pack: &tenir_packs::Pack| -> anyhow::Result<String> {
        let image = pack.images.get(key).context("an image of the pack")?;
        let image = image.to_string();
        let (_, digest) = image.rsplit_once('@').context("an image by digest")?;
        Ok(digest.to_owned())
    };
    Ok((
        substrate.pin.version().to_owned(),
        [
            image("apiServer", substrate)?,
            image("worker", pack("worker-pool")?)?,
        ],
    ))
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    take_substrate_away(cluster).await?;
    for name in PACKS {
        crate::packs::previous(name)?;
    }
    setup.keeper.packs = common::packs()?;
    let older = common::packs()?
        .get("agent-substrate")
        .context("the previous packs")?
        .pin
        .version()
        .to_owned();
    copy_release(&setup.keeper.packs, &setup.head()?)?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;
    setup.check_runs();

    let built = setup.head()?;
    ensure!(
        versions(&built)? == [older.as_str(), older.as_str()],
        "the platform is built at {older}: {:?}",
        versions(&built)?
    );
    println!("  echo is kept on Agent Substrate {older}");

    // The new release is out: the keeper runs with its packs from now on, and
    // its images are in the registry first.
    for name in PACKS {
        crate::packs::forget(name);
    }
    setup.keeper.packs = common::packs()?;
    let (newer, images) = release_of(&setup.keeper.packs)?;
    ensure!(newer != older, "the new release moves Agent Substrate");
    copy_release(&setup.keeper.packs, &built)?;
    println!("  the new release is available: Agent Substrate moves from {older} to {newer}");
    let installed = cluster.kubectl(INSTALL_JOB)?;

    let opened =
        crate::keeper::drive(&setup.keeper, cluster, "avery", Duration::from_secs(5400)).await?;
    moved(
        cluster,
        &setup.head()?,
        &opened,
        &newer,
        &images,
        &installed,
    )?;

    let run = setup.run_once("echo").await?;
    ensure!(
        run["result"]["exitCode"] == 0,
        "echo still runs after the upgrade: {run}"
    );
    println!("  echo still runs: exit 0");
    // Ops approve the build's steps, echo's placement, which brings
    // growth's team, and every step of Agent Substrate's move, each
    // platform-upgrade. Its end, a move within one minor release, is
    // platform-patch, which Tenir merges alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title)
            || title == "Place growth/echo on lab"
            || (title.starts_with("Move agent-substrate ") && !title.ends_with(": done"))
    })
}

/// What Agent Substrate's move to `newer` must leave, once the keeper that
/// opened `opened` is idle, the install's Job having been made at
/// `installed` before it: the steps in upstream's order, the record at
/// `newer` with the upgrade's entry done and its evidence, the install's Job
/// and the new API server, whose image's digest is `images[0]`, after the
/// backup, and every worker on the new image, `images[1]`.
pub(super) fn moved(
    cluster: &Cluster,
    record: &tenir_record::Snapshot,
    opened: &[String],
    newer: &str,
    images: &[String; 2],
    installed: &str,
) -> anyhow::Result<()> {
    let steps: Vec<&str> = opened
        .iter()
        .filter(|t| t.contains("agent-substrate"))
        .filter_map(|t| t.rsplit(": the ").next())
        .filter_map(|t| t.strip_suffix(" step"))
        .collect();
    ensure!(steps == STEPS, "the steps: {opened:#?}");
    println!("  the steps, in upstream's order: {}", steps.join(", "));

    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .context("Agent Substrate")?;
    ensure!(
        versions(record)? == [newer, newer] && substrate.change.is_none(),
        "Agent Substrate and its workers end at {newer}: {substrate:?}"
    );
    let upgrade = record
        .changelog
        .iter()
        .find(|((c, id), _)| c == &lab() && id.as_str().starts_with("upgrade-agent-substrate"))
        .map(|(_, e)| e)
        .context("the upgrade's changelog entry")?;
    ensure!(
        upgrade.outcome == Some(Outcome::Done),
        "the upgrade is done: {:?}",
        upgrade.outcome
    );
    let checks: Vec<&str> = upgrade
        .steps
        .iter()
        .flat_map(|s| s.checks.iter().map(|c| c.name.as_str()))
        .collect();
    for check in [
        "pause-runs",
        "roll-pools",
        "workers-rolled",
        "backup-database",
        "backup-done",
    ] {
        ensure!(
            checks.contains(&check),
            "{check} is in the evidence: {checks:?}"
        );
    }
    // Times as Kubernetes writes them compare as text.
    let backup = cluster.kubectl(&[
        "-n",
        "ate-system",
        "get",
        "pvc",
        "agent-substrate-backup",
        "-o",
        "jsonpath={.metadata.creationTimestamp}",
    ])?;
    println!("  the database's backup stays in ate-system/agent-substrate-backup");
    let again = cluster.kubectl(INSTALL_JOB)?;
    ensure!(
        again != installed && again.trim() > backup.trim(),
        "the install's Job ran again, after the backup step of {backup}: made at {installed}, then at {again}"
    );
    println!("  the install's Job ran again only after the backup: {again}");
    let [server, worker] = images;
    let servers = cluster.kubectl(&[
        "-n",
        "ate-system",
        "get",
        "replicasets",
        "-o",
        "jsonpath={range .items[*]}{.metadata.creationTimestamp} {.spec.template.spec.containers[*].image}{\"\\n\"}{end}",
    ])?;
    let moved: Vec<&str> = servers
        .lines()
        .filter(|l| l.contains(server.as_str()))
        .filter_map(|l| l.split(' ').next())
        .collect();
    ensure!(
        !moved.is_empty() && moved.iter().all(|at| *at > backup.trim()),
        "the new API server came after the backup step of {backup}: {servers}"
    );
    println!("  the API server moved only after the backup: {moved:?}");
    let workers = pool_workers(cluster)?;
    ensure!(
        !workers.is_empty()
            && workers
                .iter()
                .all(|(_, images)| images.contains(worker.as_str())),
        "every worker runs the new image {worker}: {workers:?}"
    );
    println!("  every worker runs the new image");
    Ok(())
}
