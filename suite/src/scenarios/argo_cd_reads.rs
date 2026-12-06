// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Argo CD, as the argo-cd pack installs it, reads the record from the
//! suite's Git server: it applies the revision the suite pushed, and refuses
//! a cluster-wide object under `apps/`.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, ensure};
use k8s_openapi::api::rbac::v1::ClusterRole;
use kube::api::ApiResource;
use kube::core::GroupVersionKind;
use tempfile::TempDir;
use tenir_cluster::gitops::argo::ArgoCd as Engine;
use tenir_cluster::gitops::{AppRef, GitOpsEngine};
use tenir_githost::Files;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};

use super::common;
use crate::cluster::{Cluster, wait_until};
use crate::images;
use crate::record::{IN_CLUSTER_URL, Record};

const CHARTER: &str = include_str!("../../../fixtures/records/build/charter/lab.yaml");

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let packs = Index::builtin().map_err(|e| anyhow::anyhow!("the packs: {e:?}"))?;
    let lab = Name::new("lab")?;
    let argo = packs.get("argo-cd").context("the argo-cd pack")?;
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {}\ncomponents:\n  - name: argo-cd\n    pack: argo-cd\n    version: {}\n    parameters:\n      recordRepository: {IN_CLUSTER_URL}\n    reason: The suite's cluster has no GitOps engine.\n",
        env!("CARGO_PKG_VERSION"),
        argo.pin.version()
    );
    let mut files: Files = BTreeMap::from([
        (
            "charter/lab.yaml".to_owned(),
            Some(CHARTER.as_bytes().to_vec()),
        ),
        (
            "platform/lab/platform.yaml".to_owned(),
            Some(platform.into_bytes()),
        ),
    ]);
    let sources: BTreeMap<String, Vec<u8>> = files
        .iter()
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let (record, errors) = Snapshot::from_files(sources);
    ensure!(errors.is_empty(), "the suite's record: {errors:?}");
    let registry = record.charters[&lab]
        .registry()
        .and_then(|registry| registry.mirror().cloned())
        .context("the suite's charter names the kind registry")?;
    images::copy(&packs, &record.platforms[&lab], &registry)?;
    let tree = render(&record, &lab, &packs, &ArgoCd).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    for (path, bytes) in &tree.files {
        files.insert(path.to_string(), Some(bytes.clone()));
    }
    let record = Record::create(&files)?;
    let revision = record.publish(cluster)?;
    println!("  published {revision}");

    // Argo CD's bootstrap, as `tenir install` applies it on a cluster without one.
    let out = TempDir::new()?;
    let file = |name: &str| -> anyhow::Result<std::path::PathBuf> {
        let path = out.path().join(name);
        let key = format!("platform/lab/system/argo-cd/{name}");
        std::fs::write(&path, files[&key].as_ref().context(key.clone())?)?;
        Ok(path)
    };
    cluster.apply(&file("namespace.yaml")?)?;
    cluster.apply(&file("install.yaml")?)?;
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
    cluster.apply(&file("projects.yaml")?)?;
    cluster.apply(&file("applications.yaml")?)?;

    let reader = cluster.reader().await?;
    // The keeper's engine reads as the keeper; the suite's checks as admin.
    // Nothing before this scenario has to have installed Tenir, so its
    // account and what it may read come first, as `tenir install` makes them.
    common::install_keeper_account(cluster, &common::inputs()?.keeper_image)?;
    println!("  the keeper's account, as tenir install makes it");
    let keeper_reader = cluster.keeper_reader().await?;
    let engine = Engine::new(&keeper_reader);
    let system = AppRef {
        namespace: "argocd".into(),
        name: "tenir-system".into(),
    };
    let applied = wait_until(
        "tenir-system synced and healthy at the published revision",
        Duration::from_secs(600),
        || async {
            let applied = engine.applied(&system, &revision).await;
            Ok(match applied {
                Ok(a) if a.synced && a.healthy => Ok(a),
                Ok(a) => Err(format!("{a:?}")),
                Err(e) => Err(e.to_string()),
            })
        },
    )
    .await?;
    println!("  tenir-system: {applied:?}");

    // A cluster-wide object under apps/: the tenir-apps project allows none.
    let refused = "tenir-suite-refused";
    let role = format!(
        "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nmetadata:\n  name: {refused}\nrules: []\n"
    );
    record.commit(
        &BTreeMap::from([(
            "platform/lab/apps/refused.yaml".to_owned(),
            Some(role.into_bytes()),
        )]),
        "A cluster-wide object under apps/",
    )?;
    let revision = record.publish(cluster)?;
    println!("  published {revision}");
    let applications = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("argoproj.io", "v1alpha1", "Application"),
        "applications",
    );
    let message = wait_until(
        "tenir-apps refuses the ClusterRole",
        Duration::from_secs(300),
        || async {
            let app = reader
                .get_dynamic(&applications, Some("argocd"), "tenir-apps")
                .await?
                .context("the tenir-apps application")?;
            let status = app.data["status"].to_string();
            Ok(if status.contains("not permitted in project") {
                let found = status
                    .split('"')
                    .find(|s| s.contains("not permitted in project"))
                    .unwrap_or_default()
                    .to_owned();
                Ok(found)
            } else {
                Err(status.chars().take(300).collect())
            })
        },
    )
    .await?;
    println!("  tenir-apps: {message}");
    ensure!(
        reader.get::<ClusterRole>(refused).await?.is_none(),
        "the ClusterRole {refused} exists"
    );
    let applied = wait_until(
        "tenir-system synced at the new revision",
        Duration::from_secs(300),
        || async {
            Ok(match engine.applied(&system, &revision).await {
                Ok(a) if a.synced => Ok(a),
                Ok(a) => Err(format!("{a:?}")),
                Err(e) => Err(e.to_string()),
            })
        },
    )
    .await?;
    println!("  tenir-system: {applied:?}");
    Ok(())
}
