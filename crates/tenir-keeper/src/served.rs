// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A placed agent is placed once the door serves it. When
//! the change that places an agent merges, Argo CD still has to apply the
//! door's ConfigMap and the agent's, the kubelet to project the door's into
//! each door pod, Envoy to load it, and the team's session driver to read
//! the agent's ConfigMap at its next pass. Until then a caller is refused:
//! on a real cluster both door pods answered 404 for a new agent's routes
//! when the placement merged, and one still 24 seconds later.
//!
//! So after a placement, the keeper is not idle, and the agent's status
//! says that it waits for the door and which pod lags, until both hold:
//!
//! - every pod behind the door's status Service holds the routes of the
//!   version the record's head renders: the door pack's check `routes`,
//!   asked for that version rather than for the one the door's ConfigMap
//!   holds now, which lags while Argo CD has not applied the change;
//! - the agent's ConfigMap in its team's runs namespace holds the file the
//!   record's head renders, the team's session driver is ready, and both
//!   have held for two of the driver's passes ([`DRIVER_WAIT`]). Nothing on
//!   the cluster says that the driver has read a file: it keeps its files
//!   in memory and writes an Event only when it cannot take one. It reads
//!   every ConfigMap of its agents once a pass, so two passes give it the
//!   time to read the file, with a pass's own length and a lease's change
//!   beside it; this is a wait, not a reading, and a signal from the driver
//!   replaces it later.
//!
//! "Served" means seen served once for that agent, at its own placement:
//! the file the record's head renders for it. An agent taken off is
//! forgotten, so one placed again with the same file, as a trial's draft
//! version run a second time is, waits again. Once seen, the agent stays
//! served while only the routes' version moves, as it does when another
//! agent is placed, and it is not read again until its own file changes;
//! its status says when the door was seen to serve it, not that it serves
//! it now. A door pod that restarts afterwards, or moves to a node where it
//! has no routes for a while, is left to the door pack's own readiness and
//! routes checks. What this keeper saw is held in memory: after a restart
//! of the keeper, each placed agent is looked at again, and waits two of
//! the driver's passes again, as a new placement does. An agent whose
//! rendered file the keeper cannot read waits, and its status says why. A
//! platform with no agent placed is not read at all.
//!
//! The wait has an end, as a step's time to apply has: `apply_within` from
//! when this keeper first saw that agent wait at its own placement, which
//! another agent's placement does not move. Past it, the keeper says that
//! the door did not serve the agent in time, names the pod that lags, and
//! tells ops once for each run of the keeper: a restart starts the wait
//! again, as the door's wait on Agent Substrate's router does. The words
//! say "ops are told" only once a message went out; with no notifier they
//! say that ops are not told and why. A post that fails is tried again at
//! most once in `apply_within`, and the words say when it last failed and
//! that it is tried again. The keeper is still not idle, and it says placed as soon as
//! the door serves the agent. No decision is opened: a placement has no
//! undo until retiring is built.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::platform::Platform;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Crew, Snapshot};

use crate::execute::Checker;
use crate::{Keeper, RecordSource, Status, now, past};

/// One pass of a team's session driver, the time between two reads of its
/// agents' ConfigMaps: the default of `tenir session-driver --tick`, which
/// the renderer does not set. Both read
/// [`tenir_packs::render::session_driver::PASS_SECONDS`].
pub const DRIVER_PASS: Duration =
    Duration::from_secs(tenir_packs::render::session_driver::PASS_SECONDS);

/// How many of the driver's passes the keeper waits, from when the agent's
/// ConfigMap was first seen to hold its file with the driver ready, before
/// it takes the driver to have had the time to read it.
pub const DRIVER_WAIT: u32 = 2;
const _: () = assert!(DRIVER_WAIT == 2, "the agent's words say two passes");

/// What this keeper saw of the door and the drivers serving the placed
/// agents, in memory: a restart empties it.
#[derive(Debug, Default)]
pub struct Serving {
    /// The routes version every door pod was seen to hold.
    door: Option<String>,
    /// By agent: the file it was seen served at, its own placement, the
    /// routes version every door pod held then, and when.
    served: BTreeMap<WorkloadRef, (String, String, Timestamp)>,
    /// By agent: the file its ConfigMap was first seen to hold, with the
    /// driver ready, and when.
    files: BTreeMap<WorkloadRef, (String, Timestamp)>,
    /// By agent: the file it waits at, and when this keeper first saw it
    /// wait at that file.
    since: BTreeMap<WorkloadRef, (String, Timestamp)>,
    /// By agent: the file at which ops were told of its late wait.
    told: BTreeMap<WorkloadRef, String>,
    /// By agent: the file at which a post to ops about its late wait last
    /// failed, when, and why.
    tried: BTreeMap<WorkloadRef, (String, Timestamp, String)>,
}

/// Why ops were not told.
pub(crate) enum Untold {
    /// Nothing was posted: no notifier, charter or webhook.
    Not(String),
    /// The post failed.
    Failed(String),
}

/// The file that the record's head renders for a placed agent: the key
/// `agent.yaml` of its ConfigMap under `apps/`; else why it cannot be read.
fn rendered_file(
    record: &Snapshot,
    cluster: &tenir_record::Name,
    agent: &WorkloadRef,
) -> Result<String, String> {
    let path = format!("platform/{cluster}/apps/{}/{}.yaml", agent.team, agent.name);
    let bytes = record
        .files
        .get(&path)
        .ok_or_else(|| format!("the record holds no {path}"))?;
    let text = std::str::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))?;
    let documents: Vec<Value> =
        serde_saphyr::from_multiple(text).map_err(|e| format!("{path} does not parse: {e}"))?;
    documents
        .iter()
        .filter(|d| d["kind"] == "ConfigMap")
        .find_map(|d| d["data"][tenir_record::agent::file::DATA_KEY].as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "{path} holds no ConfigMap with {}",
                tenir_record::agent::file::DATA_KEY
            )
        })
}

/// What an agent waits for, from what lags.
fn lagging(door: Option<&CheckRecord>, driver: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(door) = door {
        parts.push(match door.result {
            CheckResult::Unknown => format!(
                "whether the door's pods hold its routes is not known: {}",
                door.evidence
            ),
            _ => door.evidence.clone(),
        });
    }
    if let Some(driver) = driver {
        parts.push(driver.to_owned());
    }
    parts.join("; ")
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Whether the door was seen to serve `agent` at the file the record
    /// renders for it now, as [`Self::served`] last saw it.
    pub(crate) fn served_file(&self, record: &Snapshot, agent: &WorkloadRef) -> bool {
        let Ok(file) = rendered_file(record, &self.cluster, agent) else {
            return false;
        };
        self.serving
            .lock()
            .ok()
            .and_then(|s| s.served.get(agent).cloned())
            .is_some_and(|(held, _, _)| held == file)
    }

    /// Forgets what was seen of an agent that is no longer placed, and the
    /// routes every door pod held once the record renders others: an agent
    /// placed again, a trial's draft version among them, is looked at again
    /// and waits two passes, even with the same file and routes as before,
    /// which the door pods have moved off since.
    pub(crate) fn forget_unplaced(&self, platform: &Platform) {
        let version = tenir_packs::render::door::routes_version(platform, &self.packs);
        if let Ok(mut serving) = self.serving.lock() {
            if serving.door.as_ref() != Some(&version) {
                serving.door = None;
            }
            let placed: std::collections::BTreeSet<&WorkloadRef> =
                platform.agents.iter().map(|a| &a.workload).collect();
            serving.served.retain(|a, _| placed.contains(a));
            serving.files.retain(|a, _| placed.contains(a));
            serving.since.retain(|a, _| placed.contains(a));
            serving.told.retain(|a, _| placed.contains(a));
            serving.tried.retain(|a, _| placed.contains(a));
        }
    }

    /// Whether the door was seen to serve every agent placed on `platform`.
    /// Says in `said`, for each, when the door was seen to serve it or what
    /// it waits for, and
    /// gives the keeper's status for the first that waits: a placement that
    /// is not served yet keeps the keeper from going idle. An agent seen
    /// served at its own placement is not read again. Nothing for a
    /// platform with no agent placed, which is not read, and nothing said
    /// for a checker that does not ask the cluster.
    pub(crate) async fn served(
        &self,
        record: &Snapshot,
        platform: &Platform,
        said: &mut BTreeMap<WorkloadRef, String>,
    ) -> Option<Status> {
        self.forget_unplaced(platform);
        if platform.agents.is_empty() {
            return None;
        }
        // An agent is placed only on a platform with the door, and a change
        // of the door is checked by its own steps.
        let door = platform
            .components
            .iter()
            .find(|c| c.pack.as_str() == "door" && c.change.is_none())?;
        let pack = self.packs.get(door.pack.as_str())?;
        let version = tenir_packs::render::door::routes_version(platform, &self.packs);
        if version.is_empty() {
            return None;
        }
        let wait = self.driver_pass * DRIVER_WAIT;
        let served = |version: &str, seen: Timestamp| {
            format!(
                "the door was seen to serve it at {seen}: every door pod held the routes of {version}, which carry it, and its team's session driver had had time to read its file (two passes, {} s); it is not read again until the agent's placement changes, or the keeper restarts, when it is looked at again and waits two passes",
                wait.as_secs()
            )
        };
        // The agents not seen served at their own placement wait; the others
        // are not read. One whose file cannot be read waits too, and says
        // why.
        let mut waiting = Vec::new();
        let mut status = None;
        for placed in &platform.agents {
            let agent = &placed.workload;
            let file = match rendered_file(record, &self.cluster, agent) {
                Ok(file) => file,
                Err(why) => {
                    let why = format!(
                        "it waits, for the keeper cannot read the file the record's head renders for it: {why}"
                    );
                    said.entry(agent.clone()).or_insert_with(|| why.clone());
                    status.get_or_insert(Status::Materialising {
                        workload: agent.to_string(),
                        why,
                    });
                    continue;
                }
            };
            let seen = self
                .serving
                .lock()
                .ok()
                .and_then(|s| s.served.get(agent).cloned())
                .filter(|(held, _, _)| *held == file);
            match seen {
                Some((_, version, at)) => {
                    said.entry(agent.clone())
                        .or_insert_with(|| served(&version, at));
                }
                None => waiting.push((agent, file)),
            }
        }
        if waiting.is_empty() {
            return status;
        }
        let known = self
            .serving
            .lock()
            .ok()
            .and_then(|s| s.door.clone())
            .is_some_and(|held| held == version);
        let door_lags = if known {
            None
        } else {
            match self
                .checker
                .door_holds(&self.cluster, door, pack, &version)
                .await
            {
                // A checker that does not ask: nothing to say.
                None => return status,
                Some(found) if found.result == CheckResult::Passed => {
                    if let Ok(mut serving) = self.serving.lock() {
                        serving.door = Some(version.clone());
                    }
                    None
                }
                Some(found) => Some(found),
            }
        };
        let checked = now();
        for (agent, file) in waiting {
            let seen = self
                .serving
                .lock()
                .ok()
                .and_then(|s| s.files.get(agent).cloned())
                .filter(|(held, _)| *held == file);
            let read = seen
                .as_ref()
                .is_some_and(|(_, at)| past(*at, wait, checked));
            let driver_lags = if read {
                None
            } else {
                let namespace = tenir_packs::render::runs_namespace(&agent.team);
                match self
                    .checker
                    .driver_holds(&namespace, agent.name.as_str(), &file)
                    .await
                {
                    None => None,
                    Some(found) if found.result == CheckResult::Passed => {
                        let at = seen.map_or(checked, |(_, at)| at);
                        if let Ok(mut serving) = self.serving.lock() {
                            serving.files.insert(agent.clone(), (file.clone(), at));
                        }
                        (!past(at, wait, checked)).then(|| {
                            format!(
                                "its team's session driver has not had time to read its file yet: {}, since {at}, and the keeper waits two of the driver's passes, {} s, since the driver says nothing of what it read",
                                found.evidence,
                                wait.as_secs()
                            )
                        })
                    }
                    Some(found) => {
                        if let Ok(mut serving) = self.serving.lock() {
                            serving.files.remove(agent);
                        }
                        Some(found.evidence)
                    }
                }
            };
            if door_lags.is_none() && driver_lags.is_none() {
                if let Ok(mut serving) = self.serving.lock() {
                    serving
                        .served
                        .insert(agent.clone(), (file.clone(), version.clone(), checked));
                    serving.since.remove(agent);
                    serving.told.remove(agent);
                    serving.tried.remove(agent);
                }
                said.entry(agent.clone())
                    .or_insert_with(|| served(&version, checked));
                continue;
            }
            let lag = lagging(door_lags.as_ref(), driver_lags.as_deref());
            // The wait's start is this agent's own: another agent's
            // placement, which moves the routes' version, does not move it.
            let since = self
                .serving
                .lock()
                .ok()
                .map(|mut s| {
                    let entry = s
                        .since
                        .entry(agent.clone())
                        .or_insert_with(|| (file.clone(), checked));
                    if entry.0 != file {
                        *entry = (file.clone(), checked);
                    }
                    entry.1
                })
                .unwrap_or(checked);
            let why = if past(since, self.apply_within, checked) {
                let minutes = self.apply_within.as_secs() / 60;
                let (told_before, tried) = self
                    .serving
                    .lock()
                    .ok()
                    .map(|s| {
                        (
                            s.told.get(agent) == Some(&file),
                            s.tried.get(agent).filter(|(f, _, _)| *f == file).cloned(),
                        )
                    })
                    .unwrap_or_default();
                let failed = |at: Timestamp, why: &str| {
                    format!(
                        "ops are not told: the post last failed at {at} ({why}), and it is tried again {minutes}m after that"
                    )
                };
                let ops = if told_before {
                    "ops are told".to_owned()
                } else if let Some((_, at, why)) =
                    tried.filter(|(_, at, _)| !past(*at, self.apply_within, checked))
                {
                    failed(at, &why)
                } else {
                    let line = format!(
                        "{agent} is placed on {}, and the door has not served it for {minutes} minutes: {lag}",
                        self.cluster
                    );
                    let link = self
                        .notifier
                        .as_ref()
                        .map(|n| n.workload(agent))
                        .unwrap_or_default();
                    let told = self.tell_ops(record, &line, link).await;
                    if let Ok(mut serving) = self.serving.lock() {
                        match &told {
                            Ok(()) => {
                                serving.told.insert(agent.clone(), file.clone());
                                serving.tried.remove(agent);
                            }
                            Err(Untold::Failed(why)) => {
                                serving
                                    .tried
                                    .insert(agent.clone(), (file.clone(), checked, why.clone()));
                            }
                            Err(Untold::Not(_)) => {}
                        }
                    }
                    match told {
                        Ok(()) => "ops are told".to_owned(),
                        Err(Untold::Not(why)) => format!("ops are not told ({why})"),
                        Err(Untold::Failed(why)) => failed(checked, &why),
                    }
                };
                format!(
                    "the door did not serve it within {minutes}m of {since}, when the keeper first saw it wait, and {ops}: {lag}"
                )
            } else {
                format!("it waits for the door to serve it: {lag}")
            };
            said.entry(agent.clone()).or_insert_with(|| why.clone());
            status.get_or_insert(Status::Materialising {
                workload: agent.to_string(),
                why,
            });
        }
        status
    }

    /// Posts `line` to ops: `Ok` once a message went out, else why not.
    pub(crate) async fn tell_ops(
        &self,
        record: &Snapshot,
        line: &str,
        link: String,
    ) -> Result<(), Untold> {
        let Some(notifier) = &self.notifier else {
            return Err(Untold::Not("the keeper has no notifier".to_owned()));
        };
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Err(Untold::Not(format!(
                "the record holds no charter for {}",
                self.cluster
            )));
        };
        match notifier.post(charter, &Crew::Ops, line, &link).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Untold::Not(
                "the charter names no webhook for ops".to_owned(),
            )),
            Err(e) => Err(Untold::Failed(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why a placed agent's rendered file cannot be read, which its status
    /// then says as a wait rather than passing it over.
    #[test]
    fn a_rendered_file_that_cannot_be_read_says_why() {
        let lab = tenir_record::Name::new("lab").unwrap();
        let agent = WorkloadRef::parse("growth/notes").unwrap();
        let path = "platform/lab/apps/growth/notes.yaml";
        let of = |text: Option<&[u8]>| {
            let files = text
                .map(|t| (path.to_owned(), t.to_vec()))
                .into_iter()
                .collect();
            let (record, _) = Snapshot::from_files(files);
            rendered_file(&record, &lab, &agent)
        };
        assert_eq!(of(None), Err(format!("the record holds no {path}")));
        assert_eq!(of(Some(b"\xff")), Err(format!("{path} is not UTF-8")));
        let broken = of(Some(b"kind: ["));
        assert!(
            broken
                .as_ref()
                .is_err_and(|e| e.starts_with(&format!("{path} does not parse: "))),
            "{broken:?}"
        );
        assert_eq!(
            of(Some(b"kind: ConfigMap\ndata:\n  other.yaml: x\n")),
            Err(format!("{path} holds no ConfigMap with agent.yaml"))
        );
        assert_eq!(
            of(Some(b"kind: ConfigMap\ndata:\n  agent.yaml: x\n")),
            Ok("x".to_owned())
        );
    }
}
