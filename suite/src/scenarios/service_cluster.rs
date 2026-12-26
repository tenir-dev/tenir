// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The cluster and the sample that the scenarios of services stand on, with
//! nothing of Tenir's: it takes part in none of this, and services need not be
//! turned on. When a scenario of services fails, this one says whether the
//! ground under it holds.
//!
//! On the cluster of `suite/cluster/services-up.sh`, it checks that:
//!
//! - there are three nodes, and no metrics API;
//! - the shop's image goes from this machine into the registry, and each node
//!   gets it from there, by both of the registry's names;
//! - the shop runs under the rules for a restricted namespace, and a copy on
//!   each node answers `/healthz` and names itself;
//! - a cart calls the checkout by its name;
//! - with `suite/cluster/metrics-server.sh`, the metrics API has the copies'
//!   numbers.
//!
//! What it saw is kept under `<work>/service-cluster`, whether it passes or
//! not.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};

use super::model::watch::Trace;
use super::model::{APPLY, minutes};
use super::task;
use crate::cluster::{Cluster, wait_until};
use crate::images;

const NAMESPACE: &str = "service-cluster";
const VERSION: &str = "1.0";
const NODES: usize = 3;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "service-cluster")?;
    let outcome = checks(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.part("what is kept of the run");
    trace.collect(cluster);
    trace.times();
    outcome
}

async fn checks(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    trace.part("the cluster");
    let nodes = items(cluster, &["get", "nodes"])?;
    for node in &nodes {
        trace.say(format!(
            "NODE: {} runs Kubernetes {}",
            node["metadata"]["name"], node["status"]["nodeInfo"]["kubeletVersion"]
        ));
    }
    ensure!(
        nodes.len() == NODES,
        "the cluster has {} nodes, not {NODES}: make it with suite/cluster/services-up.sh",
        nodes.len()
    );
    ensure!(
        cluster.kubectl(&["get", "--raw", METRICS]).is_err(),
        "the cluster has a metrics API before anybody asked for one"
    );

    trace.part("the shop's image");
    let here = task::shop(VERSION)?;
    // The name by which a charter of the suite names the registry.
    let there = here.replacen(&images::registry(), &images::cluster_registry()?, 1);
    trace.say(format!(
        "PUSHED: {here}, which the nodes know as {there} too"
    ));

    trace.part("the shop on every node");
    let objects = json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": [
            {
                "apiVersion": "v1",
                "kind": "Namespace",
                "metadata": {
                    "name": NAMESPACE,
                    "labels": { "pod-security.kubernetes.io/enforce": "restricted" }
                }
            },
            deployment("checkout", &there, json!([])),
            service("checkout"),
            deployment("cart", &here, json!([
                { "name": "ROLE", "value": "cart" },
                { "name": "CHECKOUT", "value": "http://checkout" }
            ])),
            service("cart"),
        ]
    });
    cluster.kubectl_with(&APPLY, Some(objects.to_string().as_bytes()))?;
    for name in ["checkout", "cart"] {
        cluster.kubectl(&[
            "-n",
            NAMESPACE,
            "rollout",
            "status",
            &format!("deployment/{name}"),
            "--timeout=3m",
        ])?;
        let pods = items(
            cluster,
            &["-n", NAMESPACE, "get", "pods", "-l", &format!("app={name}")],
        )?;
        let on: BTreeSet<&str> = pods
            .iter()
            .filter_map(|pod| pod["spec"]["nodeName"].as_str())
            .collect();
        ensure!(on.len() == NODES, "{name} runs on {on:?} alone");
        for pod in &pods {
            let pod = pod["metadata"]["name"].as_str().context("a pod's name")?;
            let healthy = asked(cluster, &format!("pods/{pod}:8080"), "/healthz")?;
            ensure!(healthy.trim() == "ok", "{pod} answers {healthy:?}");
        }
        trace.say(format!("ANSWERED: each copy of {name}, on {on:?}"));
    }

    trace.part("the cart calls the checkout");
    let answer: Value = serde_json::from_str(&asked(cluster, "services/cart:80", "/order")?)?;
    trace.say(format!("ANSWERED: {answer}"));
    ensure!(
        answer["version"] == VERSION
            && answer["copy"]
                .as_str()
                .is_some_and(|copy| copy.starts_with("checkout-")),
        "no copy of the checkout, version {VERSION}, answered the cart"
    );

    trace.part("a metrics server, once it is asked for");
    let script = task::root().join("suite/cluster/metrics-server.sh");
    task::run(&script.display().to_string(), &[])?;
    let path = format!("{METRICS}/namespaces/{NAMESPACE}/pods");
    let measured = wait_until("the copies' numbers", minutes(2), async || {
        let list: Value = serde_json::from_str(&cluster.kubectl(&["get", "--raw", &path])?)?;
        let count = list["items"].as_array().map_or(0, Vec::len);
        Ok(if count == 2 * NODES {
            Ok(count)
        } else {
            Err(format!("{count} of {} copies", 2 * NODES))
        })
    })
    .await?;
    trace.say(format!("MEASURED: {measured} copies"));
    Ok(())
}

const METRICS: &str = "/apis/metrics.k8s.io/v1beta1";

/// What kubectl's `get` lists.
fn items(cluster: &Cluster, get: &[&str]) -> anyhow::Result<Vec<Value>> {
    let list: Value = serde_json::from_str(&cluster.kubectl(&[get, &["-o", "json"]].concat())?)?;
    Ok(list["items"].as_array().cloned().unwrap_or_default())
}

/// What a pod or a Service of the namespace answers, by way of the API server.
fn asked(cluster: &Cluster, whom: &str, path: &str) -> anyhow::Result<String> {
    let path = format!("/api/v1/namespaces/{NAMESPACE}/{whom}/proxy{path}");
    cluster.kubectl_within(&["get", "--raw", &path], Duration::from_secs(20))
}

/// A copy on each node, as a restricted namespace admits it.
fn deployment(name: &str, image: &str, env: Value) -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": name, "namespace": NAMESPACE },
        "spec": {
            "replicas": NODES,
            // A copy on each node leaves no room for one more.
            "strategy": { "rollingUpdate": { "maxSurge": 0, "maxUnavailable": 1 } },
            "selector": { "matchLabels": { "app": name } },
            "template": {
                "metadata": { "labels": { "app": name } },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "seccompProfile": { "type": "RuntimeDefault" }
                    },
                    "affinity": { "podAntiAffinity": {
                        "requiredDuringSchedulingIgnoredDuringExecution": [{
                            "topologyKey": "kubernetes.io/hostname",
                            "labelSelector": { "matchLabels": { "app": name } }
                        }]
                    } },
                    "containers": [{
                        "name": "shop",
                        "image": image,
                        "env": env,
                        "ports": [{ "containerPort": 8080 }],
                        "readinessProbe": {
                            "httpGet": { "path": "/healthz", "port": 8080 },
                            "periodSeconds": 2
                        },
                        "resources": {
                            "requests": { "cpu": "20m", "memory": "32Mi" },
                            "limits": { "memory": "64Mi" }
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "capabilities": { "drop": ["ALL"] }
                        }
                    }]
                }
            }
        }
    })
}

fn service(name: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": name, "namespace": NAMESPACE },
        "spec": {
            "selector": { "app": name },
            "ports": [{ "port": 80, "targetPort": 8080 }]
        }
    })
}
