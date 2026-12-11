// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! After the build, Tenir leaves the cluster (its namespace and
//! the cluster-wide reader that `tenir install` laid down), and the canary
//! task still passes through AX. Tenir stays out of the request path.

use anyhow::{bail, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::api::rbac::v1::ClusterRole;
use tenir_keeper::checks::platform::Probe;
use tenir_keeper::checks::probe::{Canary, KubeProbe};

use crate::cluster::Cluster;
use crate::keeper::SuiteProbe;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let reader = cluster.reader().await?;
    if reader
        .get_in::<Deployment>("ax-system", "ax-server")
        .await?
        .is_none()
    {
        bail!("AX is not on the cluster: run build-from-empty first");
    }
    cluster.kubectl(&[
        "delete",
        "namespace",
        "tenir-system",
        "--ignore-not-found",
        "--timeout=5m",
    ])?;
    cluster.kubectl(&[
        "delete",
        "clusterrolebinding,clusterrole",
        "tenir-reader",
        "--ignore-not-found",
    ])?;
    ensure!(
        reader.get::<Namespace>("tenir-system").await?.is_none(),
        "tenir-system is still there"
    );
    ensure!(
        reader.get::<ClusterRole>("tenir-reader").await?.is_none(),
        "tenir-reader is still there"
    );
    println!("  Tenir's namespace and cluster-wide reader are gone");
    let probe = SuiteProbe {
        kube: KubeProbe {
            reader: reader.clone(),
            canary: Canary::new(String::new()),
            substrate: None,
        },
        cluster,
        api: crate::substrate::Api::default(),
    };
    match probe.canary().await {
        Ok(Ok(evidence)) => println!("  canary-task: {evidence}"),
        Ok(Err(why)) => bail!("the canary failed without Tenir: {why}"),
        Err(e) => bail!("the cluster could not be asked: {e}"),
    }
    Ok(())
}
