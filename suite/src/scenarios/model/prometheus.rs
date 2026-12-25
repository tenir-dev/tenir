// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether Prometheus reads what serves a model, and holds the numbers that
//! Tenir judges the model by.

use std::sync::{Mutex, PoisonError};

use anyhow::{bail, ensure};
use serde_json::Value;

use super::watch::Trace;
use super::{Served, glance, minutes};
use crate::cluster::{Cluster, PortForward, wait_until};

/// Where Prometheus answers.
const NAMESPACE: &str = "tenir-prometheus";
const SERVICE: &str = "svc/prometheus";
const PORT: u16 = 9090;
/// The one pod of its StatefulSet.
const POD: &str = "prometheus-0";

/// What the routers count for each class: its first tokens, and its times
/// from one token to the next.
const OF_ROUTERS: [&str; 2] = [
    "llm_d_epp_request_ttft_seconds_count",
    "llm_d_epp_request_streaming_tpot_seconds_count",
];
/// A count of the servers', which know no class, and one of the door's, by
/// the version that answered.
const OF_SERVERS: &str = "vllm:request_generation_tokens_count";
const OF_DOOR: &str = "envoy_cluster_upstream_rq_xx";

/// The way to Prometheus for a keeper that runs outside the cluster: a
/// port-forward, begun with the first question and kept for the next ones.
pub struct FromOutside {
    cluster: Cluster,
    forward: Mutex<Option<PortForward>>,
}

impl FromOutside {
    pub fn to(cluster: &Cluster) -> Self {
        Self {
            cluster: Cluster {
                work: cluster.work.clone(),
                kubeconfig: cluster.kubeconfig.clone(),
                context: cluster.context.clone(),
            },
            forward: Mutex::default(),
        }
    }

    /// Where the Prometheus answers here that the keeper asks at `address`,
    /// which has to be the address of Tenir's own in the cluster.
    pub fn address(&self, address: &str) -> anyhow::Result<String> {
        ensure!(
            address == in_the_cluster(),
            "the keeper asks Prometheus at {address}, and it answers at {}",
            in_the_cluster()
        );
        let mut forward = self.forward.lock().unwrap_or_else(PoisonError::into_inner);
        if forward.is_none() {
            *forward = Some(self.cluster.port_forward(NAMESPACE, SERVICE, PORT)?);
        }
        let port = forward.as_ref().map_or(0, |forward| forward.port);
        Ok(format!("http://127.0.0.1:{port}"))
    }
}

/// Takes the pod of Prometheus away, and keeps the next one from starting: the
/// cluster's one node takes no new pod until [`give_back`]. Argo CD would undo
/// anything that is changed in Prometheus itself. What it counted is in its
/// volume, and every other pod stays.
pub fn take_away(cluster: &Cluster) -> anyhow::Result<()> {
    cluster.kubectl(&["cordon", &one_node(cluster)?])?;
    let within = ["-n", NAMESPACE, "delete", "pod", POD];
    cluster.kubectl(&[&within[..], &["--wait=true", "--timeout=2m"]].concat())?;
    Ok(())
}

/// Lets the node take pods again, and with them that of Prometheus.
pub fn give_back(cluster: &Cluster) -> anyhow::Result<()> {
    cluster.kubectl(&["uncordon", &one_node(cluster)?])?;
    Ok(())
}

/// The cluster's one node. On another, a new pod would start.
fn one_node(cluster: &Cluster) -> anyhow::Result<String> {
    let nodes = cluster.kubectl(&["get", "nodes", "-o", "name"])?;
    let nodes: Vec<&str> = nodes.split_whitespace().collect();
    let [node] = nodes[..] else {
        bail!("the cluster has the nodes {nodes:?}, and is to have one");
    };
    Ok(node.trim_start_matches("node/").to_owned())
}

fn in_the_cluster() -> String {
    let service = SERVICE.trim_start_matches("svc/");
    format!("http://{service}.{NAMESPACE}.svc:{PORT}")
}

/// Targets that the record says are there: the job, the version unless the
/// job is the door's, and how many.
type Wanted<'a> = (&'a str, Option<&'a str>, usize);

/// Checks that Prometheus reads each of the door's pods, a router for each
/// version and a server for each copy, with every target up, and that it
/// holds the numbers of [`OF_ROUTERS`] for each class, of [`OF_SERVERS`] and
/// of [`OF_DOOR`]. Which version a call went to is the door's choice, so any
/// of the versions will do for a number.
pub async fn holds(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    doors: usize,
) -> anyhow::Result<()> {
    let mut wanted: Vec<Wanted<'_>> = vec![("tenir-door", None, doors)];
    for version in &served.versions {
        wanted.push(("tenir-routers", Some(&version.name), 1));
        wanted.push(("tenir-servers", Some(&version.name), version.copies));
    }
    let ask = async |path: &str, kept: &str| -> anyhow::Result<Value> {
        let (status, answer) = glance(cluster, NAMESPACE, SERVICE, PORT, path).await?;
        // A colon may not be in the name of a file that the workflow keeps.
        let kept = kept.replace(':', "-");
        trace.seen(&format!("prometheus/{kept}.json"), &answer);
        ensure!(status == 200, "Prometheus answered HTTP {status}: {answer}");
        Ok(serde_json::from_str(&answer)?)
    };
    let look = async || -> anyhow::Result<Vec<String>> {
        let targets = ask("/api/v1/targets?state=active", "targets").await?;
        let mut wrong = down(&targets, &wanted);
        let series = async |name: &str| ask(&format!("/api/v1/query?query={name}"), name).await;
        for name in OF_ROUTERS {
            let series = series(name).await?;
            for (class, priority) in served.priorities() {
                let priority = priority.to_string();
                if !served.versions.iter().any(|version| {
                    has(
                        &series,
                        &[("version", &version.name), ("priority", &priority)],
                    )
                }) {
                    wrong.push(format!("no {name} for {class}, priority {priority}"));
                }
            }
        }
        let servers = series(OF_SERVERS).await?;
        if !served
            .versions
            .iter()
            .any(|version| has(&servers, &[("version", &version.name)]))
        {
            wrong.push(format!("no {OF_SERVERS}"));
        }
        let door = series(OF_DOOR).await?;
        if !served
            .versions
            .iter()
            .any(|version| has(&door, &[("envoy_cluster_name", &version.at_the_door)]))
        {
            wrong.push(format!("no {OF_DOOR}"));
        }
        Ok(wrong)
    };
    wait_until(
        "Prometheus holds the model's numbers",
        minutes(5),
        || async {
            Ok(match look().await {
                Ok(wrong) if wrong.is_empty() => Ok(()),
                Ok(wrong) => Err(wrong.join("; ")),
                Err(e) => Err(format!("{e:#}")),
            })
        },
    )
    .await?;
    let targets: usize = wanted.iter().map(|(_, _, count)| count).sum();
    trace.say(format!(
        "CHECKED: Prometheus reads the door, the router of each version and the server of each copy, {targets} targets that are all up, and holds for each class {}, and besides {OF_SERVERS} and {OF_DOOR}",
        OF_ROUTERS.join(" and ")
    ));
    Ok(())
}

/// The targets that Prometheus cannot read, whatever their job, and those
/// that are missing.
fn down(targets: &Value, wanted: &[Wanted<'_>]) -> Vec<String> {
    let active: Vec<&Value> = targets["data"]["activeTargets"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let mut wrong: Vec<String> = active
        .iter()
        .filter(|target| target["health"] != "up")
        .map(|target| {
            format!(
                "{} at {} is {}: {}",
                target["labels"]["job"], target["scrapeUrl"], target["health"], target["lastError"]
            )
        })
        .collect();
    for (job, version, count) in wanted {
        let found = active
            .iter()
            .map(|target| &target["labels"])
            .filter(|labels| {
                labels["job"] == *job && version.is_none_or(|version| labels["version"] == version)
            })
            .count();
        if found < *count {
            let of = version.map_or(String::new(), |version| format!(" for {version}"));
            wrong.push(format!("{job} has {found} targets of {count}{of}"));
        }
    }
    wrong
}

/// Whether one of the series has these labels and counted anything.
fn has(series: &Value, labels: &[(&str, &str)]) -> bool {
    series["data"]["result"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|one| {
            labels
                .iter()
                .all(|(label, value)| one["metric"][*label] == *value)
                && one["value"][1]
                    .as_str()
                    .and_then(|n| n.parse::<f64>().ok())
                    .is_some_and(|n| n > 0.0)
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_target_that_the_record_asks_for_is_up() {
        let target = |job: &str, version: &str, health: &str| {
            json!({
                "labels": { "job": job, "version": version }, "health": health,
                "scrapeUrl": "http://10.0.0.1/metrics", "lastError": "timed out",
            })
        };
        let of = |targets: Vec<Value>| json!({ "data": { "activeTargets": targets } });
        let wanted = [
            ("tenir-routers", Some("m-1"), 1),
            ("tenir-servers", Some("m-1"), 2),
        ];
        let (router, server) = (
            target("tenir-routers", "m-1", "up"),
            target("tenir-servers", "m-1", "up"),
        );
        let whole = of(vec![router.clone(), server.clone(), server.clone()]);
        assert!(down(&whole, &wanted).is_empty());
        // Another version's server does not make up for one that is missing.
        let part = of(vec![router, server, target("tenir-servers", "m-2", "down")]);
        assert_eq!(
            down(&part, &wanted),
            [
                "\"tenir-servers\" at \"http://10.0.0.1/metrics\" is \"down\": \"timed out\"",
                "tenir-servers has 1 targets of 2 for m-1"
            ]
        );
        assert_eq!(down(&Value::Null, &wanted).len(), 2);
    }

    #[test]
    fn a_number_is_there_when_its_series_counted_something() {
        let one = |version: &str, priority: &str, count: &str| {
            json!({
                "metric": { "version": version, "priority": priority },
                "value": [1.0, count],
            })
        };
        let series = json!({ "data": { "result": [
            one("m-1", "100", "3"), one("m-1", "90", "0"), one("m-2", "-10", "1"),
        ] } });
        let holds = |version: &str, priority: &str| {
            has(&series, &[("version", version), ("priority", priority)])
        };
        assert!(holds("m-1", "100"));
        assert!(!holds("m-1", "90"));
        assert!(!holds("m-1", "-10"));
        assert!(holds("m-2", "-10"));
    }
}
