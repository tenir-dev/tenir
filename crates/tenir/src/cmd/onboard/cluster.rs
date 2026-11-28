// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The cluster: the kube contexts, the kind clusters Docker runs, and, for
//! the cluster onboarding drives when it is there, what `tenir preflight`
//! reports. The cluster is read through a client that can only read.

use std::time::Duration;

use serde::Serialize;
use tenir_cluster::Reader;
use tenir_oci::registry::CredentialSource;

use super::docker::{self, Container};
use super::finding::{Choice, Finding, Probe};
use crate::cmd::preflight::{self, Judged};

const PREFLIGHT_LIMIT: Duration = Duration::from_secs(45);

pub struct Inputs<'a> {
    pub cluster: &'a str,
    /// Whether the cluster's name was chosen, with `--cluster` or in the state.
    pub chosen: bool,
    pub docker_context: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KubeContext {
    pub name: String,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KindCluster {
    pub name: String,
    pub nodes: Vec<String>,
    pub running: bool,
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub contexts: Vec<KubeContext>,
    /// Kind's clusters, or `None` when Docker could not list them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind_clusters: Option<Vec<KindCluster>>,
    /// The context of the cluster onboarding drives.
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preflight: Option<Judged>,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let contexts = kube_contexts();
    let containers = docker::containers(inputs.docker_context).await;
    let (mut findings, mut observed, read) = judge(inputs, contexts, containers);
    if read {
        let judged = read_preflight(None, &observed.context).await;
        findings.push(preflight_finding(&observed.context, &judged));
        observed.preflight = judged.ok();
    }
    (findings, observed)
}

/// The contexts of the kubeconfig `kubectl` would use; none when there is none.
fn kube_contexts() -> Result<Vec<KubeContext>, String> {
    let paths = match std::env::var_os("KUBECONFIG") {
        Some(value) => std::env::split_paths(&value).collect::<Vec<_>>(),
        None => std::env::var_os("HOME")
            .map(|home| vec![std::path::PathBuf::from(home).join(".kube/config")])
            .unwrap_or_default(),
    };
    if !paths.iter().any(|p| p.is_file()) {
        return Ok(Vec::new());
    }
    let config = kube::config::Kubeconfig::read().map_err(|e| e.to_string())?;
    let current = config.current_context.clone();
    Ok(config
        .contexts
        .into_iter()
        .map(|c| KubeContext {
            current: current.as_deref() == Some(c.name.as_str()),
            name: c.name,
        })
        .collect())
}

/// The kind clusters among the containers, by name.
fn kind_clusters(containers: &[Container]) -> Vec<KindCluster> {
    let mut clusters: Vec<KindCluster> = Vec::new();
    for node in containers {
        let Some(name) = &node.kind_cluster else {
            continue;
        };
        match clusters.iter_mut().find(|c| c.name == *name) {
            Some(cluster) => {
                cluster.nodes.push(node.name.clone());
                cluster.running &= node.running;
                for network in &node.networks {
                    if !cluster.networks.contains(network) {
                        cluster.networks.push(network.clone());
                    }
                }
            }
            None => clusters.push(KindCluster {
                name: name.clone(),
                nodes: vec![node.name.clone()],
                running: node.running,
                networks: node.networks.clone(),
            }),
        }
    }
    clusters
}

/// The finding on the kind cluster, what was read, and whether the cluster
/// answers so that preflight should read it.
pub fn judge(
    inputs: &Inputs<'_>,
    contexts: Result<Vec<KubeContext>, String>,
    containers: Result<Vec<Container>, String>,
) -> (Vec<Finding>, Observed, bool) {
    let name = inputs.cluster;
    let id = "cluster.kind";
    let context = format!("kind-{name}");
    let mut observed = Observed {
        context: context.clone(),
        ..Observed::default()
    };
    let contexts = match contexts {
        Ok(contexts) => contexts,
        Err(why) => {
            return (
                vec![
                    Finding::unknown(
                        id,
                        Probe::Cluster,
                        format!("The kubeconfig could not be read: {why}."),
                    )
                    .with_fix("fix or move the kubeconfig that KUBECONFIG or ~/.kube/config names"),
                ],
                observed,
                false,
            );
        }
    };
    observed.contexts.clone_from(&contexts);
    let has_context = contexts.iter().any(|c| c.name == context);
    let others: Vec<&str> = contexts
        .iter()
        .map(|c| c.name.as_str())
        .filter(|c| *c != context)
        .collect();
    let among = if others.is_empty() {
        String::new()
    } else {
        format!(" The kubeconfig's other contexts: {}.", others.join(", "))
    };
    let clusters = match containers {
        Ok(containers) => kind_clusters(&containers),
        Err(why) => {
            // Docker is the machine probe's to report; read the context alone.
            let finding = Finding::unknown(
                id,
                Probe::Cluster,
                format!("Kind's clusters could not be listed: {why}."),
            );
            return (vec![finding], observed, has_context);
        }
    };
    observed.kind_clusters = Some(clusters.clone());
    let finding = match clusters.iter().find(|c| c.name == name) {
        Some(cluster) if !cluster.running => Finding::missing(
            id,
            Probe::Cluster,
            format!("The kind cluster {name} is there and stopped."),
            format!("docker start {}", cluster.nodes.join(" ")),
        ),
        Some(_) if !has_context => Finding::missing(
            id,
            Probe::Cluster,
            format!("The kind cluster {name} runs, and the kubeconfig has no context {context}."),
            format!("kind export kubeconfig --name {name}, with the kind that made it"),
        ),
        Some(_) => {
            let finding = Finding::found(
                id,
                Probe::Cluster,
                format!("The kind cluster {name} runs, and its context is {context}.{among}"),
            );
            return (vec![finding], observed, true);
        }
        None => {
            let elsewhere: Vec<&str> = clusters.iter().map(|c| c.name.as_str()).collect();
            if !inputs.chosen && !elsewhere.is_empty() {
                let mut options = vec![name.to_owned()];
                options.extend(elsewhere.iter().map(|c| (*c).to_owned()));
                Finding::choose(
                    id,
                    Probe::Cluster,
                    format!(
                        "No kind cluster {name} yet: the step kind-cluster makes it. Kind clusters here already: {}.{among}",
                        elsewhere.join(", ")
                    ),
                    Choice {
                        flag: "--cluster",
                        default: name.to_owned(),
                        options,
                    },
                )
            } else {
                let stale = if has_context {
                    format!(" The kubeconfig names {context}, which nothing answers for.")
                } else {
                    String::new()
                };
                Finding::made_by_a_step(
                    id,
                    Probe::Cluster,
                    format!("No kind cluster {name} yet.{stale}{among}"),
                    "the step kind-cluster creates it, with its registry",
                )
            }
        }
    };
    (vec![finding], observed, false)
}

/// What preflight reports on a context, read through a client that can only
/// read: the kubeconfig at `kubeconfig`, or the one `kubectl` would use.
pub async fn read_preflight(
    kubeconfig: Option<&std::path::Path>,
    context: &str,
) -> Result<Judged, String> {
    let read = async {
        let reader = match kubeconfig {
            Some(path) => Reader::from_kubeconfig(path, Some(context)).await,
            None => Reader::from_default_kubeconfig(Some(context)).await,
        }
        .map_err(|e| e.to_string())?;
        let observed = preflight::collect(&reader, None, CredentialSource::None, false)
            .await
            .map_err(|e| format!("{e:#}"))?;
        preflight::judge(observed).map_err(|e| format!("{e:#}"))
    };
    match tokio::time::timeout(PREFLIGHT_LIMIT, read).await {
        Ok(judged) => judged,
        Err(_) => Err(format!(
            "{context} did not answer within {} s",
            PREFLIGHT_LIMIT.as_secs()
        )),
    }
}

pub fn preflight_finding(context: &str, judged: &Result<Judged, String>) -> Finding {
    let id = "cluster.preflight";
    match judged {
        Err(why) => Finding::unknown(
            id,
            Probe::Cluster,
            format!("tenir preflight could not read {context}: {why}."),
        ),
        Ok(j) if j.not_met == 0 => Finding::found(
            id,
            Probe::Cluster,
            format!(
                "tenir preflight on {context}: {} met, 0 not met, {} unknown.",
                j.met, j.unknown
            ),
        ),
        Ok(j) => Finding::missing(
            id,
            Probe::Cluster,
            format!(
                "tenir preflight on {context}: {} met, {} not met, {} unknown. First not met: {}",
                j.met,
                j.not_met,
                j.unknown,
                j.not_met_reasons.first().map_or("", String::as_str)
            ),
            format!("tenir preflight --context {context} says what each needs"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{FixBy, Status};

    fn node(cluster: &str, running: bool) -> Container {
        Container {
            name: format!("{cluster}-control-plane"),
            image: "kindest/node:v1.37.0".into(),
            running,
            networks: vec!["kind".into()],
            ports: vec![],
            kind_cluster: Some(cluster.into()),
            onboard_cluster: None,
        }
    }

    fn context(name: &str) -> KubeContext {
        KubeContext {
            name: name.into(),
            current: false,
        }
    }

    fn inputs(chosen: bool) -> Inputs<'static> {
        Inputs {
            cluster: "tenir",
            chosen,
            docker_context: None,
        }
    }

    #[test]
    fn found_when_the_cluster_runs() {
        let (findings, observed, read) = judge(
            &inputs(true),
            Ok(vec![context("kind-tenir"), context("gke_prod")]),
            Ok(vec![node("tenir", true)]),
        );
        assert!(read, "preflight reads it");
        assert_eq!(findings[0].status, Status::Found);
        assert_eq!(
            findings[0].what,
            "The kind cluster tenir runs, and its context is kind-tenir. The kubeconfig's other contexts: gke_prod."
        );
        assert_eq!(
            observed.kind_clusters.expect("listed")[0].nodes,
            ["tenir-control-plane"]
        );
    }

    #[test]
    fn missing_when_stopped_with_the_start() {
        let (findings, _, read) = judge(
            &inputs(true),
            Ok(vec![context("kind-tenir")]),
            Ok(vec![node("tenir", false)]),
        );
        assert!(!read);
        assert_eq!(findings[0].status, Status::Missing);
        assert!(findings[0].blocks());
        assert_eq!(
            findings[0].fix.as_deref(),
            Some("docker start tenir-control-plane")
        );
    }

    #[test]
    fn missing_made_by_a_step_when_there_is_none() {
        let (findings, _, read) = judge(&inputs(false), Ok(vec![]), Ok(vec![]));
        assert!(!read);
        assert_eq!(findings[0].status, Status::Missing);
        assert_eq!(findings[0].fix_by, Some(FixBy::Onboard));
        assert!(!findings[0].blocks());
    }

    #[test]
    fn choose_when_other_kind_clusters_are_here() {
        let (findings, _, _) = judge(
            &inputs(false),
            Ok(vec![context("kind-lab")]),
            Ok(vec![node("lab", true)]),
        );
        assert_eq!(findings[0].status, Status::Choose);
        let choice = findings[0].choice.as_ref().expect("choice");
        assert_eq!(choice.flag, "--cluster");
        assert_eq!(choice.default, "tenir");
        assert_eq!(choice.options, ["tenir", "lab"]);
        // Once the name is chosen, there is nothing to choose.
        let (findings, _, _) = judge(
            &inputs(true),
            Ok(vec![context("kind-lab")]),
            Ok(vec![node("lab", true)]),
        );
        assert_eq!(findings[0].status, Status::Missing);
    }

    #[test]
    fn preflight_s_report_in_one_line() {
        let judged = Ok(Judged {
            met: 9,
            not_met: 1,
            unknown: 1,
            not_met_reasons: vec!["agent-substrate/kubernetes: 1.35 is older than 1.36".into()],
        });
        let finding = preflight_finding("kind-tenir", &judged);
        assert_eq!(finding.status, Status::Missing);
        assert!(
            finding
                .what
                .ends_with("First not met: agent-substrate/kubernetes: 1.35 is older than 1.36")
        );
        let finding = preflight_finding("kind-tenir", &Err("refused".into()));
        assert_eq!(finding.status, Status::Unknown);
    }
}
