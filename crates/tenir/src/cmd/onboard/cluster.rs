// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The cluster: a context of the person's kubeconfig, which Tenir creates
//! nothing for, and what `tenir preflight` reports through it. Any cluster
//! the person may install on is one: a cloud's, k3s, or kind on a laptop.
//! The cluster is read through a client that can only read. Only the step
//! `preflight` asks the snapshot bucket from the cluster, with a
//! short-lived pod, when this machine cannot reach it: the probes leave it
//! to that step.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use k8s_openapi::api::core::v1::Node;
use kube::api::ListParams;
use serde::Serialize;
use tenir_cluster::Reader;
use tenir_oci::registry::CredentialSource;
use tenir_record::charter::DatabaseVolume;

use super::finding::{Choice, Finding, Probe};
use crate::cmd::bucket::{Bucket, Cluster};
use crate::cmd::preflight::{self, Judged};

const PREFLIGHT_LIMIT: Duration = Duration::from_secs(45);
/// What the bucket's check from the cluster may add: copying Tenir's image
/// into the registry, then the pod's own limit.
const FROM_CLUSTER_LIMIT: Duration = Duration::from_secs(480);

pub struct Inputs<'a> {
    /// The context named with `--context` or kept in the state.
    pub context: Option<&'a str>,
    /// The kubeconfig named with `--kubeconfig` or kept in the state.
    pub kubeconfig: Option<&'a Path>,
    /// The registry the cluster pulls from, for preflight to judge.
    pub registry: Option<&'a str>,
    /// The file of the registry's read credentials, which preflight signs
    /// its pull with.
    pub registry_auth: Option<&'a Path>,
    /// The bucket for snapshots, which preflight asks with its keys.
    pub bucket: Option<&'a Bucket>,
    /// The volume of Agent Substrate's database, which preflight judges.
    pub database_volume: Option<&'a DatabaseVolume>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KubeContext {
    pub name: String,
    pub current: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub contexts: Vec<KubeContext>,
    /// The context onboarding reads the cluster through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preflight: Option<Judged>,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let contexts = kube_contexts(inputs.kubeconfig);
    let (mut findings, mut observed) = judge(inputs, contexts);
    if let Some(context) = observed.context.clone() {
        let credentials = match (inputs.registry_auth, inputs.registry) {
            (Some(path), Some(registry)) => CredentialSource::Registry {
                path: path.to_owned(),
                host: super::credentials::host(registry).to_owned(),
            },
            _ => CredentialSource::None,
        };
        let judged = read_preflight(
            inputs.kubeconfig,
            &context,
            inputs.registry,
            credentials,
            inputs.bucket,
            Cluster::Skip("the step preflight asks it from the cluster".to_owned()),
            inputs.database_volume,
        )
        .await;
        findings.push(preflight_finding(&context, &judged));
        observed.preflight = judged.ok();
    }
    (findings, observed)
}

/// The kubeconfig files read: the one named, or the ones `kubectl` reads.
fn kubeconfig_paths(named: Option<&Path>) -> Vec<PathBuf> {
    if let Some(path) = named {
        return vec![path.to_path_buf()];
    }
    match std::env::var_os("KUBECONFIG") {
        Some(value) => std::env::split_paths(&value).collect(),
        None => std::env::var_os("HOME")
            .map(|home| vec![PathBuf::from(home).join(".kube/config")])
            .unwrap_or_default(),
    }
}

/// The contexts of the kubeconfig; none when there is no kubeconfig.
fn kube_contexts(named: Option<&Path>) -> Result<Vec<KubeContext>, String> {
    let paths = kubeconfig_paths(named);
    if !paths.iter().any(|p| p.is_file()) {
        return match named {
            Some(path) => Err(format!("{} is not there", path.display())),
            None => Ok(Vec::new()),
        };
    }
    let config = match named {
        Some(path) => kube::config::Kubeconfig::read_from(path),
        None => kube::config::Kubeconfig::read(),
    }
    .map_err(|e| e.to_string())?;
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

/// The finding on the context, and what was read. The context to read
/// with preflight is `observed.context`, when the kubeconfig has it.
pub fn judge(
    inputs: &Inputs<'_>,
    contexts: Result<Vec<KubeContext>, String>,
) -> (Vec<Finding>, Observed) {
    let id = "cluster.context";
    let mut observed = Observed::default();
    let contexts = match contexts {
        Ok(contexts) => contexts,
        Err(why) => {
            let finding = Finding::missing(
                id,
                Probe::Cluster,
                format!("The kubeconfig could not be read: {why}."),
                "fix the kubeconfig, or name another with --kubeconfig",
            );
            return (vec![finding], observed);
        }
    };
    observed.contexts.clone_from(&contexts);
    let names: Vec<String> = contexts.iter().map(|c| c.name.clone()).collect();
    let finding = match inputs.context {
        Some(chosen) if names.iter().any(|n| n == chosen) => {
            observed.context = Some(chosen.to_owned());
            Finding::found(
                id,
                Probe::Cluster,
                format!("The cluster is the context {chosen} of your kubeconfig."),
            )
        }
        Some(chosen) => Finding::missing(
            id,
            Probe::Cluster,
            if names.is_empty() {
                format!("The kubeconfig has no context, and none named {chosen}.")
            } else {
                format!(
                    "The kubeconfig has no context {chosen}; it has {}.",
                    names.join(", ")
                )
            },
            "name a context it has with --context, or the kubeconfig that has it with --kubeconfig",
        ),
        None => match contexts.iter().find(|c| c.current).or(contexts.first()) {
            Some(default) => {
                observed.context = Some(default.name.clone());
                Finding::choose(
                    id,
                    Probe::Cluster,
                    format!(
                        "The cluster Tenir is installed on is a context of your kubeconfig; it creates none. Its current one is {}.",
                        default.name
                    ),
                    Choice {
                        flag: "--context",
                        default: default.name.clone(),
                        options: names,
                    },
                )
            }
            None => Finding::missing(
                id,
                Probe::Cluster,
                "The kubeconfig has no context: Tenir installs on a cluster you have, which it creates none of.",
                "get a kubeconfig for your cluster, such as gcloud container clusters get-credentials, or kind create cluster on a laptop, then name its context with --context",
            ),
        },
    };
    (vec![finding], observed)
}

/// The architectures of the cluster's nodes, such as `amd64`, each once.
/// Tenir picks one for the cluster from any node, tainted or not, so each
/// node counts.
pub async fn architectures(
    kubeconfig: Option<&Path>,
    context: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let read = async {
        let reader = reader(kubeconfig, context).await?;
        anyhow::Ok(reader.list::<Node>(&ListParams::default()).await?)
    };
    let nodes = tokio::time::timeout(PREFLIGHT_LIMIT, read)
        .await
        .map_err(|_| anyhow::anyhow!("no answer within {} s", PREFLIGHT_LIMIT.as_secs()))
        .flatten()
        .with_context(|| format!("reading the nodes of {context}"))?;
    Ok(nodes
        .items
        .into_iter()
        .filter_map(|node| Some(node.status?.node_info?.architecture))
        .filter(|architecture| !architecture.is_empty())
        .collect())
}

/// A client of the context that can only read.
async fn reader(kubeconfig: Option<&Path>, context: &str) -> Result<Reader, tenir_cluster::Error> {
    match kubeconfig {
        Some(path) => Reader::from_kubeconfig(path, Some(context)).await,
        None => Reader::from_default_kubeconfig(Some(context)).await,
    }
}

/// What preflight reports on a context, read through a client that can only
/// read: the kubeconfig at `kubeconfig`, or the one `kubectl` would use.
/// The bucket is asked from the cluster as `cluster` says. The room the
/// platform needs counts the worker pool of onboarding's charter.
pub async fn read_preflight(
    kubeconfig: Option<&Path>,
    context: &str,
    registry: Option<&str>,
    credentials: CredentialSource,
    bucket: Option<&Bucket>,
    cluster: Cluster<'_>,
    volume: Option<&DatabaseVolume>,
) -> Result<Judged, String> {
    let limit = match (&cluster, bucket) {
        (Cluster::Ask(_), Some(_)) => PREFLIGHT_LIMIT + FROM_CLUSTER_LIMIT,
        _ => PREFLIGHT_LIMIT,
    };
    let read = async {
        let reader = reader(kubeconfig, context)
            .await
            .map_err(|e| e.to_string())?;
        // A cluster that does not answer is not judged: each requirement
        // would be unknown, and none would be not met.
        reader
            .read_only_client()
            .apiserver_version()
            .await
            .map_err(|e| format!("it does not answer: {e}"))?;
        let observed = preflight::collect(
            &reader,
            registry,
            credentials,
            false,
            bucket.map(|bucket| (bucket, cluster)),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        let pool = super::record::worker_pool();
        let judging = preflight::Judging {
            volume,
            pool: Some(&pool),
        };
        preflight::judge(observed, judging).map_err(|e| format!("{e:#}"))
    };
    match tokio::time::timeout(limit, read).await {
        Ok(judged) => judged,
        Err(_) => Err(format!(
            "{context} did not answer within {} s",
            limit.as_secs()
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

    fn context(name: &str, current: bool) -> KubeContext {
        KubeContext {
            name: name.into(),
            current,
        }
    }

    fn inputs(context: Option<&str>) -> Inputs<'_> {
        Inputs {
            context,
            kubeconfig: None,
            registry: None,
            registry_auth: None,
            bucket: None,
            database_volume: None,
        }
    }

    #[test]
    fn found_when_the_kubeconfig_has_the_context_named() {
        let (findings, observed) = judge(
            &inputs(Some("gke-lab")),
            Ok(vec![context("kind-tenir", true), context("gke-lab", false)]),
        );
        assert_eq!(findings[0].status, Status::Found, "{findings:?}");
        assert_eq!(observed.context.as_deref(), Some("gke-lab"));
    }

    #[test]
    fn missing_when_the_context_named_is_not_there() {
        let (findings, observed) = judge(&inputs(Some("gke-lab")), Ok(vec![context("k3s", true)]));
        assert_eq!(findings[0].status, Status::Missing);
        assert_eq!(findings[0].fix_by, Some(FixBy::Person));
        assert!(findings[0].what.contains("it has k3s"), "{findings:?}");
        assert_eq!(observed.context, None, "nothing to read");
    }

    #[test]
    fn the_current_context_is_the_default_choice() {
        let (findings, observed) = judge(
            &inputs(None),
            Ok(vec![context("minikube", false), context("k3s", true)]),
        );
        assert_eq!(findings[0].status, Status::Choose, "{findings:?}");
        assert_eq!(observed.context.as_deref(), Some("k3s"));
    }

    #[test]
    fn missing_when_the_kubeconfig_has_no_context() {
        let (findings, _) = judge(&inputs(None), Ok(Vec::new()));
        assert_eq!(findings[0].status, Status::Missing);
        assert!(findings[0].blocks());
        let (findings, _) = judge(&inputs(None), Err("no such file".into()));
        assert_eq!(findings[0].status, Status::Missing);
    }

    #[test]
    fn preflight_s_report_in_one_line() {
        let judged = Ok(Judged {
            met: 9,
            not_met: 1,
            unknown: 2,
            not_met_reasons: vec!["kernel: 6.6.12 is below 6.7".into()],
        });
        let finding = preflight_finding("lab", &judged);
        assert_eq!(finding.status, Status::Missing);
        assert!(
            finding.what.contains("First not met: kernel"),
            "{}",
            finding.what
        );
    }
}
