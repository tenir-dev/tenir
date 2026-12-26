// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard down`: takes Tenir off the person's cluster, through the
//! context it was installed through, and says what was removed, what stays,
//! whether that is whole, and what to do next. It removes what `tenir
//! install --uninstall` lists and nothing else: the platform Tenir built,
//! the registry and the record stay.
//!
//! Before it removes anything it reads the cluster and the record. A failed
//! build's undo, a build or an upgrade under way: only Tenir can finish
//! them, so it says so first, with `--yes` too. A healthy cluster gets a
//! short answer, and only a troubled one a longer one.
//!
//! The steps whose result lived on the cluster are undone, so that a run
//! again installs Tenir again.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::batch::v1::CronJob;
use k8s_openapi::api::core::v1::{Namespace, Secret};
use kube::Api;
use kube::api::ListParams;
use tenir_cluster::Reader;
use tenir_record::platform::{Phase, Platform, SETTINGS_ENTRY};

use super::approve::{self, Kind};
use super::install::Key;
use super::plan::{self, StepId};
use super::state::State;
use super::{Options, install, print, registry_secrets, resolve, run, waits};
use crate::cmd::for_models::Purpose;
use crate::cmd::install::{POD_CERTIFICATES, Part, RECORD_SECRET, UNINSTALLING};
use crate::cmd::known::Clusters;
use crate::cmd::registry_secrets as registry;
use crate::cmd::snapshot_storage::shell_word;

/// How long the cluster and the record each have to answer before `down`
/// goes on without what they would have said.
const READ: Duration = Duration::from_secs(30);
/// How long Kubernetes has to delete Tenir's namespace before `down` says
/// that it is still at it.
const GONE: Duration = Duration::from_secs(120);
/// How long the step `install` waits for a namespace on its way out.
const LEAVING: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(2);
/// The keeper's Deployment.
const KEEPER: &str = "tenir-keeper";
/// The Secret of the keeper's GitHub App, which `tenir install` makes.
const APP_SECRET: &str = "tenir-github-app";
/// How the namespaces of the teams' runs begin.
const RUNS: &str = "tenir-runs-";
/// How the namespaces of the teams' models begin.
const MODELS: &str = "tenir-models-";
/// How the namespaces of the teams' services begin.
const SERVICES: &str = "tenir-services-";
/// How many of the workloads not ready are named.
const NAMED: usize = 4;

/// What is on the cluster beside Tenir.
#[derive(Debug, Default)]
struct Standing {
    /// Whether the keeper's Deployment is there.
    keeper: bool,
    /// Tenir's namespace is there, and Kubernetes is deleting it.
    leaving: bool,
    /// The parts of the platform there, in the order they are named.
    parts: Vec<&'static str>,
    /// The workloads of theirs that are not ready.
    not_ready: Vec<NotReady>,
    /// The scheduled tasks, and how many of them are paused.
    tasks: usize,
    paused: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NotReady {
    part: &'static str,
    /// `StatefulSet postgres in ate-system, 0 of 1 pods ready`.
    what: String,
    namespace: String,
}

/// What the record says is under way.
#[derive(Debug, Default, PartialEq, Eq)]
struct Recorded {
    /// The pull request that undoes the failed first build.
    undo: Option<(u64, String)>,
    /// The first build is under way.
    building: bool,
    /// The other changes under way, such as `The upgrade of ax to v2`.
    changes: Vec<String>,
    /// One of them paused the scheduled tasks.
    paused: bool,
    /// The agents that answer callers, and the ones still being tried.
    serving: Vec<String>,
    trying: Vec<String>,
}

/// What `down` knows when it speaks.
struct Facts<'a> {
    cluster: &'a str,
    /// The command that onboards this cluster again.
    again: String,
    context: &'a str,
    /// `kubectl` with the kubeconfig and the context.
    kubectl: String,
    /// Tenir's namespace.
    namespace: String,
    /// The Secrets in it that Tenir did not make: the registry's, which the
    /// charter names, and any other, such as Slack's.
    registry: Vec<String>,
    others: Vec<String>,
    /// What is not on the cluster, and stays: the registry, where one was named
    /// or tasks need one, and the record.
    kept: Vec<&'static str>,
    standing: Result<Standing, String>,
    record: Result<Recorded, String>,
    /// Whose the Secret is that Argo CD reads the record with, and the
    /// namespace it is in.
    key: Result<Key, String>,
    argo_cd: String,
}

/// Exits with 2 when it waits on the person's word.
pub async fn down(options: &Options) -> anyhow::Result<ExitCode> {
    let resolved = resolve(options)?;
    if options.cluster.is_none() && resolved.others.len() > 1 {
        // What comes off is named, never picked.
        anyhow::bail!(
            "nothing was removed: this machine has onboarded {}, so say which one Tenir comes off: tenir onboard down --cluster <name>",
            all(&resolved.others)
        );
    }
    let cluster = resolved.cluster.clone();
    let Some(mut state) = resolved.state.clone() else {
        print(&format!(
            "Nothing was removed: nothing of {cluster} is being onboarded on this machine. If Tenir is on {cluster} all the same, tenir install --cluster {cluster} --uninstall prints the commands that remove it.\n"
        ));
        return Ok(ExitCode::SUCCESS);
    };
    let Some(context) = state.chosen.context.clone() else {
        print(&format!(
            "Nothing was removed: onboarding has not reached {cluster} yet.\n"
        ));
        return Ok(ExitCode::SUCCESS);
    };
    let kubeconfig = state.chosen.kubeconfig.clone();
    let namespace = registry::namespace();
    // An install that stopped part way left something too: it began once the
    // person agreed to it.
    let installed =
        state.is_done(StepId::Install) || state.keeper.is_some() || state.agreed.cluster.is_some();
    let mut facts = Facts {
        cluster: &cluster,
        again: super::again(&resolved),
        context: &context,
        kubectl: kubectl(kubeconfig.as_deref(), &context),
        namespace,
        registry: registry_secrets(&state).unwrap_or_default(),
        kept: match state.chosen.registry {
            None if state.chosen.purpose == Some(Purpose::Models) => vec!["the record"],
            _ => vec!["the registry", "the record"],
        },
        others: Vec::new(),
        standing: Err(String::new()),
        record: Ok(Recorded::default()),
        key: Ok(Key::Missing),
        argo_cd: crate::cmd::install::namespace(&crate::cmd::packs()?, "argo-cd"),
    };
    let url = state
        .record
        .as_ref()
        .map(|r| install::record_url(&options.github, &r.repository))
        .unwrap_or_default();
    if !installed {
        (facts.standing, facts.key) = tokio::join!(
            look(kubeconfig.as_deref(), &context, &facts.namespace),
            whose_key(kubeconfig.as_deref(), &context, &url),
        );
        print(&facts.not_installed());
        return Ok(ExitCode::SUCCESS);
    }
    let (standing, record, secrets, key) = tokio::join!(
        look(kubeconfig.as_deref(), &context, &facts.namespace),
        under_way(&state, &options.api, &cluster),
        secrets(kubeconfig.as_deref(), &context, &facts.namespace),
        whose_key(kubeconfig.as_deref(), &context, &url),
    );
    facts.key = key;
    facts.standing = standing;
    facts.record = record;
    if let Some(there) = secrets {
        let named = std::mem::take(&mut facts.registry);
        (facts.registry, facts.others) = there.into_iter().partition(|s| named.contains(s));
    }

    let first = facts.first();
    if !first.is_empty() {
        print(&first);
    }
    let question = facts.question();
    if !options.yes {
        let interactive = !options.json && std::io::IsTerminal::is_terminal(&std::io::stdin());
        if !interactive {
            print(&format!(
                "{question}\nNothing was removed yet: run {} down --yes once you agree.\n",
                super::again(&resolved)
            ));
            return Ok(waits());
        }
        if !run::ask(&question)? {
            print("Nothing was removed.\n");
            return Ok(waits());
        }
    }
    let (client, server) = crate::cmd::apply::client(kubeconfig.as_deref(), &context).await?;
    print(&format!(
        "Removing Tenir from {server}, through the context {context}.\n"
    ));
    let (gone, key) = install::remove(&client, &url).await?;
    facts.key = Ok(key);
    if !is_gone(&client, &facts.namespace, Duration::ZERO).await? {
        print(&format!(
            "Waiting for Kubernetes to delete the namespace {}.\n",
            facts.namespace
        ));
    }
    let left = !is_gone(&client, &facts.namespace, GONE).await?;

    state.agreed.cluster = None;
    // What lived in the cluster goes with Tenir: Tenir installed, the
    // keeper's Service that the context named, and the sample task kept
    // there. The images stay in the person's registry, and are found again.
    // What the record shows stays done: the declaration, and the build and
    // the placement it holds.
    state.images = None;
    state.keeper = None;
    state.taken_off = Some(jiff::Timestamp::now());
    for step in [
        StepId::Images,
        StepId::Install,
        StepId::Context,
        StepId::Kept,
    ] {
        state.undo(step);
    }
    // The context first: stopped in between, `down` run again still finds
    // the cluster as one to take Tenir off. Another cluster's context keeps
    // its keeper.
    let held = crate::cmd::login::held()?;
    let clusters = Clusters::read()?;
    if clusters.is_current(&cluster)
        && let Some(mut context) = crate::cmd::login::context()?
        && context.keeper.is_some()
    {
        context.cluster = Some(cluster.clone());
        context.keeper = None;
        crate::cmd::login::save_context(&context)?;
    }
    drop(held);
    resolved.store.save(&state)?;
    // What stays, as it is now: the person may have taken their time to
    // answer.
    facts.standing = look(kubeconfig.as_deref(), &context, &facts.namespace).await;
    print(&facts.account(&gone, left));
    print(&goes_to(&cluster, &clusters));
    Ok(ExitCode::SUCCESS)
}

/// Where a command goes that names no cluster, once Tenir is off `cluster`,
/// when this machine knows another.
fn goes_to(cluster: &str, clusters: &Clusters) -> String {
    let others: Vec<&str> = clusters
        .all()
        .filter_map(|k| k.cluster.as_deref())
        .filter(|name| *name != cluster)
        .collect();
    match (clusters.current(), others.as_slice()) {
        (_, []) => String::new(),
        (Some(current), _) if current.cluster.as_deref() != Some(cluster) => format!(
            "A command that names no cluster still goes to {}.\n",
            current.words()
        ),
        (_, [one]) => format!(
            "A command that names no cluster still goes to {cluster}, where no keeper answers now. To send it to {one}: tenir use {one}\n"
        ),
        (_, several) => format!(
            "A command that names no cluster still goes to {cluster}, where no keeper answers now. To send it to another: tenir use <name>, with {}\n",
            several.join(" or ")
        ),
    }
}

/// Why the step `install` waits for Tenir's namespace that Kubernetes is
/// still deleting, as right after `down`; `None` once it is gone, or when
/// it is there to stay.
pub async fn leaving(
    kubeconfig: Option<&Path>,
    context: &str,
    cluster: &str,
    say: &(dyn Fn(&str) + Sync),
) -> anyhow::Result<Option<String>> {
    let (client, _) = crate::cmd::apply::client(kubeconfig, context).await?;
    let namespace = registry::namespace();
    if !is_leaving(&client, &namespace).await? {
        return Ok(None);
    }
    say(&format!(
        "waiting for Kubernetes to delete the namespace {namespace} of the Tenir that was there before"
    ));
    if is_gone(&client, &namespace, LEAVING).await? {
        return Ok(None);
    }
    Ok(Some(format!(
        "Kubernetes is still deleting the namespace {namespace} on {cluster}, and Tenir installs once it is gone: {} get namespace {namespace} -o yaml says what holds it",
        kubectl(kubeconfig, context)
    )))
}

async fn is_leaving(client: &kube::Client, namespace: &str) -> anyhow::Result<bool> {
    let found = Api::<Namespace>::all(client.clone())
        .get_opt(namespace)
        .await
        .with_context(|| format!("reading the namespace {namespace}"))?;
    Ok(found.is_some_and(|n| n.metadata.deletion_timestamp.is_some()))
}

/// Whether the namespace is gone within `wait`.
async fn is_gone(client: &kube::Client, namespace: &str, wait: Duration) -> anyhow::Result<bool> {
    let started = Instant::now();
    let namespaces = Api::<Namespace>::all(client.clone());
    loop {
        let found = namespaces
            .get_opt(namespace)
            .await
            .with_context(|| format!("reading the namespace {namespace}"))?;
        if found.is_none() {
            return Ok(true);
        }
        if started.elapsed() >= wait {
            return Ok(false);
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// `kubectl` through the kubeconfig and the context, for a command that the
/// person copies.
fn kubectl(kubeconfig: Option<&Path>, context: &str) -> String {
    let kubeconfig = kubeconfig
        .map(|p| format!(" --kubeconfig {}", shell_word(&p.display().to_string())))
        .unwrap_or_default();
    format!("kubectl{kubeconfig} --context {}", shell_word(context))
}

/// Within [`READ`], or why not.
async fn in_time<T>(read: impl Future<Output = anyhow::Result<T>>) -> Result<T, String> {
    match tokio::time::timeout(READ, read).await {
        Ok(read) => read.map_err(|e| format!("{e:#}")),
        Err(_) => Err(format!("no answer within {} s", READ.as_secs())),
    }
}

/// The names of the Secrets in Tenir's namespace that Tenir did not make,
/// from their metadata alone; `None` when they could not be read.
async fn secrets(kubeconfig: Option<&Path>, context: &str, namespace: &str) -> Option<Vec<String>> {
    in_time(async {
        let reader = super::cluster::reader(kubeconfig, context).await?;
        let found = Api::<Secret>::namespaced(reader.read_only_client(), namespace)
            .list_metadata(&ListParams::default())
            .await?;
        Ok(found
            .items
            .into_iter()
            .filter(|s| {
                !s.metadata.labels.as_ref().is_some_and(|l| {
                    l.get("app.kubernetes.io/managed-by")
                        .is_some_and(|m| m == "tenir")
                })
            })
            .filter_map(|s| s.metadata.name)
            .filter(|name| name != APP_SECRET)
            .collect())
    })
    .await
    .ok()
}

/// Whose the Secret is that Argo CD reads the record with.
async fn whose_key(kubeconfig: Option<&Path>, context: &str, url: &str) -> Result<Key, String> {
    in_time(async {
        let reader = super::cluster::reader(kubeconfig, context).await?;
        install::key(&reader.read_only_client(), url).await
    })
    .await
}

/// Reads what is on the cluster, through a client that can only read.
async fn look(
    kubeconfig: Option<&Path>,
    context: &str,
    namespace: &str,
) -> Result<Standing, String> {
    in_time(async {
        let reader = super::cluster::reader(kubeconfig, context).await?;
        Ok(standing(&reader, namespace).await?)
    })
    .await
}

async fn standing(reader: &Reader, namespace: &str) -> Result<Standing, tenir_cluster::Error> {
    let all = ListParams::default();
    let (tenir, deployments, stateful, daemons, tasks) = tokio::try_join!(
        reader.get::<Namespace>(namespace),
        reader.list::<Deployment>(&all),
        reader.list::<StatefulSet>(&all),
        reader.list::<DaemonSet>(&all),
        reader.list::<CronJob>(&all),
    )?;
    let count = |n: Option<i32>| n.unwrap_or_default();
    let workloads = deployments
        .items
        .into_iter()
        .map(|d| {
            let wanted = d.spec.and_then(|s| s.replicas).unwrap_or(1);
            let ready = count(d.status.and_then(|s| s.ready_replicas));
            ("Deployment", d.metadata, wanted, ready)
        })
        .chain(stateful.items.into_iter().map(|s| {
            let wanted = s.spec.and_then(|s| s.replicas).unwrap_or(1);
            let ready = count(s.status.and_then(|s| s.ready_replicas));
            ("StatefulSet", s.metadata, wanted, ready)
        }))
        .chain(daemons.items.into_iter().map(|d| {
            let (wanted, ready) = d
                .status
                .map(|s| (s.desired_number_scheduled, s.number_ready))
                .unwrap_or_default();
            ("DaemonSet", d.metadata, wanted, ready)
        }));
    let mut standing = Standing {
        leaving: tenir.is_some_and(|n| n.metadata.deletion_timestamp.is_some()),
        ..Standing::default()
    };
    let mut there = BTreeSet::new();
    for (kind, metadata, wanted, ready) in workloads {
        let tenirs = tenir_cluster::for_models::tenirs(&metadata);
        let (Some(within), Some(name)) = (metadata.namespace, metadata.name) else {
            continue;
        };
        if within == namespace && name == KEEPER {
            standing.keeper = true;
        }
        let Some(part) = part(&within) else {
            continue;
        };
        // Each of these is often the cluster's own, in the same namespace.
        if [KEDA, KSERVE, CERT_MANAGER].contains(&part) && !tenirs {
            continue;
        }
        there.insert(part);
        if ready < wanted {
            standing.not_ready.push(NotReady {
                part,
                what: format!("{kind} {name} in {within}, {ready} of {wanted} pods ready"),
                namespace: within,
            });
        }
    }
    standing.parts = PARTS.into_iter().filter(|p| there.contains(p)).collect();
    for task in tasks.items {
        if task.metadata.namespace.is_some_and(|n| n.starts_with(RUNS)) {
            standing.tasks += 1;
            if task.spec.suspend.unwrap_or_default() {
                standing.paused += 1;
            }
        }
    }
    Ok(standing)
}

const ARGO_CD: &str = "Argo CD";
const KSERVE: &str = "KServe";
const CERT_MANAGER: &str = "cert-manager";
const THE_SERVICES: &str = "the services";
const KEDA: &str = "KEDA";
/// The parts of the platform, in the order they are named.
const PARTS: [&str; 13] = [
    "Agent Substrate",
    "AX",
    "the workers",
    "the door",
    "the session drivers",
    KSERVE,
    "the models",
    "the models' door",
    "Prometheus",
    KEDA,
    CERT_MANAGER,
    THE_SERVICES,
    ARGO_CD,
];

/// The part of the platform that runs in a namespace, by the packs' own
/// names for them.
fn part(namespace: &str) -> Option<&'static str> {
    Some(match namespace {
        "ate-system" | POD_CERTIFICATES => PARTS[0],
        "ax-system" => PARTS[1],
        "tenir-workers" => PARTS[2],
        "tenir-door" => PARTS[3],
        "kserve" => KSERVE,
        "tenir-models" => PARTS[7],
        "tenir-prometheus" => PARTS[8],
        "keda" => KEDA,
        "cert-manager" => CERT_MANAGER,
        "argocd" => ARGO_CD,
        _ if namespace.starts_with(RUNS) => PARTS[4],
        _ if namespace.starts_with(MODELS) => PARTS[6],
        _ if namespace.starts_with(SERVICES) => THE_SERVICES,
        _ => return None,
    })
}

/// What the record says is under way, read as the person.
async fn under_way(state: &State, api: &str, cluster: &str) -> Result<Recorded, String> {
    in_time(async {
        let team = state.chosen.team.as_deref().unwrap_or(plan::DEFAULT_TEAM);
        let ctx = approve::Ctx::of(state, api, cluster, team, None).await?;
        let (pulls, platform) = tokio::try_join!(ctx.record.open(), ctx.record.platform())?;
        let undo = pulls
            .iter()
            .find(|p| approve::kind(p, &ctx.bot, cluster, team) == Some(Kind::Undo))
            .map(|p| (p.number, p.url.clone()));
        Ok(recorded(platform.as_ref(), undo))
    })
    .await
}

fn recorded(platform: Option<&Platform>, undo: Option<(u64, String)>) -> Recorded {
    let Some(platform) = platform else {
        return Recorded {
            undo,
            ..Recorded::default()
        };
    };
    let building = platform.build.is_some();
    let changes = platform
        .components
        .iter()
        .filter(|_| !building)
        .filter_map(|c| Some((c, c.change.as_ref()?)))
        .map(|(component, change)| {
            let name = &component.name;
            if change.entry.as_str().starts_with(SETTINGS_ENTRY) {
                return format!("A change of {name}'s settings");
            }
            match (change.phase, &change.target) {
                (Phase::Upgrade, Some(target)) => format!("The upgrade of {name} to {target}"),
                (Phase::Upgrade, None) => format!("The upgrade of {name}"),
                (Phase::Install, _) => format!("The install of {name}"),
                (Phase::Remove, _) => format!("The removal of {name}"),
            }
        })
        .collect();
    let named = |trying: bool| {
        platform
            .agents
            .iter()
            .filter(|a| (a.trying || a.trial.is_some()) == trying)
            .map(|a| a.workload.to_string())
            .collect()
    };
    Recorded {
        undo,
        building,
        changes,
        paused: platform.paused(),
        serving: named(false),
        trying: named(true),
    }
}

/// `a`, `a and b`, or `a, b and c`.
fn all<S: AsRef<str>>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [one] => one.as_ref().to_owned(),
        [first @ .., last] => {
            let first: Vec<&str> = first.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", first.join(", "), last.as_ref())
        }
    }
}

/// `one` for a single thing, `more` otherwise.
fn plural<'a>(count: usize, one: &'a str, more: &'a str) -> &'a str {
    if count == 1 { one } else { more }
}

impl Facts<'_> {
    fn secrets(&self) -> Vec<&str> {
        self.registry
            .iter()
            .chain(&self.others)
            .map(String::as_str)
            .collect()
    }

    /// The parts of the platform that are there, without Argo CD, which can
    /// be there on its own.
    fn platform(&self) -> Vec<&'static str> {
        let parts = self.standing.as_ref().map(|s| s.parts.as_slice());
        parts
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|p| *p != ARGO_CD)
            .collect()
    }

    /// What the person should know before they answer: what only Tenir can
    /// finish or mend. Empty when nothing is wrong.
    fn first(&self) -> String {
        let again = &self.again;
        let mut lines = Vec::new();
        match &self.record {
            Err(why) => lines.push(format!(
                "The record could not be read, so whether a build or an upgrade is under way is not known: {why}."
            )),
            Ok(record) => {
                if let Some((number, url)) = &record.undo {
                    lines.push(format!(
                        "The platform's first build failed, and #{number}, which undoes it, has not merged: {url}. Without Tenir nothing undoes it, and what was built stays, half installed. To have it undone first: run {again}, approve #{number}, and come back once it has merged."
                    ));
                } else if record.building {
                    lines.push(format!("The platform's first build is under way. Without Tenir it stops where it is: nothing finishes it, checks it or undoes it. To have it finished first: run {again}, and come back once the build is done."));
                }
                for change in &record.changes {
                    lines.push(format!(
                        "{change} is under way. Without Tenir it stops where it is: nothing finishes it, checks it or undoes it. To have it finished first, come back once tenir status{} no longer shows it.",
                        crate::cmd::known::flag_for(Some(self.cluster))
                    ));
                }
                if record.paused {
                    lines.push("The scheduled tasks are paused for it, and stay paused until Tenir is back.".to_owned());
                }
                if !record.trying.is_empty() {
                    let one = record.trying.len();
                    lines.push(format!(
                        "{} {} still being tried, and {} nobody until Tenir is back.",
                        all(&record.trying),
                        plural(one, "is", "are"),
                        plural(one, "serves", "serve"),
                    ));
                }
                let half_built = record.undo.is_some() || record.building;
                if let Ok(standing) = &self.standing
                    && !standing.not_ready.is_empty()
                    && !half_built
                {
                    lines.push(format!(
                        "{} Once Tenir is gone, nothing repairs it.",
                        not_ready(&standing.not_ready)
                    ));
                }
            }
        }
        if lines.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = lines.iter().map(|l| format!("- {l}\n")).collect();
        format!(
            "Before you take Tenir off {}:\n{}",
            self.cluster,
            lines.concat()
        )
    }

    fn question(&self) -> String {
        let secrets = self.secrets();
        let with = if secrets.is_empty() {
            String::new()
        } else {
            format!(
                " and the {} you made there, {}",
                plural(secrets.len(), "Secret", "Secrets"),
                all(&secrets)
            )
        };
        let key = match self.key {
            Ok(Key::Ours) => format!(
                " So does the Secret {RECORD_SECRET} in {}, with the key of Tenir's GitHub App.",
                self.argo_cd
            ),
            Err(_) => format!(
                " So does the Secret {RECORD_SECRET} in {}, if it is there for this record.",
                self.argo_cd
            ),
            Ok(Key::Another | Key::Missing) => String::new(),
        };
        format!(
            "Remove Tenir from {}, through the context {}? The keeper goes, with its namespace {}{with}.{key} {} stay.",
            self.cluster,
            self.context,
            self.namespace,
            self.with_kept(&["What it built"])
        )
    }

    /// What was removed, what stays and whether it is whole, and what to do
    /// next.
    fn account(&self, gone: &[Part], left: bool) -> String {
        let mut text = if left {
            format!(
                "Tenir no longer runs on {}, but Kubernetes is still deleting its namespace {}.\n",
                self.cluster, self.namespace
            )
        } else {
            format!("Tenir is off {}.\n", self.cluster)
        };
        let mut removed = Vec::new();
        if gone.contains(&Part::Keeper) && !left {
            let secrets = if self.secrets().is_empty() {
                ""
            } else {
                " and the Secrets in it"
            };
            removed.push(format!(
                "the keeper, with its namespace {}{secrets}",
                self.namespace
            ));
        }
        if gone.contains(&Part::Rights) {
            removed.push("its rights on the cluster".to_owned());
        }
        if gone.contains(&Part::Applications) {
            removed.push("Argo CD's applications and projects of the record".to_owned());
        }
        if gone.contains(&Part::Key) {
            removed.push(format!(
                "the Secret {RECORD_SECRET} in {}, with the key of Tenir's GitHub App",
                self.argo_cd
            ));
        }
        text.push_str(&if removed.is_empty() && !left {
            "Removed: nothing, since none of it was there.\n".to_owned()
        } else {
            format!("Removed: {}.\n", removed.join("; "))
        });
        text.push_str(&format!("Stays: {}\n", self.stays()));
        if self.key == Ok(Key::Another) {
            text.push_str(&format!(
                "The Secret {RECORD_SECRET} in {} stays too: it is not for this record.\n",
                self.argo_cd
            ));
        }
        text.push_str(&format!("Next: {}\n", self.next(left)));
        text
    }

    fn with_kept(&self, what: &[&str]) -> String {
        let kept = self.kept.iter().copied();
        all(&what.iter().copied().chain(kept).collect::<Vec<_>>())
    }

    fn stays(&self) -> String {
        let standing = match &self.standing {
            Ok(standing) => standing,
            Err(why) => {
                return format!(
                    "{}. Whether what it built is ready could not be read: {why}.",
                    self.with_kept(&["what Tenir built"])
                );
            }
        };
        let platform = self.platform();
        if platform.is_empty() {
            return format!(
                "{}. Nothing of the platform is on {}.",
                self.with_kept(&standing.parts),
                self.cluster
            );
        }
        let ready = standing.not_ready.is_empty();
        let mut text = format!(
            "{}{}. {} too.",
            all(&standing.parts),
            if ready { ", all ready" } else { "" },
            match self.kept.as_slice() {
                [_] => "The record stays",
                _ => "The registry and the record stay",
            }
        );
        if !ready {
            text.push(' ');
            text.push_str(&not_ready(&standing.not_ready));
        }
        text.push_str(&self.work(standing));
        text
    }

    /// What goes on running without Tenir: the scheduled tasks and the
    /// agents.
    fn work(&self, standing: &Standing) -> String {
        let running = standing.tasks - standing.paused;
        let mut work = Vec::new();
        if running > 0 {
            work.push(format!(
                "{running} scheduled {}",
                plural(running, "task", "tasks")
            ));
        }
        let serving = self.record.as_ref().map(|r| r.serving.as_slice());
        let serving = serving.unwrap_or_default();
        if !serving.is_empty() {
            work.push(format!(
                "the {} {}",
                plural(serving.len(), "agent", "agents"),
                all(serving)
            ));
        }
        let mut text = String::new();
        if !work.is_empty() {
            let one = running + serving.len();
            // Argo CD runs nothing of theirs.
            let sound = standing.not_ready.iter().all(|n| n.part == ARGO_CD);
            text.push_str(&format!(
                " {} {}.",
                capital(&all(&work)),
                if sound {
                    plural(one, "goes on as before", "go on as before")
                } else {
                    plural(
                        one,
                        "stays, but may fail until that is ready",
                        "stay, but may fail until that is ready",
                    )
                }
            ));
        }
        if standing.paused > 0 {
            text.push_str(&format!(
                " {} scheduled {} paused, and {} so.",
                standing.paused,
                plural(standing.paused, "task is", "tasks are"),
                plural(standing.paused, "stays", "stay"),
            ));
        }
        text
    }

    /// The one thing to do next, then the way to an empty cluster.
    fn next(&self, left: bool) -> String {
        let again = &self.again;
        let record = self.record.as_ref().ok();
        let troubled = self
            .standing
            .as_ref()
            .ok()
            .and_then(|s| s.not_ready.first());
        let mut text = if left {
            format!(
                "wait until it is gone; {} get namespace {} -o yaml says what holds it. Then {again} puts Tenir back.",
                self.kubectl, self.namespace
            )
        } else if let Some((number, _)) = record.and_then(|r| r.undo.as_ref()) {
            format!(
                "run {again}. It puts Tenir back, and asks you to approve #{number}, which undoes the failed build."
            )
        } else if record.is_some_and(|r| r.building) {
            format!("run {again}. It puts Tenir back, which goes on with the build.")
        } else if record.is_some_and(|r| !r.changes.is_empty()) {
            format!("run {again}. It puts Tenir back, which goes on with what was under way.")
        } else if let Some(first) = troubled {
            format!(
                "{} -n {} get pods shows what is wrong. {again} puts Tenir back.",
                self.kubectl, first.namespace
            )
        } else {
            format!("nothing needs doing. {again} puts Tenir back.")
        };
        if !self.registry.is_empty() {
            let one = self.registry.len();
            text.push_str(&format!(
                " It gives the {} the registry's {} {} again.",
                plural(one, "command that makes", "commands that make"),
                plural(one, "Secret", "Secrets"),
                all(&self.registry)
            ));
        }
        if !self.others.is_empty() {
            text.push_str(&format!(" Make {} again yourself.", all(&self.others)));
        }
        if self.standing.is_err() || !self.platform().is_empty() {
            text.push_str(&format!(" To remove what stays too: {UNINSTALLING}"));
        }
        text
    }

    /// The answer when this onboarding has installed nothing, or `down` ran
    /// already.
    fn not_installed(&self) -> String {
        let keeper = self.standing.as_ref().is_ok_and(|s| s.keeper);
        let mut text = self.nothing_removed();
        // As a `down` before this one left it.
        if self.key == Ok(Key::Ours) && !keeper {
            text.push_str(&format!(
                "The Secret {RECORD_SECRET} in {} is still there, with the key of Tenir's GitHub App. To delete it: {} -n {} delete secret {RECORD_SECRET}\n",
                self.argo_cd, self.kubectl, self.argo_cd
            ));
        }
        text
    }

    fn nothing_removed(&self) -> String {
        let cluster = self.cluster;
        let again = &self.again;
        let standing = match &self.standing {
            Ok(standing) => standing,
            Err(why) => {
                return format!(
                    "Nothing was removed: this onboarding has not installed Tenir on {cluster}. Whether Tenir is there all the same could not be read: {why}.\n"
                );
            }
        };
        if standing.leaving {
            return format!(
                "Tenir no longer runs on {cluster}, and Kubernetes is still deleting its namespace {}. Nothing else was removed.\nNext: wait until it is gone; {} get namespace {} -o yaml says what holds it.\n",
                self.namespace, self.kubectl, self.namespace
            );
        }
        if standing.keeper {
            return format!(
                "Nothing was removed: Tenir is on {cluster}, but this onboarding did not install it.\nNext: tenir install --cluster {cluster} --uninstall prints the commands that remove it.\n"
            );
        }
        if self.platform().is_empty() {
            return format!(
                "Nothing was removed: Tenir is not on {cluster}.\nNext: {again} installs it.\n"
            );
        }
        format!(
            "Nothing was removed: Tenir is not on {cluster}.\nStays: {}\nNext: {again} puts Tenir back. To remove what stays too: {UNINSTALLING}\n",
            self.stays()
        )
    }
}

/// `Not ready: <workload>; <workload>; and 3 more.`
fn not_ready(workloads: &[NotReady]) -> String {
    let mut named: Vec<String> = workloads
        .iter()
        .take(NAMED)
        .map(|w| w.what.clone())
        .collect();
    if workloads.len() > NAMED {
        named.push(format!("and {} more", workloads.len() - NAMED));
    }
    format!("Not ready: {}.", named.join("; "))
}

/// With its first letter as a capital.
fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map(|c| c.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}
