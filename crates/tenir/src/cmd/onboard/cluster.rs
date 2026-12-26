// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The cluster: a context of the person's kubeconfig, which Tenir creates
//! nothing for, and what `tenir preflight` reports through it. Any cluster
//! the person may install on is one: a cloud's, k3s, or kind on a laptop.
//! The cluster is read through a client that can only read: of the
//! Secret named for the snapshot store, its metadata alone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use k8s_openapi::api::core::v1::Node;
use kube::api::ListParams;
use serde::Serialize;
use tenir_cluster::Reader;
use tenir_record::charter::DatabaseVolume;

use tenir_record::charter::SnapshotStorage;

use super::finding::{Choice, Finding, Probe};
use crate::cmd::for_models::{self, Given, Models, Purpose, Settled};
use crate::cmd::preflight::gpus::Said;
use crate::cmd::preflight::{self, Judged};
use crate::cmd::snapshot_storage::shell_word;

const PREFLIGHT_LIMIT: Duration = Duration::from_secs(45);

pub struct Inputs<'a> {
    /// The context named with `--context` or kept in the state.
    pub context: Option<&'a str>,
    /// The kubeconfig named with `--kubeconfig` or kept in the state.
    pub kubeconfig: Option<&'a Path>,
    /// The registry Tenir pushes wrapped images to, and the Secrets named
    /// for it, for preflight to judge.
    pub registry: Option<&'a preflight::RegistryAsk>,
    /// Where snapshots go, in either of the charter's forms, which
    /// preflight judges.
    pub storage: Option<&'a SnapshotStorage>,
    /// The volume of Agent Substrate's database, which preflight judges.
    pub database_volume: Option<&'a DatabaseVolume>,
    /// What the cluster is for; `None` while nobody said it.
    pub purpose: Option<Purpose>,
    /// What the person said of its GPUs, its name in the record, its first
    /// team, and the command that goes on with it.
    pub given: &'a Given,
    /// What the record's charter says of them, once it is written.
    pub written: Option<&'a Models>,
    pub name: &'a str,
    pub team: &'a str,
    pub again: &'a str,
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
    /// How many of its nodes have a GPU, where that is asked: while nobody
    /// said what the cluster is for, in a build that serves models.
    #[serde(skip)]
    pub gpu_nodes: usize,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let contexts = kube_contexts(inputs.kubeconfig);
    let (mut findings, mut observed) = judge(inputs, contexts);
    if inputs.purpose == Some(Purpose::Models) {
        if let Some(context) = observed.context.clone() {
            let (more, judged) = for_models(inputs, &context).await;
            findings.extend(more);
            observed.preflight = judged;
        }
        return (findings, observed);
    }
    if let Some(context) = observed.context.clone() {
        let judged = read_preflight(
            inputs.kubeconfig,
            &context,
            inputs.registry,
            inputs.storage,
            inputs.database_volume,
            inputs.purpose.is_none() && for_models::served(),
        )
        .await;
        let judged = judged.map(|(judged, gpu_nodes)| {
            observed.gpu_nodes = gpu_nodes;
            judged
        });
        if observed.gpu_nodes > 0 {
            findings.push(purpose_finding());
        }
        findings.push(preflight_finding(&context, inputs.kubeconfig, &judged));
        observed.preflight = judged.ok();
    }
    if !observed.preflight.as_ref().is_some_and(|j| j.database_runs) {
        findings.extend(volume_finding(inputs.database_volume));
    }
    (findings, observed)
}

/// The choice of what a cluster with GPU nodes is for.
fn purpose_finding() -> Finding {
    Finding::choose(
        "cluster.for",
        Probe::Cluster,
        "The cluster has GPU nodes, so it can serve models.",
        Choice {
            flag: "--for",
            default: "tasks".to_owned(),
            options: vec!["tasks".to_owned(), "models".to_owned()],
        },
    )
}

/// What a cluster for models has: its GPUs, and what preflight judges.
async fn for_models(inputs: &Inputs<'_>, context: &str) -> (Vec<Finding>, Option<Judged>) {
    let read = async {
        let observed = read_for_models(inputs.kubeconfig, context, inputs.registry).await?;
        let settled = match inputs.written {
            Some(written) => for_models::kept(&observed.collection, written)?,
            None => for_models::settle(&observed.collection, inputs.given)?,
        };
        let models = match &settled {
            Settled::Ready(models) => models.clone(),
            _ => Models::default(),
        };
        let judged = judge_for_models(
            observed,
            &models,
            said(inputs.written.is_some()),
            (inputs.name, inputs.team),
            inputs.kubeconfig,
            context,
        )?;
        Ok((settled, judged))
    };
    match read.await {
        Ok((settled, judged)) => {
            let kubectl = for_models::kubectl(inputs.kubeconfig, context);
            let gpus = gpus_finding(&settled, inputs.again, &kubectl);
            let judged = Ok(judged);
            let preflight = preflight_finding_for_models(context, inputs.kubeconfig, &judged);
            (vec![gpus, preflight], judged.ok())
        }
        Err(why) => {
            let unread = Err(why);
            (
                vec![preflight_finding(context, inputs.kubeconfig, &unread)],
                None,
            )
        }
    }
}

/// Where a person changes what is said of the GPUs: in flags until the
/// record's charter is `written`.
pub fn said(written: bool) -> Said {
    if written {
        Said::InCharter
    } else {
        Said::InFlags
    }
}

/// The finding on the GPUs of a cluster for models.
pub fn gpus_finding(settled: &Settled, again: &str, kubectl: &str) -> Finding {
    let id = "cluster.gpus";
    let waits = settled.waits(again, kubectl);
    let waits = waits.map(|wait| wait.to_string()).unwrap_or_default();
    match settled {
        Settled::Ready(models) => Finding::found(id, Probe::Cluster, models.types().join(" ")),
        // The step preflight asks for these in a terminal, and waits else.
        Settled::NoNode | Settled::Silent(..) => {
            let (what, fix) = waits.split_once(". ").unwrap_or((&waits, ""));
            let mut what = format!("{what}.");
            what[..1].make_ascii_uppercase();
            Finding::made_by_a_step(id, Probe::Cluster, what, fix)
        }
        Settled::Held(_) => {
            Finding::missing(id, Probe::Cluster, "No GPU node takes a model now.", waits)
        }
    }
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
pub(crate) async fn reader(
    kubeconfig: Option<&Path>,
    context: &str,
) -> Result<Reader, tenir_cluster::Error> {
    match kubeconfig {
        Some(path) => Reader::from_kubeconfig(path, Some(context)).await,
        None => Reader::from_default_kubeconfig(Some(context)).await,
    }
}

/// What preflight reports on a context, read through a client that can only
/// read: the kubeconfig at `kubeconfig`, or the one `kubectl` would use.
/// `storage` is judged with the cluster: whether the Secret its plugin
/// reads is there. The room the platform needs counts the worker pool of
/// onboarding's charter.
pub async fn read_preflight(
    kubeconfig: Option<&Path>,
    context: &str,
    registry: Option<&preflight::RegistryAsk>,
    storage: Option<&SnapshotStorage>,
    volume: Option<&DatabaseVolume>,
    gpus: bool,
) -> Result<(Judged, usize), String> {
    in_time(context, async {
        let reader = answering(kubeconfig, context).await?;
        let observed = if gpus {
            preflight::collect_with_gpus(&reader, registry, storage).await
        } else {
            preflight::collect(&reader, registry, storage).await
        }
        .map_err(|e| format!("{e:#}"))?;
        let gpu_nodes = preflight::gpus::found::gpu_nodes(&observed.collection);
        let pool = super::record::worker_pool();
        let judging = preflight::Judging {
            volume,
            pool: Some(&pool),
            needs: Some(&super::record::needs()),
            ..preflight::Judging::default()
        };
        let judged = preflight::judge(observed, judging).map_err(|e| format!("{e:#}"))?;
        Ok((judged, gpu_nodes))
    })
    .await
}

/// The client of a cluster that answers: one that does not is not judged,
/// since each requirement would be unknown, and none would be not met.
async fn answering(kubeconfig: Option<&Path>, context: &str) -> Result<Reader, String> {
    let reader = reader(kubeconfig, context)
        .await
        .map_err(|e| e.to_string())?;
    reader
        .read_only_client()
        .apiserver_version()
        .await
        .map_err(|e| format!("it does not answer: {e}"))?;
    Ok(reader)
}

async fn in_time<T>(
    context: &str,
    read: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match tokio::time::timeout(PREFLIGHT_LIMIT, read).await {
        Ok(read) => read,
        Err(_) => Err(format!(
            "{context} did not answer within {} s",
            PREFLIGHT_LIMIT.as_secs()
        )),
    }
}

/// What preflight reads of a cluster for models, through a client that can
/// only read.
pub async fn read_for_models(
    kubeconfig: Option<&Path>,
    context: &str,
    registry: Option<&preflight::RegistryAsk>,
) -> Result<preflight::Observed, String> {
    in_time(context, async {
        let reader = answering(kubeconfig, context).await?;
        preflight::collect_for_models(&reader, registry)
            .await
            .map_err(|e| format!("{e:#}"))
    })
    .await
}

/// What preflight says of it, by the charter that onboarding writes from
/// `models` for the `team` of `cluster`. No such charter is there yet, so a
/// fix names the flags, and each reason is in words, without the requirement's
/// name, with commands that reach the cluster.
pub fn judge_for_models(
    observed: preflight::Observed,
    models: &Models,
    said: Said,
    (cluster, team): (&str, &str),
    kubeconfig: Option<&Path>,
    context: &str,
) -> Result<Judged, String> {
    let judged = || {
        let charter = models.judged_by(cluster, team)?;
        let needs = preflight::needs_of_models(&charter);
        let pool = preflight::pool_of(&charter, &needs);
        let judging = preflight::judging_models(&charter, &needs, &pool, said);
        preflight::judge(observed, judging)
    };
    let mut judged = judged().map_err(|e: anyhow::Error| format!("{e:#}"))?;
    let kubectl = for_models::kubectl(kubeconfig, context);
    for reason in judged
        .not_met_reasons
        .iter_mut()
        .chain(&mut judged.not_checked_reasons)
    {
        let words = reason.split_once(": ").map_or("", |(_, words)| words);
        *reason = for_models::through(&kubectl, words);
    }
    Ok(judged)
}

/// The choice of the volume of Agent Substrate's database: its size, which
/// no cluster says whether it allows, and the flag that asks for less.
fn volume_finding(volume: Option<&DatabaseVolume>) -> Option<Finding> {
    let id = "cluster.database-volume";
    let size = preflight::database_volume_size(volume).ok()?;
    let what = format!(
        "Agent Substrate's database will ask for a volume of {size}. Tenir cannot know whether the quota on the cluster's disks allows it."
    );
    Some(if volume.is_some_and(|v| v.size.is_some()) {
        Finding::found(id, Probe::Cluster, format!("{what} You chose this size."))
    } else {
        Finding::choose(
            id,
            Probe::Cluster,
            what,
            Choice {
                flag: "--database-volume-size",
                default: size,
                options: Vec::new(),
            },
        )
    })
}

/// The finding on what preflight judged. When it is not met for Secrets
/// found missing, its fix is the commands that make them, then how to learn
/// what else is not met, if anything is.
pub fn preflight_finding(
    context: &str,
    kubeconfig: Option<&Path>,
    judged: &Result<Judged, String>,
) -> Finding {
    let id = "cluster.preflight";
    match judged {
        Err(why) => Finding::unknown(
            id,
            Probe::Cluster,
            format!("tenir preflight could not read {context}: {why}."),
        ),
        // What preflight could not check is no pass.
        Ok(j) if j.not_met == 0 && !j.not_checked.is_empty() => Finding::unknown(
            id,
            Probe::Cluster,
            format!("tenir preflight on {context}: {}.", j.line()),
        )
        .with_fix(format!(
            "{} says how to check each; onboarding goes on without it",
            preflight_command(
                context,
                kubeconfig.map(|path| path.display().to_string()).as_deref()
            )
        )),
        Ok(j) if j.not_met == 0 => Finding::found(
            id,
            Probe::Cluster,
            format!("tenir preflight on {context}: {}.", j.line()),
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
            preflight_fix(context, kubeconfig, j),
        ),
    }
}

/// The same for a cluster for models. `tenir preflight` judges one by a
/// charter, which there is none of yet, so each reason is said here.
pub fn preflight_finding_for_models(
    context: &str,
    kubeconfig: Option<&Path>,
    judged: &Result<Judged, String>,
) -> Finding {
    let mut finding = preflight_finding(context, kubeconfig, judged);
    if let Ok(judged) = judged {
        let mut reasons = Vec::new();
        if judged.not_met + judged.not_checked.len() > 0 {
            finding.what = format!(
                "tenir preflight on {context}: {} met, {} not met, {} that Tenir could not check.",
                judged.met, judged.not_met, judged.unknown
            );
        }
        if judged.not_met > 0 {
            let secrets = Judged {
                not_met: judged.missing_secrets.not_met,
                ..judged.clone()
            };
            let secrets = preflight_fix(context, kubeconfig, &secrets);
            reasons.extend((!secrets.is_empty()).then_some(secrets));
            reasons.extend(judged.not_met_reasons.iter().cloned());
        } else {
            reasons.extend(judged.not_checked_reasons.iter().cloned());
        }
        finding.fix = (!reasons.is_empty()).then(|| reasons.join("\n"));
    }
    finding
}

/// `tenir preflight` on the same cluster, as the person runs it.
pub fn preflight_command(context: &str, kubeconfig: Option<&str>) -> String {
    let kubeconfig = kubeconfig
        .map(|path| format!(" --kubeconfig {}", shell_word(path)))
        .unwrap_or_default();
    format!(
        "tenir preflight{kubeconfig} --context {}",
        shell_word(context)
    )
}

/// What to do when preflight finds a requirement not met: make the Secrets
/// found missing, with the commands that make them, then learn from `tenir
/// preflight` what else is not met, if anything is.
fn preflight_fix(context: &str, kubeconfig: Option<&Path>, judged: &Judged) -> String {
    let missing = &judged.missing_secrets;
    let kubeconfig = kubeconfig.map(|path| path.display().to_string());
    let mut fix = Vec::new();
    if !missing.registry.is_empty() {
        let secrets: Vec<(&str, Option<&Path>)> = missing
            .registry
            .iter()
            .map(|name| (name.as_str(), None))
            .collect();
        fix.push(crate::cmd::registry_secrets::secret_commands(
            &secrets,
            Some(context),
            kubeconfig.as_deref(),
        ));
    }
    if let Some(secret) = &missing.snapshot {
        fix.push(crate::cmd::snapshot_storage::secret_commands(
            secret,
            Some(context),
            kubeconfig.as_deref(),
            None,
        ));
    }
    if judged.not_met > missing.not_met {
        let preflight = preflight_command(context, kubeconfig.as_deref());
        fix.push(if fix.is_empty() {
            format!("{preflight} says what each needs")
        } else {
            format!("{preflight} says what else is not met")
        });
    }
    fix.join("\n")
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

    static NOTHING: Given = Given {
        described: None,
        memory: None,
        memory_of: std::collections::BTreeMap::new(),
    };

    fn inputs(context: Option<&str>) -> Inputs<'_> {
        Inputs {
            context,
            kubeconfig: None,
            registry: None,
            storage: None,
            database_volume: None,
            purpose: None,
            given: &NOTHING,
            written: None,
            name: "tenir",
            team: "growth",
            again: "tenir onboard",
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
            not_checked: vec!["a/b".into(), "c/d".into()],
            not_met_reasons: vec!["kernel: 6.6.12 is below 6.7".into()],
            ..Judged::default()
        });
        let finding = preflight_finding("lab", None, &judged);
        assert_eq!(finding.status, Status::Missing);
        assert!(
            finding.what.contains("First not met: kernel"),
            "{}",
            finding.what
        );
        assert_eq!(
            finding.fix.as_deref(),
            Some("tenir preflight --context lab says what each needs")
        );
    }

    /// Preflight's verdict with Secrets missing, which make `by_secrets`
    /// requirements not met, and `others` not met for something else.
    fn missing_secrets(by_secrets: usize, others: usize) -> Result<Judged, String> {
        Ok(Judged {
            met: 8,
            not_met: by_secrets + others,
            unknown: 2,
            not_met_reasons: vec![
                "ax/registry: the Secrets acme-registry-push, acme-registry-read are not in tenir-system".into(),
            ],
            not_checked: Vec::new(),
            not_checked_reasons: Vec::new(),
            database_runs: false,
            missing_secrets: preflight::MissingSecrets {
                registry: vec!["acme-registry-push".into(), "acme-registry-read".into()],
                snapshot: (by_secrets == 2).then(|| "acme-snapshot-keys".into()),
                not_met: by_secrets,
            },
        })
    }

    /// Secrets found missing, as after tenir onboard down deletes
    /// tenir-system: the fix is the commands that make each, through the
    /// context and the kubeconfig named.
    #[test]
    fn the_fix_makes_the_secrets_found_missing() {
        let kubeconfig = Path::new("/home/me/gke config");
        let finding = preflight_finding("gke", Some(kubeconfig), &missing_secrets(2, 0));
        assert_eq!(finding.status, Status::Missing);
        assert_eq!(finding.fix_by, Some(FixBy::Person));
        let kubectl = "kubectl --kubeconfig '/home/me/gke config' --context gke";
        assert_eq!(
            finding.fix.as_deref(),
            Some(
                format!(
                    "{kubectl} create namespace tenir-system\n\
                     {kubectl} -n tenir-system create secret generic acme-registry-push --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>\n\
                     {kubectl} -n tenir-system create secret generic acme-registry-read --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>\n\
                     {kubectl} create namespace ate-system\n\
                     {kubectl} -n ate-system create secret generic acme-snapshot-keys --from-env-file=<your file>"
                )
                .as_str()
            )
        );
    }

    /// Secrets missing, and something else not met: the commands, then
    /// where to learn the rest.
    #[test]
    fn the_fix_says_where_to_learn_what_else_is_not_met() {
        let finding = preflight_finding("gke", None, &missing_secrets(1, 1));
        let fix = finding.fix.expect("a fix");
        let lines: Vec<&str> = fix.lines().collect();
        assert_eq!(lines.len(), 4, "{fix}");
        assert_eq!(
            lines[0],
            "kubectl --context gke create namespace tenir-system"
        );
        assert_eq!(
            lines[3],
            "tenir preflight --context gke says what else is not met"
        );
    }
}
