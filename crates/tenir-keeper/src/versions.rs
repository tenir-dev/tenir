// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An earlier version of a placed agent is dropped once no session is on
//! it.
//!
//! A new version that serves new sessions leaves the version that served
//! before among the entry's earlier versions: sessions started on it stay
//! on it, and the agent's file keeps its template for them. The session
//! driver serves a session whose version its file no longer names, too: it
//! suspends, resumes and reverts it on its template, and deletes no template
//! an actor is on. The record says which versions exist all the same, so
//! the keeper drops a version from the entry only once Agent Substrate holds
//! no actor on its template, of any state, a candidate session's included.
//! It reads them as Agent Substrate's global viewer, which is a viewer of
//! each team's atespace, and a viewer may list an atespace's actors. The
//! drop is a change of Tenir's own that changes nothing else, which it
//! merges alone; the driver then deletes the template. An agent whose
//! actors cannot be read keeps every version, and its status says why.

use std::collections::BTreeMap;

use tenir_githost::{GitHost, NewChange};
use tenir_record::Snapshot;
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::values::WorkloadRef;

use crate::branch::Branch;
use crate::execute::Checker;
use crate::{Error, Keeper, RecordSource, Status, execute};

/// The branch of the change that drops `version` from `entry`.
pub(crate) fn drop_branch(prefix: &str, entry: &PlacedAgent, version: &str) -> String {
    format!(
        "{prefix}drop-version/{}/{}-{version}",
        entry.workload.team, entry.workload.name
    )
}

/// Whether `branch` is one of the changes that drop an earlier version.
pub(crate) fn is_drop(prefix: &str, branch: &str) -> bool {
    branch
        .strip_prefix(prefix)
        .is_some_and(|b| b.starts_with("drop-version/"))
}

/// What an agent's status adds while it keeps earlier versions that
/// sessions are on: each version, and how many sessions are on it, as
/// Agent Substrate lists them.
pub fn kept_words(templates: &[(String, String)], on: &[String]) -> String {
    let versions: Vec<String> = templates
        .iter()
        .map(|(version, template)| {
            let n = on.iter().filter(|t| *t == template).count();
            format!(
                "{version} ({n} {})",
                if n == 1 { "session" } else { "sessions" }
            )
        })
        .collect();
    format!(
        "{KEPT}: {}; Tenir drops each once no session is left on it",
        versions.join(", ")
    )
}

/// The first words of what an agent's status adds while it keeps an earlier
/// version for the sessions on it.
pub const KEPT: &str = "it keeps its earlier versions for the sessions on them";

/// The title of the change that drops an agent's earlier version.
pub fn drop_title(workload: &WorkloadRef, version: &str, cluster: &tenir_record::Name) -> String {
    format!("Drop {workload}'s version {version} on {cluster}")
}

/// The earlier versions of `entry`, each with its template's name, as the
/// agent's file renders them with `charter`.
fn earlier_templates(
    entry: &PlacedAgent,
    charter: &tenir_record::Charter,
) -> Result<Vec<(String, String)>, String> {
    let file =
        tenir_packs::render::agent::placed_agent_file(entry, charter).map_err(|e| e.join("; "))?;
    Ok(entry
        .earlier
        .iter()
        .filter_map(|e| {
            // The template it recorded when it stopped serving new
            // sessions, which its sessions are on, whatever the charter
            // renders today.
            e.template
                .clone()
                .or_else(|| file.template_of(&e.name).map(|t| t.name.clone()))
                .map(|t| (e.name.to_string(), t))
        })
        .collect())
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Drops the first earlier version of a placed agent that no actor is
    /// on, in a change of its own; one change at a time. `said` gets what
    /// each agent with earlier versions waits on, `kept` why each agent
    /// keeps the earlier versions that sessions are on, and `waits` a status
    /// that keeps the keeper from idling while a drop is open.
    pub(crate) async fn drop_versions(
        &self,
        record: &Snapshot,
        platform: &Platform,
        said: &mut BTreeMap<WorkloadRef, String>,
        kept: &mut BTreeMap<WorkloadRef, String>,
        waits: &mut Option<Status>,
    ) -> Result<Option<Status>, Error> {
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Ok(None);
        };
        let mut actors: BTreeMap<String, Result<Vec<String>, String>> = BTreeMap::new();
        for entry in platform
            .agents
            .iter()
            .filter(|a| !a.earlier.is_empty() && a.trial.is_none() && !a.trying)
        {
            let w = &entry.workload;
            let templates = match earlier_templates(entry, charter) {
                Ok(t) => t,
                Err(why) => {
                    said.insert(
                        w.clone(),
                        format!(
                            "it keeps its earlier versions: its file cannot be rendered: {why}"
                        ),
                    );
                    continue;
                }
            };
            let team = w.team.as_str().to_owned();
            if !actors.contains_key(&team) {
                let read = self.checker.actor_templates(&team).await;
                actors.insert(team.clone(), read);
            }
            let on = match &actors[&team] {
                Ok(on) => on,
                Err(why) => {
                    said.insert(
                        w.clone(),
                        format!(
                            "it keeps its earlier versions {}: the keeper cannot read Agent Substrate's actors in {team} to tell whether a session is still on one ({why})",
                            templates
                                .iter()
                                .map(|(v, _)| v.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                    continue;
                }
            };
            let Some((version, template)) = templates
                .iter()
                .find(|(_, template)| !on.iter().any(|t| t == template))
            else {
                kept.insert(w.clone(), kept_words(&templates, on));
                continue;
            };
            let Ok(name) = tenir_record::Name::new(version.as_str()) else {
                continue;
            };
            let Some(dropped) = entry.dropped(&name) else {
                continue;
            };
            let branch = drop_branch(&self.branch_prefix, entry, version);
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(open) => {
                    let words = format!(
                        "no session is left on its earlier version {version}, and Tenir drops it in #{}, a change of its own that it merges alone",
                        open.change.number
                    );
                    said.insert(w.clone(), words.clone());
                    waits.get_or_insert(Status::Materialising {
                        workload: w.to_string(),
                        why: words,
                    });
                    continue;
                }
                Branch::Closed(closed) => {
                    said.insert(
                        w.clone(),
                        format!(
                            "no session is left on its earlier version {version}: #{0}, which drops it, was closed without a merge; reopen #{0} to drop it",
                            closed.change.number
                        ),
                    );
                    continue;
                }
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            for placed in &mut next.agents {
                if placed == entry {
                    *placed = dropped.clone();
                }
            }
            // A drop that cannot be rendered is this agent's alone.
            let files = match execute::platform_files(record, &self.cluster, &self.packs, &next) {
                Ok(files) => files,
                Err(why) => {
                    said.insert(
                        w.clone(),
                        format!(
                            "no session is left on its earlier version {version}, and the change that drops it cannot be rendered: {why}"
                        ),
                    );
                    continue;
                }
            };
            let title = drop_title(w, version, &self.cluster);
            eprintln!(
                "tenir keeper: {w}: no actor is on its earlier version {version} (template {template}): Tenir drops it"
            );
            let change = crate::branch::open(
                &self.host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "Agent Substrate holds no actor on `{template}`, the template of `{w}`'s earlier version {version}: no session is left on it, a candidate session's included. So Tenir drops the version from the agent's entry, and nothing else changes; the team's session driver then deletes the template, which the agent's file no longer names. The gate checks that only an earlier version goes: this change is Tenir's own."
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// How many actors, of any state, are on each version of `entry`'s
    /// file, by the version's name; an error when the file cannot be
    /// rendered or Agent Substrate's actors cannot be read.
    pub(crate) async fn sessions_on(
        &self,
        record: &Snapshot,
        entry: &PlacedAgent,
    ) -> Result<BTreeMap<String, usize>, String> {
        let charter = record
            .charters
            .get(&self.cluster)
            .ok_or("the cluster has no charter")?;
        let file = tenir_packs::render::agent::placed_agent_file(entry, charter)
            .map_err(|e| e.join("; "))?;
        let on = self
            .checker
            .actor_templates(entry.workload.team.as_str())
            .await?;
        Ok(file
            .templates
            .iter()
            .map(|t| {
                (
                    t.version.to_string(),
                    on.iter().filter(|a| **a == t.name).count(),
                )
            })
            .collect())
    }

    /// Says `words` once on the pull request that brought `w`'s accepted
    /// file, when the host says which with certainty, marked with `key`: a
    /// keeper that restarts reads the mark back and says it no more.
    pub(crate) async fn say_held_once(
        &self,
        record: &Snapshot,
        w: &WorkloadRef,
        key: &str,
        words: &str,
    ) {
        let said = |key: &str| {
            if let Ok(mut serving) = self.serving_trial.lock() {
                serving.held_said.insert(key.to_owned());
            }
        };
        if self
            .serving_trial
            .lock()
            .is_ok_and(|s| s.held_said.contains(key))
        {
            return;
        }
        let (targets, certain) = self.refusal_targets(w, 0).await;
        let Some(target) = targets.into_iter().next().filter(|_| certain) else {
            return;
        };
        let mark = format!("<!-- tenir:version-held {key} -->");
        let bot = record.charters.get(&self.cluster).map(|c| &c.bot);
        // Comments that cannot be read say nothing of whether it was said:
        // nothing is posted, and the next tick reads them again.
        let Ok(comments) = self.host.comments(&target).await else {
            return;
        };
        if comments
            .iter()
            .any(|c| bot.is_some_and(|b| b.matches(&c.author)) && c.body.contains(&mark))
        {
            said(key);
            return;
        }
        if self
            .host
            .comment(&target, &format!("`{w}`: {words}\n\n{mark}"))
            .await
            .is_ok()
        {
            said(key);
        }
    }

    /// Says once, on the pull request that brought it, why a new version
    /// of each agent is held back by a "move everyone" mark
    /// ([`crate::materialise::held_beside_words`]).
    pub(crate) async fn say_held_beside(&self, record: &Snapshot, platform: &Platform) {
        for placed in platform
            .agents
            .iter()
            .filter(|a| a.trial.is_none() && !a.trying)
        {
            let w = &placed.workload;
            let Some(file) = record
                .workloads
                .get(w)
                .filter(|dir| crate::materialise::accepts_agent(dir))
                .map(|dir| &dir.workload)
            else {
                continue;
            };
            if let crate::materialise::PlaceAgain::Place(Ok(entry), how) =
                crate::materialise::place_again(placed, w, file, record.charters.get(&self.cluster))
                && !entry.kept_apart().is_empty()
            {
                let words = crate::materialise::held_beside_words(&entry, how);
                let key = crate::trying::entry_hash(&entry);
                self.say_held_once(record, w, &key, &words).await;
            }
        }
    }
}
