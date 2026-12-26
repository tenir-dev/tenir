// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the platform places is what was accepted. Tenir may place and
//! replace workloads alone, so a change that does must carry each one as
//! its accepted file says: for a task the same image, schedule, finish
//! time, allocation and reach; for an agent everything of it that renders,
//! its image, `serve`, `keep`, reach and allocation. Entries
//! the change leaves alone are not checked: an owner's later edit, retirement
//! or removal of the workload's file waits there until Tenir places it again,
//! since everything that renders comes from the entry. When a change only
//! puts a new version beside the running one, the new version is what it
//! must carry as accepted.
//!
//! An agent placed again, over its entry in the base, must also be no new
//! version of that entry, by the record's own rule
//! ([`tenir_record::platform::PlacedAgent::new_version`]): its callers, the
//! hosts it reaches and its `atOnce` may change; no field that reaches its
//! actor template may (its image, ready path, limits, kept directories and
//! model), since templates cannot change and its sessions run on that
//! version. A new version is placed beside it instead, as its next version,
//! held to the accepted file; Tenir alone makes that version the one new
//! sessions get once its trial passed and, when the agent has scenarios,
//! once their verdict kept it, and drops an earlier version alone, each in
//! a change that changes nothing else. An earlier version serves again,
//! without a trial, when its form is accepted again.
//!
//! A model is held to its accepted file, to the moves its versions may make
//! and to its proof by the rules of `model.rs`, and a service by those of
//! `service.rs`.

use tenir_record::platform::Placed;
use tenir_record::workload::Completeness;
use tenir_record::{RecordError, Snapshot};

use crate::model::listed_elsewhere;

pub fn placements(base: &Snapshot, head: &Snapshot) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        let before = base.platforms.get(cluster);
        for (i, entry) in platform.workloads.iter().enumerate() {
            if before.is_some_and(|b| b.workloads.contains(entry)) {
                continue;
            }
            let running = |p: &Placed| Placed {
                next: None,
                ..p.clone()
            };
            let beside =
                before.is_some_and(|b| b.workloads.iter().any(|p| running(p) == running(entry)));
            let placed = match (beside, entry.next.as_deref()) {
                (true, Some(next)) => next,
                (true, None) => continue,
                (false, _) => entry,
            };
            let mut wrong = |message: String| {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("workloads[{i}]"),
                    message,
                });
            };
            let w = &placed.workload;
            let Some(dir) = head.workload(w.team.as_str(), w.name.as_str()) else {
                wrong(format!("places {w}, which the record does not hold"));
                continue;
            };
            let accepted = &dir.workload;
            if accepted.model.is_some() {
                wrong(listed_elsewhere(w, "workloads"));
                continue;
            }
            if let Some(why) = crate::services::listed_elsewhere(w, accepted, "workloads") {
                wrong(why);
                continue;
            }
            if accepted.completeness(dir.scenarios.len()) == Completeness::Declared {
                wrong(format!(
                    "places {w}, which is not accepted: it lacks {}",
                    accepted.missing(dir.scenarios.len()).join(", ")
                ));
                continue;
            }
            let mut differs = Vec::new();
            if Some(&placed.original) != accepted.image.as_ref() {
                differs.push("image");
            }
            if placed.schedule != accepted.run.schedule {
                differs.push("schedule");
            }
            if Some(&placed.finish_within) != accepted.run.finish_within.as_ref() {
                differs.push("finishWithin");
            }
            if Some(&placed.allocation) != accepted.allocation.as_ref() {
                differs.push("allocation");
            }
            if placed.reach != accepted.reach {
                differs.push("reach");
            }
            if !differs.is_empty() {
                wrong(format!(
                    "places {w} with another {} than its accepted file",
                    differs.join(", ")
                ));
            }
        }
        for (i, entry) in platform.agents.iter().enumerate() {
            if before.is_some_and(|b| b.agents.contains(entry)) {
                continue;
            }
            let mut wrong = |message: String| {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("agents[{i}]"),
                    message,
                });
            };
            let w = &entry.workload;
            if entry.trial.is_some() {
                let was = before.and_then(|b| b.agents.iter().find(|a| a.workload == *w));
                let charter = head.charters.get(cluster);
                for why in trial_faults(entry, was, before, head, charter) {
                    wrong(why);
                }
                continue;
            }
            let Some(dir) = head.workload(w.team.as_str(), w.name.as_str()) else {
                wrong(format!("places {w}, which the record does not hold"));
                continue;
            };
            let accepted = &dir.workload;
            if accepted.model.is_some() {
                wrong(listed_elsewhere(w, "agents"));
                continue;
            }
            if let Some(why) = crate::services::listed_elsewhere(w, accepted, "agents") {
                wrong(why);
                continue;
            }
            if !accepted.workload_type.has_sessions() {
                wrong(format!("places {w} as an agent, and its file is not one"));
                continue;
            }
            if accepted.completeness(dir.scenarios.len()) == Completeness::Declared {
                wrong(format!(
                    "places {w}, which is not accepted: it lacks {}",
                    accepted.missing(dir.scenarios.len()).join(", ")
                ));
                continue;
            }
            // Placed again: no new version over the one its sessions run on.
            // An accepted agent placed over its trial's entry is a first
            // placement: no session of the trial's is left to keep.
            let was = before
                .and_then(|b| b.agents.iter().find(|a| a.workload == *w))
                .filter(|was| was.trial.is_none());
            for why in trying_faults(entry, was) {
                wrong(why);
            }
            // An earlier version goes alone: nothing else of the entry
            // changes, so there is nothing to hold to the accepted file.
            if was.is_some_and(|was| {
                was.earlier
                    .iter()
                    .any(|e| was.dropped(&e.name).as_ref() == Some(entry))
            }) {
                continue;
            }
            // An agent still tried before it serves has served nobody, and
            // its only sessions are its trial's: a new version is placed
            // over it, and tried again. Over an agent that serves, a new
            // version is placed beside it, its next version serves once it
            // passed, and an earlier version serves again.
            let switched = was.is_some_and(|was| {
                was.switched().and_then(Result::ok).as_ref() == Some(&entry.unrecorded())
            });
            if let Some(was) = was
                .filter(|was| !(was.trying && entry.trying))
                .filter(|_| !switched)
            {
                let (faults, beside) = version_faults(entry, was, accepted);
                for why in faults {
                    wrong(why);
                }
                // Beside: the entry's own form stays as it was placed, and
                // its next version is held to the accepted file.
                if beside {
                    continue;
                }
            }
            // An agent's image is not wrapped: it is placed as it was
            // accepted, and so is everything else of it that renders.
            let differs = entry.differs(accepted);
            if !differs.is_empty() {
                wrong(format!(
                    "places {w} with another {} than its accepted file",
                    differs.join(", ")
                ));
            }
        }
    }
    // A placed agent comes off only while it is tried before it serves, or
    // as a trial's draft version: one that serves stays until retiring is
    // built, since taking it off would leave its sessions' actors and saves
    // in Agent Substrate.
    for (cluster, before) in &base.platforms {
        let after = head.platforms.get(cluster);
        for (i, was) in before.agents.iter().enumerate() {
            let gone = !after.is_some_and(|a| a.agents.iter().any(|e| e.workload == was.workload));
            if gone && was.trial.is_none() && !was.trying {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("agents[{i}]"),
                    message: format!(
                        "takes {} off, which serves its callers: until retiring is built, a placed agent comes off only while it is tried before it serves",
                        was.workload
                    ),
                });
            }
        }
    }
    errors.extend(crate::model::placements(base, head));
    errors.extend(crate::service::placements(base, head));
    errors
}

/// What an accepted agent's entry may not be as to the mark `trying`,
/// against `was`, its entry in the base, if it was placed. The mark is on
/// every first placement, a placement over a trial's entry among them,
/// whatever wrote it, and stays on an entry placed again over one that
/// carries it; it never comes onto an agent that serves, which is not tried
/// again. It goes only by itself: the entry that loses it is the entry that
/// carried it, the mark aside, so that Tenir lets the callers in alone to
/// exactly what was placed with the charter's approval and tried.
fn trying_faults(
    entry: &tenir_record::platform::PlacedAgent,
    was: Option<&tenir_record::platform::PlacedAgent>,
) -> Vec<String> {
    let w = &entry.workload;
    let mut faults = Vec::new();
    match was {
        None if !entry.trying => faults.push(format!(
            "places {w} for the first time without the mark trying: an agent's first placement is tried before it serves, and lets no caller in until its trial passes"
        )),
        Some(was) if entry.trying && !was.trying => faults.push(format!(
            "places {w} to be tried again, and it serves its callers: an agent is tried before it serves, on its first placement, and not once it serves"
        )),
        Some(was) if was.trying && !entry.trying => {
            let tried = tenir_record::platform::PlacedAgent {
                trying: true,
                ..entry.clone()
            };
            if tried != *was {
                let mut differs = tried.differs(&was.form());
                if tried.placed_at != was.placed_at {
                    differs.push("placedAt");
                }
                faults.push(format!(
                    "lets {w}'s callers in and changes its {} too: the change that lets an agent tried before it serves take its callers takes the mark trying off, and nothing else",
                    if differs.is_empty() {
                        "entry".to_owned()
                    } else {
                        differs.join(", ")
                    }
                ));
            }
        }
        _ => {}
    }
    faults
}

/// What an accepted agent's entry placed again over `was`, an agent that
/// serves, may not be as to its versions, and whether the change places a
/// next version beside the one that serves: then its own form stays as it
/// was, and its next version is the accepted file.
///
/// - **Beside**: the entry is `was` with another next version, which is the
///   accepted file, a new version of the one that serves that is none of
///   its earlier ones, and shares its `per` and `tenantsFrom`, which every
///   version of an agent shares.
/// - **Placed again** with no new version: its version keeps its name, its
///   earlier versions stay, and a next version stays or goes.
/// - **Back** to an earlier version, which served, so is not tried again:
///   that version keeps its name, the version that served joins the
///   earlier ones, and no next version is left.
///
/// Anything else is a new version placed over the one that serves.
fn version_faults(
    entry: &tenir_record::platform::PlacedAgent,
    was: &tenir_record::platform::PlacedAgent,
    accepted: &tenir_record::workload::Workload,
) -> (Vec<String>, bool) {
    let w = &entry.workload;
    let mut faults = Vec::new();
    let earlier_stay = |faults: &mut Vec<String>| {
        if entry.earlier != was.earlier {
            faults.push(format!(
                "changes {w}'s earlier versions: Tenir drops them one at a time, alone, once no session is on one"
            ));
        }
    };
    let name = |e: &tenir_record::platform::PlacedAgent| e.version_name().ok();
    if entry.without_next() == was.without_next()
        && let Some(next) = entry.next.as_deref()
        && entry.next != was.next
    {
        let form = next.form();
        let differs = next.differs(accepted);
        if !differs.is_empty() {
            faults.push(format!(
                "places beside {w} a next version with another {} than its accepted file",
                differs.join(", ")
            ));
        }
        if entry.same_version(&form) {
            faults.push(format!(
                "places beside {w} a next version that is the version it serves"
            ));
        }
        // A next version in the form of an earlier one is placed beside,
        // and tried, only when that form no longer renders the template it
        // served with, as after a charter change: only the keeper, which
        // renders, can tell, and a version beside serves nobody untried.
        let shared = entry.shared_differs(&form);
        if !shared.is_empty() {
            faults.push(format!(
                "places beside {w} a next version with another {}: every version of an agent shares them, and its sessions are keyed by them",
                shared.join(", ")
            ));
        }
        return (faults, true);
    }
    if was.same_version(&entry.form()) {
        if name(entry) != name(was) {
            faults.push(format!(
                "places {w} again under another version name than {}: a version keeps its name while it lives",
                name(was).map(|n| n.to_string()).unwrap_or_default()
            ));
        }
        earlier_stay(&mut faults);
        if entry.next.is_some() && entry.next != was.next {
            faults.push(format!(
                "places {w} again and changes its next version in the same change"
            ));
        }
        return (faults, false);
    }
    if let Some(back) = was.earlier_of(&entry.form()) {
        let mut earlier: Vec<_> = was
            .earlier
            .iter()
            .filter(|e| e.name != back.name)
            .cloned()
            .collect();
        earlier.extend(was.as_version().ok());
        if name(entry).as_ref() != Some(&back.name)
            || entry.unrecorded().earlier != earlier
            || entry.next.is_some()
        {
            faults.push(format!(
                "places {w} back on its earlier version {} other than as it goes back: that version keeps its name, the version that served joins the earlier ones, and no next version is left",
                back.name
            ));
        }
        return (faults, false);
    }
    faults.push(format!(
        "places {w} again with another {} than it was placed with, which is a new version: a new version is placed beside the one that serves, as its next version, and serves new sessions once its trial passes and, when the agent has scenarios, once they kept it",
        was.new_version(&entry.form()).join(", ")
    ));
    (faults, false)
}

/// What a trial's entry may not be. Tenir places one for an agent that is
/// only declared, to run its draft once before it is proposed, and no
/// person approves it, so it runs small and closed: it serves nobody and
/// holds nothing of the team's, no caller, no tenant source and no model;
/// one session at most and one at once, at the charter's draft allocation
/// whatever the declaration asks; of the hosts, only those the charter
/// already lets the team reach, and no repository or other agent. Its image
/// is pinned by digest and staged in the charter's registry: on a cluster
/// whose charter names none, no trial is placed. It is placed only for a team the charter lets run agents and
/// whose objects are on the platform already, an agent of it placed, since
/// a trial asks ops for nothing; and never over an accepted or placed agent
/// of the same name, whose new versions are tried beside it.
fn trial_faults(
    entry: &tenir_record::platform::PlacedAgent,
    was: Option<&tenir_record::platform::PlacedAgent>,
    before: Option<&tenir_record::platform::Platform>,
    head: &Snapshot,
    charter: Option<&tenir_record::charter::Charter>,
) -> Vec<String> {
    let w = &entry.workload;
    let mut faults = Vec::new();
    // `trial` names the declaration's pull request, and a pull request's
    // number is at least 1.
    if entry.trial == Some(0) {
        faults.push(format!(
            "places a trial of {w} for the declaration 0, which no pull request is numbered"
        ));
    }
    if was.is_some_and(|was| was.trial.is_none()) {
        faults.push(format!(
            "places a trial of {w} over the placed agent: a placed agent's new version is tried beside it, as its next version, once it is accepted"
        ));
    }
    // The declaration a trial runs is an open pull request, which the gate
    // does not read: the record holds no file of the agent while it is
    // tried. The gate refuses every change that leaves a workload's file
    // only declared ("not ready to accept"), its scenarios' included, so a
    // record holds such a file only where a change went in past the gate.
    // A file of the same name that the record holds is one the trial must
    // not run over: a task's, or an accepted agent's. The check of the
    // image against a declared agent's file is for a record that went
    // past the gate that way, and is kept for it.
    let declared = match head.workload(w.team.as_str(), w.name.as_str()) {
        None => None,
        Some(dir) if !dir.workload.workload_type.has_sessions() => {
            faults.push(format!(
                "places a trial of {w}, whose file in the record is not an agent's: a trial runs a declared agent's image"
            ));
            None
        }
        Some(dir) if dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared => {
            faults.push(format!(
                "places a trial of {w}, which is accepted: Tenir tries an agent before it is proposed, and places an accepted one as it was accepted"
            ));
            None
        }
        Some(dir) => Some(&dir.workload),
    };
    if !before.is_some_and(|b| {
        b.agents
            .iter()
            .any(|a| a.workload.team == w.team && a.trial.is_none())
    }) {
        faults.push(format!(
            "places a trial of {w} for a team with no agent placed: a trial runs only where {}'s objects are on the platform already, since it asks ops for nothing",
            w.team
        ));
    }
    let serve = &entry.serve;
    if !serve.callers.is_empty() || !serve.tenants_from.is_empty() {
        faults.push(format!(
            "places a trial of {w} with callers: a trial's entry names none, and only the team's trial account reaches it, on the candidate route"
        ));
    }
    if serve.sessions_max() != 1 || entry.allocation.at_once != 1 {
        faults.push(format!(
            "places a trial of {w} with {} sessions and {} at once: a trial runs one session",
            serve.sessions_max(),
            entry.allocation.at_once
        ));
    }
    if entry.reach.model.is_some() {
        faults.push(format!(
            "places a trial of {w} that reaches a model: a trial runs without the team's credential, which comes with the accepted agent"
        ));
    }
    if !entry.reach.models.is_empty() {
        faults.push(format!(
            "places a trial of {w} that reaches models of the platform: a trial calls none"
        ));
    }
    if !entry.reach.repositories.is_empty() || !entry.reach.agents.is_empty() {
        faults.push(format!(
            "places a trial of {w} that reaches repositories or other agents: a trial reaches neither"
        ));
    }
    if entry.image.digest().is_none() {
        faults.push(format!(
            "places a trial of {w} with an image that is not pinned by its digest"
        ));
    }
    match charter {
        None => faults.push(format!(
            "places a trial of {w} on a cluster that has no charter"
        )),
        Some(charter) => {
            if !charter.may_run.iter().any(|m| m.kind.has_sessions()) {
                faults.push(format!(
                    "places a trial of {w}: the charter does not allow agents (mayRun has no type agent)"
                ));
            }
            // A trial runs a team member's declaration.
            if !charter.people.teams.contains_key(&w.team) {
                faults.push(format!(
                    "places a trial of {w} for {}, a team the charter does not name: a trial runs a declaration of a member of the team",
                    w.team
                ));
            }
            match charter.draft_allocation() {
                Some(draft)
                    if draft.cpu == entry.allocation.cpu
                        && draft.memory == entry.allocation.memory => {}
                Some(draft) => faults.push(format!(
                    "places a trial of {w} at {} CPU and {}: a trial runs at the charter's draft allocation, {} CPU and {}, whatever the declaration asks",
                    entry.allocation.cpu, entry.allocation.memory, draft.cpu, draft.memory
                )),
                None => faults.push(format!(
                    "places a trial of {w}: the charter has no draft allocation, the size a trial runs at"
                )),
            }
            let reach = charter.reach.get(&w.team);
            let outside: Vec<&str> = entry
                .reach
                .hosts
                .iter()
                .filter(|h| !reach.is_some_and(|r| r.hosts.contains(h)))
                .map(|h| h.as_str())
                .collect();
            if !outside.is_empty() {
                faults.push(format!(
                    "places a trial of {w} that reaches {}, which the charter does not let {} reach: a trial reaches only hosts it does",
                    outside.join(", "),
                    w.team
                ));
            }
            match charter.registry() {
                Some(registry) => {
                    let under = format!("{}/", registry.wraps().as_str().trim_end_matches('/'));
                    if !entry.image.as_str().starts_with(&under) {
                        faults.push(format!(
                            "places a trial of {w} with the image {}, which is not staged under {}",
                            entry.image,
                            registry.wraps()
                        ));
                    } else if entry.image.name()[under.len()..].contains('/') {
                        // The stage writes an image directly under the
                        // registry's path, at the last part of its name.
                        faults.push(format!(
                            "places a trial of {w} with the image {}, which is not directly under {}: Tenir stages an image there, at the last part of its declared name",
                            entry.image,
                            registry.wraps()
                        ));
                    } else if let Some(declared) = declared.and_then(|d| d.image.as_ref()) {
                        // The stage copies the declared image, for the
                        // nodes' architecture, to the registry under the
                        // last part of its name, by that image's digest.
                        // That digest is the declared one only where the
                        // declaration pins a single image: a tag, or an
                        // index's digest, gives the gate, which reads no
                        // registry, nothing to compare it with.
                        let last = declared.name().rsplit('/').next().unwrap_or_default();
                        let staged = format!("{under}{last}");
                        if entry.image.name() != staged {
                            faults.push(format!(
                                "places a trial of {w} with the image {}, which is not its declared image {} as Tenir stages it, at {staged}: a trial runs the declared agent's own image",
                                entry.image, declared
                            ));
                        }
                    }
                }
                // No person approves a trial, so the image it runs comes
                // from the registry the charter names, where Tenir staged
                // it, and from nowhere else.
                None => faults.push(format!(
                    "places a trial of {w} on a cluster whose charter names no registry: a trial runs only an image Tenir staged in the charter's registry"
                )),
            }
        }
    }
    faults
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tenir_record::Snapshot;
    use tenir_record::platform::{Placed, PlacedAgent};
    use tenir_record::values::{ImageRef, WorkloadRef};

    use super::placements;
    use crate::change::{Change, changes};

    const HELPER: &str = "ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9";

    fn lab() -> tenir_record::Name {
        tenir_record::Name::new("lab").unwrap()
    }

    /// The record of `fixtures/records/trees/agents-placed`, with `agents`
    /// placed as their accepted files say, each changed by `edit`.
    fn record(agents: &[&str], edit: &dyn Fn(&mut PlacedAgent)) -> Snapshot {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents-placed");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let entries: Vec<PlacedAgent> = agents
            .iter()
            .map(|name| {
                let w = WorkloadRef::parse(name).unwrap();
                let mut entry = PlacedAgent::of(&w, &record.workloads[&w].workload, None).unwrap();
                edit(&mut entry);
                entry
            })
            .collect();
        record.platforms.get_mut(&lab()).unwrap().agents = entries;
        record
    }

    fn same(_: &mut PlacedAgent) {}

    /// The record with release-helper only declared, its file reduced to
    /// what an owner declares, and the platform's agents growth/notes,
    /// placed, and `entries`.
    fn declared_with(entries: Vec<PlacedAgent>) -> Snapshot {
        let mut record = record(&["growth/notes"], &same);
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        let dir = record.workloads.get_mut(&w).unwrap();
        dir.workload.allocation = None;
        let agents = &mut record.platforms.get_mut(&lab()).unwrap().agents;
        agents.extend(entries);
        agents.sort_by(|a, b| a.workload.cmp(&b.workload));
        record
    }

    /// A trial's entry for release-helper, as Tenir makes it: no caller,
    /// one session at the draft allocation, no model, no repository or
    /// agent, only the hosts the charter lets growth reach, its image under
    /// the charter's registry.
    fn trial_entry() -> PlacedAgent {
        let accepted = record(&["growth/release-helper"], &same);
        let mut entry = accepted.platforms[&lab()].agents[0].clone();
        entry.serve.callers.clear();
        entry.serve.tenants_from.clear();
        entry.serve.sessions = Some(tenir_record::workload::Sessions {
            max: Some(1),
            expire_after: None,
        });
        entry.allocation = tenir_record::workload::WorkloadAllocation {
            cpu: tenir_record::values::Quantity::parse("1").unwrap(),
            memory: tenir_record::values::Quantity::parse("2Gi").unwrap(),
            at_once: 1,
        };
        entry.reach = tenir_record::workload::WorkloadReach {
            hosts: vec![tenir_record::values::Host::parse("api.github.com").unwrap()],
            ..Default::default()
        };
        entry.trial = Some(7);
        entry
    }

    #[test]
    fn a_trial_s_entry_serves_nobody_runs_one_session_and_reaches_no_model() {
        let base = declared_with(Vec::new());
        let head = declared_with(vec![trial_entry()]);
        assert!(
            placements(&base, &head).is_empty(),
            "{:#?}",
            placements(&base, &head)
        );
        // The team has its objects: the trial brings no team, and is Tenir's
        // alone where the charter lets it place a workload alone.
        let seen = changes(&base, &head);
        assert!(
            seen.iter().any(|c| matches!(c,
                Change::WorkloadPlaced { workload, new_team: false, .. }
                    if workload.to_string() == "growth/release-helper")),
            "{seen:#?}"
        );
        type Edit<'a> = &'a dyn Fn(&mut PlacedAgent);
        let wrongs: [(Edit, &str); 8] = [
            (
                &|e| {
                    e.serve.callers =
                        vec![tenir_record::agent::Caller::parse("support/nightly-triage").unwrap()]
                },
                "with callers",
            ),
            (&|e| e.allocation.at_once = 2, "a trial runs one session"),
            (
                &|e| e.reach.model = Some(tenir_record::Name::new("growth-openai").unwrap()),
                "reaches a model",
            ),
            (
                &|e| {
                    e.image =
                        ImageRef::parse(&HELPER.replace("ghcr.io/acme/agents", "docker.io/acme"))
                            .unwrap()
                },
                "not staged under",
            ),
            // Any other size than the draft allocation, the declared one
            // or a larger one.
            (
                &|e| e.allocation.cpu = tenir_record::values::Quantity::parse("32").unwrap(),
                "a trial runs at the charter's draft allocation, 1 CPU and 2Gi",
            ),
            (
                &|e| e.allocation.memory = tenir_record::values::Quantity::parse("128Gi").unwrap(),
                "a trial runs at the charter's draft allocation",
            ),
            (
                &|e| {
                    e.reach
                        .hosts
                        .push(tenir_record::values::Host::parse("example.com").unwrap())
                },
                "reaches example.com, which the charter does not let growth reach",
            ),
            (
                &|e| e.reach.agents = vec![WorkloadRef::parse("claims/intake").unwrap()],
                "reaches repositories or other agents",
            ),
        ];
        for (edit, said) in wrongs {
            let mut entry = trial_entry();
            edit(&mut entry);
            let errors = placements(&base, &declared_with(vec![entry]));
            assert_eq!(errors.len(), 1, "{errors:#?}");
            assert!(errors[0].message.contains(said), "{errors:#?}");
        }
        // A team with no agent placed: its first agent's trial would bring
        // its objects, which a trial never asks ops for.
        let mut bare = base.clone();
        bare.platforms.get_mut(&lab()).unwrap().agents.clear();
        let mut alone = head.clone();
        alone
            .platforms
            .get_mut(&lab())
            .unwrap()
            .agents
            .retain(|a| a.trial.is_some());
        let errors = placements(&bare, &alone);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(
            errors[0].message.contains("a team with no agent placed"),
            "{errors:#?}"
        );
    }

    #[test]
    fn no_trial_over_an_accepted_or_placed_agent_and_the_accepted_one_is_placed_over_its_trial() {
        // Over an accepted file: refused.
        let accepted = record(&[], &same);
        let mut head = accepted.clone();
        head.platforms.get_mut(&lab()).unwrap().agents = vec![trial_entry()];
        let errors = placements(&accepted, &head);
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("which is accepted")),
            "{errors:#?}"
        );
        // Over a placed agent: refused.
        let placed = record(&["growth/release-helper"], &same);
        let mut over = placed.clone();
        over.platforms.get_mut(&lab()).unwrap().agents = vec![trial_entry()];
        let errors = placements(&placed, &over);
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("over the placed agent")),
            "{errors:#?}"
        );
        // The accepted agent placed over its trial's entry is a first
        // placement, held to its accepted file, with the mark, and its team
        // is not new.
        let mut tried = accepted.clone();
        tried.platforms.get_mut(&lab()).unwrap().agents = vec![trial_entry()];
        let first = record(&["growth/release-helper"], &marked);
        assert!(
            placements(&tried, &first).is_empty(),
            "{:#?}",
            placements(&tried, &first)
        );
        assert_eq!(
            faults(&tried, &placed),
            [
                "places growth/release-helper for the first time without the mark trying: an agent's first placement is tried before it serves, and lets no caller in until its trial passes"
            ]
        );
        let seen = changes(&tried, &placed);
        assert!(
            !seen
                .iter()
                .any(|c| matches!(c, Change::WorkloadPlaced { new_team: true, .. })),
            "{seen:#?}"
        );
    }

    #[test]
    fn an_agent_is_placed_as_it_was_accepted_and_the_gate_sees_the_placement() {
        let none = record(&[], &same);
        let helper = record(&["growth/release-helper"], &same);
        assert!(placements(&none, &record(&["growth/release-helper"], &marked)).is_empty());
        let seen = changes(&none, &helper);
        assert!(
            seen.iter().any(|c| matches!(c,
                Change::WorkloadPlaced { workload, new_team: true, .. }
                    if workload.to_string() == "growth/release-helper")),
            "{seen:#?}"
        );
        // A second agent of the team: its team is not new.
        let both = record(&["growth/notes", "growth/release-helper"], &same);
        let notes_marked = record(&["growth/notes", "growth/release-helper"], &|e| {
            e.trying = e.workload.name.as_str() == "notes";
        });
        assert!(placements(&helper, &notes_marked).is_empty());
        let seen = changes(&helper, &both);
        assert!(
            seen.iter().any(|c| matches!(c,
                Change::WorkloadPlaced { workload, new_team: false, .. }
                    if workload.to_string() == "growth/notes")),
            "{seen:#?}"
        );
        // And taken off again.
        let seen = changes(&both, &helper);
        assert!(
            seen.iter()
                .any(|c| matches!(c, Change::WorkloadUnplaced { .. }))
        );
    }

    #[test]
    fn a_placement_is_held_to_every_field_of_the_accepted_file() {
        let none = record(&[], &same);
        // The image alone, a field alone, and both together.
        let image = |e: &mut PlacedAgent| {
            e.image = ImageRef::parse(&HELPER.replace("4be1", "5be1")).unwrap();
        };
        let callers = |e: &mut PlacedAgent| e.serve.callers.clear();
        let both = |e: &mut PlacedAgent| {
            image(e);
            e.allocation.at_once += 1;
            e.reach.hosts.clear();
            e.keep = None;
        };
        for (edit, fields) in [
            (&image as &dyn Fn(&mut PlacedAgent), "image"),
            (&callers, "serve"),
            (&both, "image, keep, reach, allocation"),
        ] {
            let head = record(&["growth/release-helper"], &|e| {
                edit(e);
                marked(e);
            });
            let errors = placements(&none, &head);
            assert_eq!(errors.len(), 1, "{errors:#?}");
            assert_eq!(
                errors[0].message,
                format!(
                    "places growth/release-helper with another {fields} than its accepted file"
                )
            );
        }
        // A workload the record does not hold.
        let mut missing = record(&["growth/release-helper"], &same);
        missing.platforms.get_mut(&lab()).unwrap().agents[0].workload =
            WorkloadRef::parse("growth/gone").unwrap();
        assert!(
            placements(&none, &missing)[0]
                .message
                .contains("does not hold")
        );
        // An entry the change leaves alone is not judged again: an owner's
        // later edit waits in the record.
        let other = record(&["growth/release-helper"], &image);
        assert!(placements(&other, &other).is_empty());
    }

    /// An agent placed again: the keeper's entry for a
    /// change that is no new version passes, as the accepted file now is;
    /// an entry that is a new version of the placed one is refused, though
    /// it is the accepted file; an entry that is not the accepted file is
    /// refused as before.
    #[test]
    fn an_agent_placed_again_is_held_to_its_accepted_file_and_to_its_version() {
        use tenir_record::agent::Caller;
        use tenir_record::workload::Workload;

        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        // Placed with two callers.
        let mut base = record(&["growth/release-helper"], &same);
        let bot = Caller::parse("pod:helpdesk/bot").unwrap();
        let file = &mut base.workloads.get_mut(&w).unwrap().workload;
        file.serve.as_mut().unwrap().callers.push(bot.clone());
        let file = file.clone();
        base.platforms.get_mut(&lab()).unwrap().agents =
            vec![PlacedAgent::of(&w, &file, None).unwrap()];
        // The head: the accepted file as `edit` makes it, and the entry
        // made from it.
        let again = |edit: &dyn Fn(&mut Workload)| -> Snapshot {
            let mut head = base.clone();
            let file = &mut head.workloads.get_mut(&w).unwrap().workload;
            edit(file);
            let entry = PlacedAgent::of(&w, file, None).unwrap();
            head.platforms.get_mut(&lab()).unwrap().agents = vec![entry];
            head
        };
        for (what, edit) in [
            (
                "a dropped caller",
                &(|f: &mut Workload| {
                    f.serve
                        .as_mut()
                        .unwrap()
                        .callers
                        .retain(|c| c.to_string() != "pod:helpdesk/bot")
                }) as &dyn Fn(&mut Workload),
            ),
            ("an added caller", &|f: &mut Workload| {
                f.serve
                    .as_mut()
                    .unwrap()
                    .callers
                    .push(Caller::parse("pod:helpdesk/ops").unwrap());
            }),
            ("a narrowed reach", &|f: &mut Workload| {
                f.reach.hosts.clear()
            }),
            ("a lowered atOnce", &|f: &mut Workload| {
                f.allocation.as_mut().unwrap().at_once = 4;
            }),
        ] {
            let head = again(edit);
            assert_ne!(head.platforms, base.platforms, "{what}");
            let errors = placements(&base, &head);
            assert!(errors.is_empty(), "{what}: {errors:#?}");
            assert!(
                changes(&base, &head).iter().any(|c| matches!(c,
                    Change::WorkloadReplaced { workload, .. } if *workload == w)),
                "{what}"
            );
        }
        // A new version, as the accepted file now says.
        for (edit, fields) in [
            (
                &(|f: &mut Workload| {
                    f.image = Some(ImageRef::parse(&HELPER.replace("4be1", "5be1")).unwrap());
                    f.reach.hosts.clear();
                }) as &dyn Fn(&mut Workload),
                "image",
            ),
            (
                &|f: &mut Workload| {
                    f.allocation.as_mut().unwrap().cpu =
                        tenir_record::values::Quantity::parse("750m").unwrap();
                },
                "allocation.cpu",
            ),
            // Another model's credential can set another variable in the
            // actor template, under the same version's name.
            (
                &|f: &mut Workload| {
                    f.reach.model = Some(tenir_record::Name::new("another-model").unwrap());
                },
                "reach.model",
            ),
        ] {
            let errors = placements(&base, &again(edit));
            assert_eq!(errors.len(), 1, "{errors:#?}");
            assert_eq!(
                errors[0].message,
                format!(
                    "places growth/release-helper again with another {fields} than it was placed with, which is a new version: a new version is placed beside the one that serves, as its next version, and serves new sessions once its trial passes and, when the agent has scenarios, once they kept it"
                )
            );
        }
        // An entry placed again with a caller its accepted file lacks.
        let mut head = base.clone();
        head.platforms.get_mut(&lab()).unwrap().agents[0]
            .serve
            .callers
            .retain(|c| *c != bot);
        let errors = placements(&base, &head);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert_eq!(
            errors[0].message,
            "places growth/release-helper with another serve than its accepted file"
        );
    }

    fn marked(e: &mut PlacedAgent) {
        e.trying = true;
    }

    /// `record` with release-helper's accepted file naming another image,
    /// and its entries made by `edit` from that file.
    fn new_image(agents: &[&str], edit: &dyn Fn(&mut PlacedAgent)) -> Snapshot {
        let other = ImageRef::parse(&HELPER.replace("4be1", "5be1")).unwrap();
        let mut record = record(&[], &same);
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        record.workloads.get_mut(&w).unwrap().workload.image = Some(other);
        let entries = agents
            .iter()
            .map(|name| {
                let w = WorkloadRef::parse(name).unwrap();
                let mut entry = PlacedAgent::of(&w, &record.workloads[&w].workload, None).unwrap();
                edit(&mut entry);
                entry
            })
            .collect();
        record.platforms.get_mut(&lab()).unwrap().agents = entries;
        record
    }

    /// The messages of `placements(base, head)`.
    fn faults(base: &Snapshot, head: &Snapshot) -> Vec<String> {
        placements(base, head)
            .into_iter()
            .map(|e| e.message)
            .collect()
    }

    /// An agent tried before it serves carries the mark `trying` from its
    /// first placement: held to its accepted file as any placement. The
    /// mark goes alone, in a change that is Tenir's own, of no class of the
    /// charter's; it never comes onto an agent that serves.
    #[test]
    fn the_mark_goes_alone_and_never_comes_onto_an_agent_that_serves() {
        let none = record(&[], &same);
        let tried = record(&["growth/release-helper"], &marked);
        let serving = record(&["growth/release-helper"], &same);
        assert!(placements(&none, &tried).is_empty());
        assert!(
            changes(&none, &tried)
                .iter()
                .any(|c| matches!(c, Change::WorkloadPlaced { new_team: true, .. })),
            "a first placement with the mark is of the class it is without"
        );
        // Only the mark goes: allowed, and seen as the callers let in, not
        // as a placement again.
        assert!(placements(&tried, &serving).is_empty());
        let seen = changes(&tried, &serving);
        assert_eq!(
            seen.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["agent growth/release-helper lets its callers in on lab"]
        );
        let classified = crate::classify::classify(&seen, &NoPacks);
        assert_eq!(classified.len(), 1);
        assert!(
            matches!(
                classified[0].subject,
                crate::classify::Subject::PlatformNote { .. }
            ) && classified[0].class.is_none(),
            "{:?}",
            classified[0].subject
        );
        // The mark and anything else: refused, the time of its placement
        // included.
        let later = record(&["growth/release-helper"], &|e| {
            e.placed_at =
                Some(tenir_record::values::Timestamp::parse("2026-12-16T00:00:00Z").unwrap());
        });
        assert_eq!(
            faults(&tried, &later),
            [
                "lets growth/release-helper's callers in and changes its placedAt too: the change that lets an agent tried before it serves take its callers takes the mark trying off, and nothing else"
            ]
        );
        // The mark onto an agent that serves: refused.
        assert_eq!(
            faults(&serving, &tried),
            [
                "places growth/release-helper to be tried again, and it serves its callers: an agent is tried before it serves, on its first placement, and not once it serves"
            ]
        );
    }

    /// A new version is placed over an agent tried before it serves, which
    /// keeps the mark: nobody was served. Over an agent that serves, or as
    /// the change that lets the callers in, it is refused.
    #[test]
    fn a_new_image_is_placed_over_an_entry_with_the_mark_and_keeps_it() {
        let tried = record(&["growth/release-helper"], &marked);
        let serving = record(&["growth/release-helper"], &same);
        let again = new_image(&["growth/release-helper"], &marked);
        assert!(
            placements(&tried, &again).is_empty(),
            "{:#?}",
            placements(&tried, &again)
        );
        // Without the mark it would let the callers in to an image never
        // tried.
        let unmarked = new_image(&["growth/release-helper"], &same);
        let errors = faults(&tried, &unmarked);
        assert!(
            errors.iter().any(|e| e.contains("which is a new version")),
            "{errors:#?}"
        );
        assert!(
            errors.iter().any(|e| e
                .starts_with("lets growth/release-helper's callers in and changes its image too")),
            "{errors:#?}"
        );
        // Over an agent that serves: a new version in place is refused; it
        // is placed beside it instead.
        let errors = faults(&serving, &unmarked);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].contains("which is a new version"), "{errors:#?}");
    }

    /// A new version of an agent that serves is placed beside it, as its
    /// next version, held to the accepted file; once tried, the next
    /// version becomes the version new sessions get by a change of Tenir's
    /// own, of no class of the charter's, that changes nothing else; an
    /// earlier version goes alone, also Tenir's own; and an earlier
    /// version's form accepted again serves again, without a trial. The
    /// version that serves cannot be swapped in place, a next version that
    /// is not the accepted file is refused, and so is one that changes what
    /// every version shares. Fails when any of these rules is taken out.
    #[test]
    fn a_new_version_is_placed_beside_switched_to_and_its_earlier_one_dropped() {
        use crate::classify::{Subject, classify};
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        let serving = record(&["growth/release-helper"], &same);
        let entry = serving.platforms[&lab()].agents[0].clone();
        let accepted_new = new_image(&[], &same);
        let file = accepted_new.workloads[&w].workload.clone();
        let with = |base: &Snapshot, entry: PlacedAgent| {
            let mut head = base.clone();
            head.platforms.get_mut(&lab()).unwrap().agents = vec![entry];
            head
        };
        let notes = |base: &Snapshot, head: &Snapshot| -> Vec<(String, bool)> {
            classify(&changes(base, head), &NoPacks)
                .into_iter()
                .filter(|c| !matches!(c.subject, Subject::Workload { .. }))
                .map(|c| {
                    (
                        c.change.to_string(),
                        matches!(c.subject, Subject::PlatformNote { .. }) && c.class.is_none(),
                    )
                })
                .collect()
        };

        // Beside: the version that serves stays, the next is the file.
        let beside_entry = entry.beside(&w, &file).unwrap();
        let beside = with(&accepted_new, beside_entry.clone());
        let base = with(&accepted_new, entry.clone());
        assert_eq!(faults(&base, &beside), Vec::<String>::new());
        assert_eq!(
            notes(&base, &beside),
            [(
                "workload growth/release-helper replaced on lab: next".to_owned(),
                false
            )],
            "placing beside is a placement again, of the charter's class"
        );
        // A next version that is not the accepted file.
        let mut wrong = beside_entry.clone();
        wrong.next.as_mut().unwrap().allocation.at_once = 3;
        let errors = faults(&base, &with(&accepted_new, wrong));
        assert!(
            errors.iter().any(
                |e| e.contains("a next version with another allocation than its accepted file")
            ),
            "{errors:#?}"
        );
        // A next version with another per.
        let mut per = accepted_new.clone();
        let tenant = &mut per.workloads.get_mut(&w).unwrap().workload;
        tenant.serve.as_mut().unwrap().per = tenir_record::agent::Per::Tenant;
        let tenant = tenant.clone();
        let errors = faults(
            &with(&per, entry.clone()),
            &with(&per, entry.beside(&w, &tenant).unwrap()),
        );
        assert!(
            errors.iter().any(|e| e.contains("serve.per")),
            "{errors:#?}"
        );
        // Swapped in place: refused, as before.
        let swapped = PlacedAgent::of(&w, &file, entry.placed_at).unwrap();
        let errors = faults(&base, &with(&accepted_new, swapped.clone()));
        assert!(
            errors.iter().any(|e| e.contains(
                "which is a new version: a new version is placed beside the one that serves"
            )),
            "{errors:#?}"
        );

        // The switch: Tenir's own, nothing else.
        let switched_entry = beside_entry.switched().unwrap().unwrap();
        let switched = with(&accepted_new, switched_entry.clone());
        assert_eq!(faults(&beside, &switched), Vec::<String>::new());
        assert_eq!(
            notes(&beside, &switched),
            [(
                format!(
                    "agent growth/release-helper gives new sessions its version {} on lab",
                    switched_entry.version_name().unwrap()
                ),
                true
            )]
        );
        // A switch while the accepted file is no longer the next version.
        let errors = faults(
            &with(&serving, beside_entry.clone()),
            &with(&serving, switched_entry.clone()),
        );
        assert!(
            errors.iter().any(|e| e.contains("than its accepted file")),
            "{errors:#?}"
        );
        // The switch with anything else: no switch, and refused.
        let mut more = switched_entry.clone();
        more.earlier.clear();
        let errors = faults(&beside, &with(&accepted_new, more));
        assert!(!errors.is_empty());

        // An earlier version goes alone: Tenir's own.
        let old = entry.version_name().unwrap();
        let dropped = with(&accepted_new, switched_entry.dropped(&old).unwrap());
        assert_eq!(faults(&switched, &dropped), Vec::<String>::new());
        assert_eq!(
            notes(&switched, &dropped),
            [(
                format!("agent growth/release-helper drops its version {old} on lab"),
                true
            )]
        );

        // Back: the first form accepted again serves again, no trial.
        let back_entry = switched_entry.back_to(&w, &entry.form()).unwrap().unwrap();
        let back = with(&serving, back_entry);
        let before_back = with(&serving, switched_entry.clone());
        assert_eq!(faults(&before_back, &back), Vec::<String>::new());
        let mut renamed = back.clone();
        renamed.platforms.get_mut(&lab()).unwrap().agents[0].version =
            Some(tenir_record::Name::new("v00000000").unwrap());
        let errors = faults(&before_back, &renamed);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("other than as it goes back")),
            "{errors:#?}"
        );
    }

    /// An agent tried before it serves, and a trial's entry, come off at
    /// once; an agent that serves does not, until retiring is built.
    #[test]
    fn only_an_agent_that_never_served_comes_off() {
        let none = record(&[], &same);
        let tried = record(&["growth/release-helper"], &marked);
        let serving = record(&["growth/release-helper"], &same);
        assert!(placements(&tried, &none).is_empty());
        assert_eq!(
            faults(&serving, &none),
            [
                "takes growth/release-helper off, which serves its callers: until retiring is built, a placed agent comes off only while it is tried before it serves"
            ]
        );
        let trial = declared_with(vec![trial_entry()]);
        assert!(placements(&trial, &declared_with(Vec::new())).is_empty());
    }

    /// No pack is asked for an agent's change.
    struct NoPacks;

    impl crate::classify::PackIndex for NoPacks {
        fn movement(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> (tenir_record::ChangeClass, tenir_record::UndoKind) {
            unreachable!()
        }
        fn install_undo(&self, _: &str) -> tenir_record::UndoKind {
            unreachable!()
        }
        fn removal_undo(&self, _: &str) -> tenir_record::UndoKind {
            unreachable!()
        }
        fn reconfiguration(
            &self,
            _: &str,
            _: &str,
        ) -> (tenir_record::ChangeClass, tenir_record::UndoKind) {
            unreachable!()
        }
        fn step(
            &self,
            _: &str,
            _: tenir_record::platform::Phase,
            _: &str,
        ) -> (tenir_record::ChangeClass, tenir_record::UndoKind) {
            unreachable!()
        }
        fn steps(&self, _: &str, _: tenir_record::platform::Phase) -> Vec<tenir_record::Name> {
            unreachable!()
        }
        fn settings_step(&self, _: &str) -> Option<tenir_record::Name> {
            unreachable!()
        }
    }

    /// A placed task of growth's, as the keeper places one.
    fn task() -> Placed {
        serde_saphyr::from_str(&format!(
            "workload: growth/triage\nimage: {HELPER}\noriginal: {HELPER}\ncommand: [python3]\nfinishWithin: 5m\nallocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n"
        ))
        .unwrap()
    }

    /// A team's first agent is of the class `team` though the team has a
    /// placed task, and its first task though it has a placed agent:
    /// each brings accounts and rights of its own.
    #[test]
    fn a_team_s_first_agent_and_its_first_task_each_bring_a_team() {
        let placed_new_team = |base: &Snapshot, head: &Snapshot, name: &str| -> bool {
            changes(base, head)
                .iter()
                .find_map(|c| match c {
                    Change::WorkloadPlaced {
                        workload, new_team, ..
                    } if workload.to_string() == name => Some(*new_team),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name} is placed"))
        };
        let with_task = |mut record: Snapshot| {
            record
                .platforms
                .get_mut(&lab())
                .unwrap()
                .workloads
                .push(task());
            record
        };
        // An agent after a task.
        let base = with_task(record(&[], &same));
        let head = with_task(record(&["growth/release-helper"], &same));
        assert!(placed_new_team(&base, &head, "growth/release-helper"));
        // A task after an agent.
        let base = record(&["growth/release-helper"], &same);
        let head = with_task(record(&["growth/release-helper"], &same));
        assert!(placed_new_team(&base, &head, "growth/triage"));
        // A second task beside a task is no new team, as before.
        let mut second = task();
        second.workload = WorkloadRef::parse("growth/triage-two").unwrap();
        let mut two = head.clone();
        two.platforms
            .get_mut(&lab())
            .unwrap()
            .workloads
            .push(second);
        assert!(!placed_new_team(&head, &two, "growth/triage-two"));
    }

    /// A placement is of an agent's accepted file: a file that is a task's
    /// is no agent's, and one that is only declared is not accepted, for
    /// any entry that is not a trial's.
    #[test]
    fn a_placement_is_of_an_accepted_file_that_is_an_agent_s() {
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        // The file is a task's.
        let base = record(&[], &same);
        let mut head = record(&["growth/release-helper"], &marked);
        head.workloads.get_mut(&w).unwrap().workload.workload_type =
            tenir_record::charter::WorkloadType::Task;
        assert_eq!(
            faults(&base, &head),
            ["places growth/release-helper as an agent, and its file is not one"]
        );
        // The file is only declared.
        let base = declared_with(Vec::new());
        let entry = record(&["growth/release-helper"], &marked).platforms[&lab()].agents[0].clone();
        let errors = faults(&base, &declared_with(vec![entry]));
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(
            errors[0].starts_with("places growth/release-helper, which is not accepted: it lacks"),
            "{errors:#?}"
        );
    }

    /// A trial runs only where the charter lets it: its image is pinned by
    /// its digest, the cluster has a charter that lets agents run and has a
    /// draft allocation, the size a trial runs at.
    #[test]
    fn a_trial_needs_a_digest_and_a_charter_that_lets_agents_run_at_a_draft_allocation() {
        use tenir_record::charter::WorkloadType;
        let base = declared_with(Vec::new());
        let head = declared_with(vec![trial_entry()]);
        assert!(faults(&base, &head).is_empty());
        let draft = tenir_record::Name::new("draft").unwrap();
        type Edit<'a> = &'a dyn Fn(&mut Snapshot, &mut PlacedAgent);
        let wrongs: [(Edit, &str); 4] = [
            (
                &|_, e| {
                    e.image = ImageRef::parse("ghcr.io/acme/agents/release-helper:1.0.0").unwrap()
                },
                "places a trial of growth/release-helper with an image that is not pinned by its digest",
            ),
            (
                &|s, _| {
                    s.charters.remove(&lab());
                },
                "places a trial of growth/release-helper on a cluster that has no charter",
            ),
            (
                &|s, _| {
                    s.charters
                        .get_mut(&lab())
                        .unwrap()
                        .may_run
                        .retain(|m| m.kind != WorkloadType::Agent)
                },
                "the charter does not allow agents (mayRun has no type agent)",
            ),
            (
                &|s, _| {
                    s.charters
                        .get_mut(&lab())
                        .unwrap()
                        .allocations
                        .remove(&draft);
                },
                "the charter has no draft allocation, the size a trial runs at",
            ),
        ];
        for (edit, said) in wrongs {
            let mut head = declared_with(Vec::new());
            let mut entry = trial_entry();
            edit(&mut head, &mut entry);
            head.platforms.get_mut(&lab()).unwrap().agents.push(entry);
            let errors = faults(&base, &head);
            assert_eq!(errors.len(), 1, "{said}: {errors:#?}");
            assert!(errors[0].contains(said), "{errors:#?}");
        }
    }

    /// Of the rules of an agent's versions, those a next version in the
    /// form of the version that serves, a version that serves under another
    /// name, and a next version placed with another change each stand
    /// alone.
    #[test]
    fn a_version_that_serves_keeps_its_name_and_takes_a_next_version_by_itself() {
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        let base = record(&["growth/release-helper"], &same);
        let was = base.platforms[&lab()].agents[0].clone();
        let with = |entry: PlacedAgent| {
            let mut head = base.clone();
            head.platforms.get_mut(&lab()).unwrap().agents = vec![entry];
            head
        };
        // A next version in the form of the one that serves, named otherwise.
        let mut same_form = was.clone();
        same_form.version = Some(tenir_record::Name::new("again").unwrap());
        same_form.placed_at = None;
        let mut beside = was.clone();
        beside.next = Some(Box::new(same_form));
        assert_eq!(
            faults(&base, &with(beside)),
            ["places beside growth/release-helper a next version that is the version it serves"]
        );
        // The version that serves, in its form, under another name.
        let mut renamed = was.clone();
        renamed.version = Some(tenir_record::Name::new("renamed").unwrap());
        assert_eq!(
            faults(&base, &with(renamed)),
            [format!(
                "places growth/release-helper again under another version name than {}: a version keeps its name while it lives",
                was.version_name().unwrap()
            )]
        );
        // A next version, and a caller let in, in one change.
        let mut head = base.clone();
        let file = &mut head.workloads.get_mut(&w).unwrap().workload;
        file.serve
            .as_mut()
            .unwrap()
            .callers
            .push(tenir_record::agent::Caller::parse("pod:helpdesk/bot").unwrap());
        let mut entry = PlacedAgent::of(&w, file, was.placed_at).unwrap();
        let mut next = entry.clone();
        next.image = ImageRef::parse(&HELPER.replace("4be1", "5be1")).unwrap();
        next.placed_at = None;
        entry.next = Some(Box::new(next));
        head.platforms.get_mut(&lab()).unwrap().agents = vec![entry];
        assert_eq!(
            faults(&base, &head),
            ["places growth/release-helper again and changes its next version in the same change"]
        );
    }

    /// `record` under a charter that names no registry, neither as
    /// `registry` nor as `mustReuse.registry`.
    fn without_registry(mut record: Snapshot) -> Snapshot {
        let charter = record.charters.get_mut(&lab()).unwrap();
        charter.registry = None;
        charter.must_reuse.registry = None;
        record
    }

    /// A trial runs only an image staged in the charter's registry: on a
    /// cluster whose charter names none, its entry is refused, whatever
    /// image it names, and nothing else of it is.
    #[test]
    fn no_trial_where_the_charter_names_no_registry() {
        let base = without_registry(declared_with(Vec::new()));
        let head = without_registry(declared_with(vec![trial_entry()]));
        assert_eq!(
            faults(&base, &head),
            [
                "places a trial of growth/release-helper on a cluster whose charter names no registry: a trial runs only an image Tenir staged in the charter's registry"
            ]
        );
        // Its entry still comes off.
        assert_eq!(faults(&head, &base), Vec::<String>::new());
    }

    /// `record` with release-helper's file changed by `edit`.
    fn helper_file(
        mut record: Snapshot,
        edit: &dyn Fn(&mut tenir_record::workload::Workload),
    ) -> Snapshot {
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        edit(&mut record.workloads.get_mut(&w).unwrap().workload);
        record
    }

    /// A trial runs a declared agent's image. While it is tried, the
    /// declaration is an open pull request and the record holds no file of
    /// the agent, which the gate cannot read: the trial passes on its own
    /// form. A file of the same name in the record that is a task's is
    /// refused, as an accepted agent's is; and where the record holds the
    /// declared agent's file, the trial's image is that file's image as the
    /// stage names it: under the charter's registry, at the last part of
    /// the declared name, whatever tag or digest it was declared by.
    #[test]
    fn a_trial_is_held_to_the_declared_agent_the_record_holds() {
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        let base = declared_with(Vec::new());
        let head = declared_with(vec![trial_entry()]);
        // No file: the declaration is a pull request of its own.
        let mut unheld = (base.clone(), head.clone());
        unheld.0.workloads.remove(&w);
        unheld.1.workloads.remove(&w);
        assert_eq!(faults(&unheld.0, &unheld.1), Vec::<String>::new());
        // A task's file.
        let task = |f: &mut tenir_record::workload::Workload| {
            f.workload_type = tenir_record::charter::WorkloadType::Task;
        };
        assert_eq!(
            faults(
                &helper_file(base.clone(), &task),
                &helper_file(head.clone(), &task)
            ),
            [
                "places a trial of growth/release-helper, whose file in the record is not an agent's: a trial runs a declared agent's image"
            ]
        );
        // The declared image by a tag, or by another digest, stages to the
        // same name: the trial passes.
        for declared in [
            "ghcr.io/acme/release-helper:1.4",
            "docker.io/acme/tools/release-helper@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        ] {
            let image = |f: &mut tenir_record::workload::Workload| {
                f.image = Some(ImageRef::parse(declared).unwrap());
            };
            assert_eq!(
                faults(
                    &helper_file(base.clone(), &image),
                    &helper_file(head.clone(), &image)
                ),
                Vec::<String>::new(),
                "{declared}"
            );
        }
        // Another declared image: refused.
        let other = |f: &mut tenir_record::workload::Workload| {
            f.image = Some(ImageRef::parse("ghcr.io/acme/notes:1.0").unwrap());
        };
        assert_eq!(
            faults(
                &helper_file(base.clone(), &other),
                &helper_file(head.clone(), &other)
            ),
            [format!(
                "places a trial of growth/release-helper with the image {HELPER}, which is not its declared image ghcr.io/acme/notes:1.0 as Tenir stages it, at ghcr.io/acme/agents/notes: a trial runs the declared agent's own image"
            )]
        );
    }

    /// The stage writes an image directly under the charter's registry
    /// path, at the last part of its name: a trial's image deeper under it
    /// is refused, whether the record holds a file of the agent or not.
    #[test]
    fn a_trial_s_image_is_directly_under_the_registry() {
        let w = WorkloadRef::parse("growth/release-helper").unwrap();
        let deeper = HELPER.replace("agents/release-helper", "agents/growth/release-helper");
        let mut entry = trial_entry();
        entry.image = ImageRef::parse(&deeper).unwrap();
        let said = format!(
            "places a trial of growth/release-helper with the image {deeper}, which is not directly under ghcr.io/acme/agents: Tenir stages an image there, at the last part of its declared name"
        );
        let base = declared_with(Vec::new());
        let head = declared_with(vec![entry]);
        assert_eq!(faults(&base, &head), std::slice::from_ref(&said));
        let mut unheld = (base, head);
        unheld.0.workloads.remove(&w);
        unheld.1.workloads.remove(&w);
        assert_eq!(faults(&unheld.0, &unheld.1), [said]);
    }

    /// A trial's entry names a pull request, numbered from 1, and a team
    /// the charter names: a trial runs a member's declaration.
    #[test]
    fn a_trial_names_a_pull_request_and_a_team_of_the_charter() {
        let base = declared_with(Vec::new());
        let mut zero = trial_entry();
        zero.trial = Some(0);
        assert_eq!(
            faults(&base, &declared_with(vec![zero])),
            [
                "places a trial of growth/release-helper for the declaration 0, which no pull request is numbered"
            ]
        );
        // growth's members gone from the charter, its placed agent kept.
        let unnamed = |mut record: Snapshot| {
            let charter = record.charters.get_mut(&lab()).unwrap();
            charter
                .people
                .teams
                .remove(&tenir_record::Name::new("growth").unwrap());
            record
        };
        assert_eq!(
            faults(&unnamed(base), &unnamed(declared_with(vec![trial_entry()]))),
            [
                "places a trial of growth/release-helper for growth, a team the charter does not name: a trial runs a declaration of a member of the team"
            ]
        );
    }
}
