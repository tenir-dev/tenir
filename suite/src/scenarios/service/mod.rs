// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the scenarios of services share.
//!
//! [`world`] is the keeper on the record of a scenario, with what a team reads
//! of its services after each tick, every pull request of Tenir's and whom the
//! gate asks. [`caller`] is a pod that calls a service from wherever it stands,
//! and [`asking`] one that asks all the time and has each request counted.
//! [`watched`] keeps what a run saw, and when it fails [`moment`] says how the
//! cluster was at that moment.

pub mod asking;
pub mod caller;
pub mod world;

use std::collections::BTreeSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, PoisonError};

use anyhow::{anyhow, bail};
use futures::FutureExt as _;
use serde_json::Value;

use super::model::minutes;
use super::model::watch::Trace;
use crate::cluster::Cluster;

/// Argo CD's applications on a cluster of services alone: that of the tasks and
/// agents too, which has nothing to apply there.
pub const APPLICATIONS: [&str; 3] = ["tenir-system", "tenir-apps", "tenir-services"];

/// What is wrong and does not keep a scenario from going on. A run takes half
/// an hour before its first step, so it shows as much as it can, and ends as
/// failed with all of this.
pub struct Faults<'t> {
    trace: &'t Trace,
    all: Mutex<Vec<String>>,
}

impl Faults<'_> {
    /// Notes what is wrong, once.
    pub fn add(&self, what: impl Into<String>) {
        let what = what.into();
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.contains(&what) {
            self.trace.say(format!("FAULT: {what}"));
            all.push(what);
        }
    }

    /// Notes why there is no outcome, if there is none.
    pub fn note<T>(&self, outcome: anyhow::Result<T>) -> Option<T> {
        outcome.map_err(|e| self.add(format!("{e:#}"))).ok()
    }

    fn told(&self) -> Vec<String> {
        let all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        all.clone()
    }
}

/// Runs a scenario of services under this name, and keeps what it saw whether
/// it passes or not. It passes when it came to its end without a fault.
pub async fn watched(
    cluster: &Cluster,
    name: &str,
    scenario: impl AsyncFnOnce(&Trace, &Faults<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, name)?;
    let faults = Faults {
        trace: &trace,
        all: Mutex::default(),
    };
    // A panic ends it as an error does, so that what it saw is kept too.
    let outcome = AssertUnwindSafe(scenario(&trace, &faults));
    let outcome = outcome.catch_unwind().await.unwrap_or_else(|panic| {
        let said = panic.downcast_ref::<String>().map(String::as_str);
        let said = said.or_else(|| panic.downcast_ref::<&str>().copied());
        Err(anyhow!("a panic: {}", said.unwrap_or("without a word")))
    });
    let mut wrong = faults.told();
    if let Err(e) = &outcome {
        wrong.push(format!("and it could not go on: {e:#}"));
        moment(cluster, &trace);
    }
    for (n, what) in wrong.iter().enumerate() {
        trace.say(format!("WRONG {} of {}: {what}", n + 1, wrong.len()));
    }
    trace.part("what is kept of the run");
    trace.collect(cluster);
    trace.times();
    if !wrong.is_empty() {
        bail!("{} things are wrong: {}", wrong.len(), wrong.join("; "));
    }
    Ok(())
}

/// How the cluster is now, in the run's own output: Argo CD's applications,
/// and of each team's services the pods, the checks, the policies and what
/// Kubernetes said last. The values of Secrets are in none of it.
pub fn moment(cluster: &Cluster, trace: &Trace) {
    let mut all = String::new();
    let mut look = |what: &str, args: &[&str], last: usize| {
        let said = cluster.kubectl_within(args, minutes(1));
        let said = said.unwrap_or_else(|e| format!("{e:#}"));
        let lines: Vec<&str> = said.lines().collect();
        let shown = &lines[lines.len().saturating_sub(last)..];
        all.push_str(&format!("== {what}\n{}\n", shown.join("\n")));
    };
    look(
        "Argo CD's applications",
        &[
            "-n",
            "argocd",
            "get",
            "applications.argoproj.io",
            "-o",
            "jsonpath={range .items[*]}{.metadata.name}: {.status.sync.status} at {.status.sync.revision}, {.status.health.status}, {.status.operationState.phase}: {.status.operationState.message} {.status.conditions[*].message}{\"\\n\"}{end}",
        ],
        20,
    );
    look(
        "every pod that does not run",
        &[
            "get",
            "pods",
            "-A",
            "-o",
            "wide",
            "--field-selector=status.phase!=Running,status.phase!=Succeeded",
        ],
        40,
    );
    let namespaces = names(cluster, "namespaces").unwrap_or_default();
    for namespace in namespaces
        .iter()
        .filter(|n| n.starts_with("tenir-services-"))
    {
        let of = |rest: &[&'static str]| -> Vec<String> {
            let within = ["-n", namespace.as_str()];
            within
                .iter()
                .chain(rest)
                .map(|word| (*word).to_owned())
                .collect()
        };
        for (what, args, last) in [
            (
                "what is there",
                of(&[
                    "get",
                    "deployments,pods,services,cronjobs,jobs,networkpolicies",
                    "-o",
                    "wide",
                ]),
                80,
            ),
            ("its pods", of(&["describe", "pods"]), 250),
            (
                "its events",
                of(&["get", "events", "--sort-by=.lastTimestamp"]),
                40,
            ),
            (
                "the logs of the copies",
                of(&["logs", "-l", "tenir.dev/service", "--prefix", "--tail=20"]),
                80,
            ),
            (
                "the logs of the checks",
                of(&["logs", "-l", "tenir.dev/checks", "--prefix", "--tail=5"]),
                40,
            ),
        ] {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            look(&format!("{namespace}: {what}"), &args, last);
        }
    }
    trace.say(format!("AT THAT MOMENT:\n{all}"));
}

/// What kubectl's `get` lists.
pub fn items(cluster: &Cluster, get: &[&str]) -> anyhow::Result<Vec<Value>> {
    let list: Value = serde_json::from_str(&cluster.kubectl(&[get, &["-o", "json"]].concat())?)?;
    Ok(list["items"].as_array().cloned().unwrap_or_default())
}

/// The names of all objects of a kind that has no namespace.
pub fn names(cluster: &Cluster, kind: &str) -> anyhow::Result<BTreeSet<String>> {
    let out = cluster.kubectl(&["get", kind, "-o", "name"])?;
    let name = |line: &str| Some(line.rsplit_once('/')?.1.to_owned());
    Ok(out.lines().filter_map(name).collect())
}

/// Whether the cluster lets an account do what is asked, as
/// `kubectl auth can-i` takes it.
pub fn can(cluster: &Cluster, account: &str, ask: &[&str]) -> anyhow::Result<bool> {
    let whom = format!("--as={account}");
    let args = [&["auth", "can-i"], ask, &[&whom]].concat();
    match cluster.kubectl(&args) {
        Ok(said) => Ok(said.trim() == "yes"),
        // For a no, kubectl fails and complains of nothing.
        Err(e) if format!("{e:#}").trim_end() == format!("kubectl {}:", args.join(" ")) => {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}
