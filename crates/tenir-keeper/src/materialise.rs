// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Materialising: once an accepted workload has merged, Tenir places it on
//! the platform as a change of its own. The image is wrapped again, which
//! gives the same digest as the trial's, and `platform.yaml` gains the
//! workload as accepted, with its wrapped image and command, together with
//! everything that renders from it. A workload that is no longer accepted
//! comes off the same way. The gate checks that what is placed is what was
//! accepted; a new team waits for ops unless the charter says otherwise.

use crate::branch::Branch;
use std::collections::BTreeMap;
use tenir_githost::{GitHost, NewChange};
use tenir_record::charter::WorkloadType;

use tenir_record::platform::{Placed, PlacedAgent, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{Name, Snapshot};

use crate::trial::{Trials, Wrap};
use crate::{Error, Status, execute};

/// Whether the record accepts the workload of `dir` on the platform as a
/// task: one that is more than declared. A placed task that the record does
/// not accept comes off, in a change of its own.
pub fn accepts(dir: &WorkloadDir) -> bool {
    dir.workload.workload_type.has_runs()
        && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// Whether the record accepts the workload of `dir` as an agent: one that is
/// more than declared.
pub fn accepts_agent(dir: &WorkloadDir) -> bool {
    dir.workload.workload_type.has_sessions()
        && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// What a change that places a new version beside an agent that serves
/// says of what comes next.
pub const BESIDE_WORDS: &str = "The new version serves no caller yet: the file under `apps/` names its template beside the one that serves, and lists the team's trial account among the callers, which the team's session driver admits on a candidate route alone. Once this merges and the door serves the file, Tenir tries the new version through its candidate route, as an agent is tried before it first serves; an agent with scenarios then proves it with them, each run a fresh session of the new version through the same route, and writes the verdict by a change it merges alone. Once its trial and its proof pass, Tenir makes the new version the one new sessions get, by a change of its own that it merges alone.";

/// What the status of an agent says, and the comment on the pull request
/// that brought the change, when the version that serves would carry the
/// "move everyone" mark beside live versions that keep other directories:
/// the agent's file cannot hold both, so Tenir places nothing. `entry` is
/// the entry Tenir would place.
pub fn held_beside_words(entry: &PlacedAgent, how: How) -> String {
    let serving = entry
        .version_name()
        .map(|n| n.to_string())
        .unwrap_or_default();
    let next = entry
        .next
        .as_deref()
        .and_then(|n| n.version_name().ok())
        .map(|n| n.to_string());
    let apart: Vec<String> = entry
        .kept_apart()
        .iter()
        .map(|(name, dirs)| format!("{name}, which keeps {}", none_or(&dirs.join(", "))))
        .collect();
    let earlier: Vec<String> = entry
        .kept_apart()
        .iter()
        .filter(|(name, _)| Some(name.to_string()) != next)
        .map(|(name, _)| name.to_string())
        .collect();
    let own = none_or(&entry.kept_dirs().join(", "));
    let mut ways = vec![match &next {
        Some(_) => format!(
            "accept first a change of the agent's file that is {serving} without moveEveryone, which Tenir places again at once, then the new version; or accept the new version keeping {own}"
        ),
        None => "accept the change without moveEveryone".to_owned(),
    }];
    if !earlier.is_empty() {
        ways.push(format!(
            "or wait until the last session of {} ends: Tenir then drops that version and goes on",
            earlier.join(" and ")
        ));
    }
    format!(
        "{HELD}: {serving}, {}, is marked moveEveryone and keeps {own}, and the agent's file holds a version marked to move everyone only beside versions that keep the same directories, while {} would be live beside it, so Tenir places nothing. Ways on: {}",
        match how {
            How::Beside => "the version that serves",
            How::Again => "the version that serves, as Tenir would place it again",
            How::Back => "the earlier version that would serve new sessions again",
        },
        apart.join(" and "),
        ways.join("; ")
    )
}

/// The first words of the status of an agent whose new version Tenir holds
/// back because of a "move everyone" mark.
pub const HELD: &str = "its change is held back";

fn none_or(dirs: &str) -> String {
    if dirs.is_empty() {
        "no directory".to_owned()
    } else {
        dirs.to_owned()
    }
}

/// The title of the change that places a new version beside an agent.
pub fn beside_title(workload: &WorkloadRef, cluster: &Name) -> String {
    format!("Place {workload}'s new version beside it on {cluster}")
}

/// The title of the change that gives new sessions an agent's earlier
/// version `version` again.
pub fn back_title(workload: &WorkloadRef, version: &str, cluster: &Name) -> String {
    format!("Give new sessions of {workload} its version {version} again on {cluster}")
}

/// What the status of a placed agent says of a new version until it serves:
/// [`agent_change`] says which part of the change makes it one.
pub const NEW_VERSION_BESIDE: &str = "Tenir places it beside the version that serves, tries it before it serves anyone and, when the agent has scenarios, proves it with them, then gives it to new sessions by a change of its own; until then new sessions get the version that serves, and every session stays on the version it runs";

/// What the status of a placed agent says of the accepted file that differs
/// from its entry, by the record's own rule ([`PlacedAgent::same_version`]):
/// a change that is no new version is placed again; a new version is placed
/// beside the one that serves, or, when it is an earlier version, serves
/// again; one that changes what every version shares waits whole.
pub fn agent_change(placed: &PlacedAgent, accepted: &Workload) -> String {
    let version = placed.new_version(accepted);
    let rest = placed.besides_new_version(accepted);
    let shared = placed.shared_differs(accepted);
    if !shared.is_empty() {
        return shared_waits(&shared);
    }
    if let Some(back) = placed.earlier_of(accepted) {
        return format!(
            "its accepted file is again its earlier version {}, which served and which sessions are still on: Tenir makes it the version new sessions get again, without a new trial",
            back.name
        );
    }
    match (version.is_empty(), rest.is_empty()) {
        (true, _) => format!(
            "its change of {} is no new version, so Tenir places it again; until that placement merges and the door serves it, the agent serves as it was placed before, with the callers, reach and atOnce placed then{}",
            rest.join(", "),
            lowered_at_once(placed, accepted)
        ),
        (false, true) => format!(
            "its change of {} is a new version: {NEW_VERSION_BESIDE}",
            version.join(", ")
        ),
        (false, false) => format!(
            "its change of {} is a new version, and its change of {}, which alone would be none, comes with it, since no half of an accepted file is placed: {NEW_VERSION_BESIDE}, with the callers, reach and atOnce placed then",
            version.join(", "),
            rest.join(", ")
        ),
    }
}

/// What a status adds when a change placed again lowers `atOnce`: once it
/// holds, the session driver refuses every new session while as many run
/// as the lower `atOnce` allows, and nothing in this release ends a
/// session, so the count does not fall by itself.
fn lowered_at_once(placed: &PlacedAgent, accepted: &Workload) -> String {
    match accepted.allocation.as_ref().map(|a| a.at_once) {
        Some(lower) if lower < placed.allocation.at_once => format!(
            "; once it holds, every new session is refused, with 503, while {lower} or more sessions run, until their count falls below {lower}, and nothing ends a session yet"
        ),
        _ => String::new(),
    }
}

/// What the status of a placed agent says when the record no longer accepts
/// it as an agent: until retiring is built, it stays placed.
pub const REMOVAL_WAITS: &str =
    "its removal waits for retiring to be built, so the agent stays placed as it was accepted";

/// Whether the placed agent is the accepted file: everything of it that
/// renders, which the entry holds.
pub fn agent_placed_as_accepted(placed: &PlacedAgent, accepted: &Workload) -> bool {
    placed.differs(accepted).is_empty()
}

/// The components that an agent needs on the platform before it is placed:
/// Agent Substrate, the worker pool and the door, by pack, with how the
/// status names each.
const AGENTS_NEED: [(&str, &str); 3] = [
    ("agent-substrate", "Agent Substrate"),
    ("worker-pool", "the worker pool"),
    ("door", "the door"),
];

/// The changes of the plan that are still to come, by pack, with what each
/// is: one that ops declined and that the plan still asks, one
/// that waits, or a component the plan holds, with why. An agent is not
/// placed while one of the components it needs has one.
pub fn pending(
    record: &Snapshot,
    cluster: &Name,
    plan: &crate::plan::Plan,
) -> BTreeMap<String, String> {
    let mut pending = plan.held.clone();
    for settings in &plan.settings {
        let declined = execute::declined(record, cluster, &settings.stem());
        pending.insert(
            settings.component.pack.to_string(),
            if declined {
                "ops declined a change of its settings, which the plan still asks".to_owned()
            } else {
                "a change of its settings waits".to_owned()
            },
        );
    }
    for planned in &plan.components {
        let what = format!("{:?}", planned.phase).to_lowercase();
        let declined = execute::declined(record, cluster, &execute::stem(planned));
        pending
            .entry(planned.component.pack.to_string())
            .or_insert_with(|| {
                if declined {
                    format!("ops declined its {what}, which the plan still asks")
                } else {
                    format!("its {what} waits")
                }
            });
    }
    pending
}

/// Why an accepted agent of `team` is not placed yet, if it waits: Tenir
/// places an agent only on a platform that can serve it, with Agent
/// Substrate, the team's atespace and its session driver as editor, the
/// worker pool and the door installed, none declined and none waiting.
/// `pending` is what [`pending`] gives.
pub fn agent_waits(
    platform: &Platform,
    pending: &BTreeMap<String, String>,
    team: &Name,
) -> Option<String> {
    if let Some(why) = platform_waits(platform, pending) {
        return Some(why);
    }
    for (pack, _) in AGENTS_NEED {
        let Some(component) = platform.components.iter().find(|c| c.pack.as_str() == pack) else {
            continue;
        };
        if pack == "agent-substrate" {
            let teams = match component.parameters.get("agentTeams") {
                Some(tenir_record::platform::Parameter::Text(t)) => t.as_str(),
                _ => "",
            };
            if !teams.split(',').any(|t| t.trim() == team.as_str()) {
                return Some(format!(
                    "it waits for Agent Substrate's settings to give {team} its atespace, with its session driver as editor"
                ));
            }
        }
    }
    None
}

/// What an accepted agent says while the draft version its trial ran is
/// still on the platform.
pub const TRIAL_WAITS: &str = "it waits until the draft version its trial ran is taken off";

/// Why the platform cannot serve agents yet, whatever their team, if it
/// cannot: Agent Substrate, the worker pool and the door are installed,
/// none declined and none waiting. `pending` is what [`pending`] gives.
pub fn platform_waits(platform: &Platform, pending: &BTreeMap<String, String>) -> Option<String> {
    for (pack, what) in AGENTS_NEED {
        let component = platform.components.iter().find(|c| c.pack.as_str() == pack);
        if component.is_some_and(|c| c.change.is_some()) {
            return Some(format!("it waits for the change of {what} under way"));
        }
        if let Some(why) = pending.get(pack) {
            return Some(format!("it waits for {what}: {why}"));
        }
        if component.is_none() {
            return Some(format!("it waits for {what} to be installed"));
        }
    }
    None
}

/// Whether the placed entry is the accepted file.
pub fn placed_as_accepted(placed: &Placed, accepted: &Workload) -> bool {
    Some(&placed.original) == accepted.image.as_ref()
        && placed.schedule == accepted.run.schedule
        && Some(&placed.finish_within) == accepted.run.finish_within.as_ref()
        && Some(&placed.allocation) == accepted.allocation.as_ref()
        && placed.reach == accepted.reach
}

/// The entry for an accepted workload with its wrapped image and command.
pub fn entry(
    workload: &WorkloadRef,
    accepted: &Workload,
    wrapped: &tenir_oci::Wrapped,
    at: tenir_record::values::Timestamp,
) -> Result<Placed, String> {
    Ok(Placed {
        placed_at: Some(at),
        paused: false,
        next: None,
        workload: workload.clone(),
        image: ImageRef::parse(&wrapped.wrapped)?,
        original: accepted
            .image
            .clone()
            .ok_or("an accepted workload names its image")?,
        command: wrapped.inspection.argv(),
        schedule: accepted.run.schedule.clone(),
        finish_within: accepted
            .run
            .finish_within
            .clone()
            .ok_or("an accepted workload has a finish time")?,
        allocation: accepted
            .allocation
            .clone()
            .ok_or("an accepted workload has an allocation")?,
        reach: accepted.reach.clone(),
    })
}

/// The branch of the change that places `accepted`, the file of `workload`:
/// one for each image. A model names none ([`crate::model::place::branch`]).
pub fn branch(branch_prefix: &str, workload: &WorkloadRef, accepted: &Workload) -> String {
    let Some(image) = &accepted.image else {
        return crate::model::place::branch(branch_prefix, workload, accepted);
    };
    format!(
        "{branch_prefix}place/{}/{}-{}",
        workload.team,
        workload.name,
        short(image)
    )
}

/// The branch of the change that places `entry` again over the placed
/// agent: `place-again/<team>/<agent>-<hash>`, one for each entry, so that
/// a change a person closed does not hold back a later one, and none is the
/// branch of the agent's first placement, which merged. The hash is of the
/// entry, its image included, with the lists `keep.files` and
/// `serve.tenantsFrom` sorted and without repeats. The name reads as every branch about one
/// workload does, `<kind>/<team>/<workload>-<suffix>`, so the keeper's
/// clean-up of its leftover changes finds the agent it places.
pub(crate) fn again_branch(branch_prefix: &str, entry: &PlacedAgent) -> String {
    use sha2::{Digest, Sha256};
    // The lists the record compares as sets are hashed as sets: a file that
    // only lists them in another order keeps the branch of a change that is
    // open, which would else be closed as overtaken and opened again.
    let mut form = PlacedAgent {
        placed_at: None,
        ..entry.clone()
    };
    form.serve.tenants_from.sort();
    form.serve.tenants_from.dedup();
    if let Some(keep) = form.keep.as_mut() {
        keep.files.sort();
        keep.files.dedup();
    }
    let bytes = serde_json::to_vec(&form).unwrap_or_default();
    let hex: String = Sha256::digest(&bytes)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!(
        "{branch_prefix}place-again/{}/{}-{hex}",
        entry.workload.team, entry.workload.name
    )
}

/// What the record leads to for a placed agent whose accepted file is `file`.
pub enum PlaceAgain {
    /// The entry is the accepted file: nothing to place.
    AsAccepted,
    /// The accepted file is the next version placed beside the one that
    /// serves: its trial decides (`crate::serving_trial`).
    Beside,
    /// The change cannot be placed beside the version that serves: it waits
    /// whole, and the words say why.
    Waits(String),
    /// The entry to place, or why none can be made, and how it is placed.
    Place(Result<Box<PlacedAgent>, String>, How),
}

/// How an entry is placed over a placed agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// As its accepted file, which is no new version of it: its sessions
    /// stay on the version they run.
    Again,
    /// With the accepted file, a new version, beside the version that
    /// serves, to be tried before it serves anyone.
    Beside,
    /// With the accepted file, an earlier version that served, as the one
    /// new sessions get again, without a trial.
    Back,
}

/// What a status says of a change of a placed agent that every version of
/// it shares, `fields`.
pub fn shared_waits(fields: &[&str]) -> String {
    format!(
        "its change of {} cannot be placed beside the version that serves: every version of an agent shares them, and its running sessions are keyed by them, so the agent stays placed as it was accepted before; it waits for retiring to be built",
        fields.join(", ")
    )
}

/// The one place that says which change places a placed agent again, and
/// with which entry. The keeper opens a placement again from this, and
/// [`overtaken_again`] judges an open one by it. If they read the record by
/// two rules, the keeper opens a change and closes it as overtaken on every
/// tick, as it did on a real cluster before #311 was fixed (a change it
/// closed itself reads as free, so it opens again at once).
///
/// An agent that serves gets a new version beside it, as its next version,
/// over any next version it had; the next version's own change of anything
/// else is placed over it again. A file that is the version that serves, or
/// one of its earlier versions, takes the next version off. An earlier
/// version comes back as the version new sessions get without a trial.
pub fn place_again(
    placed: &PlacedAgent,
    workload: &WorkloadRef,
    file: &Workload,
    charter: Option<&tenir_record::Charter>,
) -> PlaceAgain {
    if agent_placed_as_accepted(placed, file) && placed.next.is_none() {
        return PlaceAgain::AsAccepted;
    }
    // An agent placed again keeps the time it was first placed: its
    // sessions run on as they were. One still tried before it serves has
    // served nobody, so any change of it is placed over its entry, a new
    // version too, and it is tried again: it keeps the mark.
    if placed.trying {
        return PlaceAgain::Place(
            PlacedAgent::of(workload, file, placed.placed_at).map(|entry| {
                Box::new(PlacedAgent {
                    trying: true,
                    ..entry
                })
            }),
            How::Again,
        );
    }
    if placed.same_version(file) {
        return PlaceAgain::Place(
            PlacedAgent::of(workload, file, placed.placed_at).map(|entry| {
                Box::new(PlacedAgent {
                    version: placed.version.clone(),
                    earlier: placed.earlier.clone(),
                    ..entry
                })
            }),
            How::Again,
        );
    }
    if let Some(next) = placed.next.as_deref()
        && next.same_version(file)
    {
        if agent_placed_as_accepted(next, file) {
            return PlaceAgain::Beside;
        }
        return PlaceAgain::Place(placed.beside(workload, file).map(Box::new), How::Beside);
    }
    let shared = placed.shared_differs(file);
    if !shared.is_empty() {
        return PlaceAgain::Waits(shared_waits(&shared));
    }
    // An earlier version serves again without a trial only while its form
    // still renders the template it served with: a charter change can
    // render it otherwise, and that template never served.
    if let Some(back) = placed.back_to(workload, file)
        && still_renders(placed, file, charter)
    {
        return PlaceAgain::Place(
            back.map(|entry| {
                Box::new(entry.recording(charter.and_then(|c| serving_template(placed, c))))
            }),
            How::Back,
        );
    }
    PlaceAgain::Place(placed.beside(workload, file).map(Box::new), How::Beside)
}

/// The name of the template that `placed`'s own version renders with
/// `charter`: what a version records when it stops serving new sessions.
pub fn serving_template(placed: &PlacedAgent, charter: &tenir_record::Charter) -> Option<String> {
    let name = placed.version_name().ok()?;
    let file = tenir_packs::render::agent::placed_agent_file(placed, charter).ok()?;
    file.template_of(&name).map(|t| t.name.clone())
}

/// Whether the earlier version of `placed` that `file` is still renders the
/// template it recorded when it stopped serving new sessions. A version that
/// recorded none, or a charter that is not there, is taken as it is.
fn still_renders(
    placed: &PlacedAgent,
    file: &Workload,
    charter: Option<&tenir_record::Charter>,
) -> bool {
    let (Some(back), Some(charter)) = (placed.earlier_of(file), charter) else {
        return true;
    };
    let Some(recorded) = &back.template else {
        return true;
    };
    let Ok(entry) = PlacedAgent::of(&placed.workload, file, None) else {
        return false;
    };
    let entry = PlacedAgent {
        version: Some(back.name.clone()),
        ..entry
    };
    serving_template(&entry, charter).as_ref() == Some(recorded)
}

/// The branch of the change that places `entry` over a placed agent, `how`:
/// for a next version placed beside, the branch of the next version's own
/// entry, which stays while the earlier versions change; for the others,
/// the entry's.
pub(crate) fn place_branch(branch_prefix: &str, entry: &PlacedAgent, how: How) -> String {
    match (how, entry.next.as_deref()) {
        (How::Beside, Some(next)) => again_branch(branch_prefix, next),
        _ => again_branch(branch_prefix, entry),
    }
}

/// The agent that `branch`, a change of Tenir's that places one again,
/// places, when the record no longer leads to that change: the agent's
/// accepted file changed again since it opened, so that it would place a
/// file that is no longer the accepted one, or the agent is placed as its
/// file is now, or its change is a new version now. The keeper's clean-up
/// of its leftover changes closes such a change, as it closes any other
/// that the record no longer leads to, and the same tick opens the one the
/// record leads to now, if any: one change at a time places the agent
/// again, as its file now is.
pub fn overtaken_again(
    record: &Snapshot,
    cluster: &Name,
    branch_prefix: &str,
    branch: &str,
) -> Option<WorkloadRef> {
    let rest = branch.strip_prefix(branch_prefix)?;
    if !rest.starts_with("place-again/") {
        return None;
    }
    let workload = crate::leftover::named_workload(rest)?;
    let leads_to = record
        .platforms
        .get(cluster)
        .and_then(|p| p.agents.iter().find(|a| a.workload == workload))
        .and_then(|placed| {
            let file = &record
                .workloads
                .get(&workload)
                .filter(|dir| accepts_agent(dir))?
                .workload;
            match place_again(placed, &workload, file, record.charters.get(cluster)) {
                PlaceAgain::Place(Ok(entry), how) => Some(place_branch(branch_prefix, &entry, how)),
                _ => None,
            }
        });
    (leads_to.as_deref() != Some(branch)).then_some(workload)
}

fn short(image: &ImageRef) -> String {
    let digest = image.digest().unwrap_or_default();
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    hex[..hex.len().min(12)].to_owned()
}

/// Why a task is not placed on a platform without AX, by what the keeper
/// does about AX: the start of every such status.
pub const AX_ABSENT: &str =
    "the platform has no AX, which every task runs on, so it is not wrapped or placed";

/// Why no image is wrapped while AX is at a version this release does not pin:
/// AX's server and its runner come from one commit. Nor while the platform
/// has no AX at all: before AX's install has merged, on a platform built
/// for agents before its first task, or after a failed install was undone.
/// A task placed then would render a platform file that the keeper's own
/// render refuses. The status says what comes of AX: its install, which the
/// keeper proposes; ops' answer to the decision its failed check opened; or
/// ops' leaving it out at this version.
fn ax_waits(
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    packs: &tenir_packs::Index,
) -> Option<String> {
    let pinned = packs.get("ax")?.pin.version();
    let Some(ax) = platform.components.iter().find(|c| c.pack.as_str() == "ax") else {
        let next = if execute::held_back(record, cluster, "ax") {
            "AX's install waits for ops' answer to the decision its failed check opened: retry installs it again".to_owned()
        } else if execute::left(record, cluster, "ax", pinned) {
            format!(
                "ops left AX {pinned} out after its install failed: it is placed once they install AX again"
            )
        } else {
            "the keeper proposes AX's install first, and places it once AX is installed".to_owned()
        };
        return Some(format!("{AX_ABSENT}: {next}"));
    };
    (ax.version != pinned).then(|| {
        format!(
            "AX is at {}, and this release wraps images for {pinned}: it is placed once AX has moved",
            ax.version
        )
    })
}

/// The next placement change, or nothing to place. A workload whose image
/// cannot be wrapped, or an agent that waits or cannot be rendered, does not
/// hold back the others: its failure is the answer only when nothing else
/// moves. A placement that a person closed is kept in `closed`.
///
/// `pending` is what [`pending`] gives for the plan. `said` gets, for each
/// agent that is not placed as accepted, why: the status of that agent.
///
/// A placed agent whose accepted file differs from its entry in nothing that
/// makes a new version, by [`PlacedAgent::same_version`], is placed again
/// as the file is now, as a first placement is: its callers, its reach and
/// its `atOnce` then take effect. A new version, or a change that holds one,
/// is placed beside the version that serves, whole, as its next version,
/// and an earlier version's form accepted again serves again
/// ([`place_again`]). A placed agent is not taken off until retiring is
/// built.
#[allow(clippy::too_many_arguments)]
pub async fn materialise<H: GitHost + Sync>(
    host: &H,
    trials: &dyn Trials,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    packs: &tenir_packs::Index,
    branch_prefix: &str,
    closed: &crate::branch::Closed,
    pending: &BTreeMap<String, String>,
    said: &mut BTreeMap<WorkloadRef, String>,
) -> Result<Option<Status>, Error> {
    let accepted: Vec<(&WorkloadRef, &Workload)> = record
        .workloads
        .iter()
        .filter(|(_, dir)| match dir.workload.workload_type {
            WorkloadType::Task => accepts(dir),
            WorkloadType::Agent => accepts_agent(dir),
            // The keeper places neither yet.
            WorkloadType::Model | WorkloadType::Service => false,
        })
        .map(|(w, dir)| (w, &dir.workload))
        .collect();
    let mut failed = None;
    // A placed agent that waits, for versions or for retiring, says so in
    // its own status. It is the keeper's answer only when nothing else
    // failed, so that a task's failure still shows.
    let mut waits = None;
    // A placed agent that the record no longer accepts as an agent stays.
    // A trial's entry is no accepted agent: it comes off once its trial is
    // read, or its declaration is closed or accepted (`crate::agent_trial`).
    // One still tried before it serves comes off at once
    // (`crate::serving_trial`).
    for placed in platform
        .agents
        .iter()
        .filter(|p| p.trial.is_none() && !p.trying)
    {
        if !accepted
            .iter()
            .any(|(w, f)| **w == placed.workload && f.workload_type.has_sessions())
        {
            said.insert(placed.workload.clone(), REMOVAL_WAITS.to_owned());
            waits.get_or_insert(Status::Materialising {
                workload: placed.workload.to_string(),
                why: REMOVAL_WAITS.to_owned(),
            });
        }
    }
    let charter = record.charters.get(cluster);
    let agents_allowed = charter.is_some_and(|c| c.may_run.iter().any(|m| m.kind.has_sessions()));
    // An entry already placed that no longer renders stops every change of
    // the platform until it is mended: the failure is that
    // agent's, and an agent still to place waits for it.
    let mut unrendered: Option<(WorkloadRef, String)> = None;
    for (workload, file) in &accepted {
        // Only a model names no image, and Tenir places none yet.
        let Some(image) = &file.image else {
            continue;
        };
        let is_agent = match file.workload_type {
            WorkloadType::Agent => true,
            WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => false,
        };
        if is_agent {
            // An accepted agent's trial's entry is no placement of it.
            let again = platform
                .agents
                .iter()
                .find(|p| &p.workload == *workload && p.trial.is_none());
            let mut again_entry = None;
            let mut how = How::Again;
            if let Some(placed) = again {
                match place_again(placed, workload, file, charter) {
                    // Its next version beside: its trial decides, and says
                    // what it does (`crate::serving_trial`).
                    PlaceAgain::AsAccepted | PlaceAgain::Beside => continue,
                    PlaceAgain::Place(entry, placed_how) => {
                        again_entry = Some(entry);
                        how = placed_how;
                    }
                    PlaceAgain::Waits(why) => {
                        // What another agent's trial found of this one stays.
                        said.entry((*workload).clone())
                            .or_insert_with(|| why.clone());
                        waits.get_or_insert(Status::Materialising {
                            workload: workload.to_string(),
                            why,
                        });
                        continue;
                    }
                }
                // Placed again below, as a first placement is, by the same
                // rules: as the file, beside, or back.
            }
            // The draft version of its trial comes off first, in a change of
            // its own: the accepted agent is placed after it.
            if again.is_none()
                && platform
                    .agents
                    .iter()
                    .any(|p| &p.workload == *workload && p.trial.is_some())
            {
                said.insert((*workload).clone(), TRIAL_WAITS.to_owned());
                continue;
            }
            // A placed task whose file became an agent comes off as a task
            // first, below.
            if again.is_none() && platform.workloads.iter().any(|p| &p.workload == *workload) {
                continue;
            }
            let placing = if again.is_some() {
                "placed again"
            } else {
                "placed"
            };
            // The charter is checked where the platform is: an agent is not
            // placed while the charter does not allow agents, even on a
            // platform that a placed agent keeps able to serve it.
            if !agents_allowed {
                let why = format!(
                    "it is not {placing}: the charter does not allow agents (mayRun has no type agent)"
                );
                said.insert((*workload).clone(), why.clone());
                failed.get_or_insert(Status::Materialising {
                    workload: workload.to_string(),
                    why,
                });
                continue;
            }
            if let Some((broken, _)) = &unrendered {
                // The agent that does not render keeps its own error.
                if broken == *workload {
                    continue;
                }
                said.insert(
                    (*workload).clone(),
                    format!("it waits until the placed agent {broken} renders again: every change of the platform waits on it"),
                );
                continue;
            }
            if let Some(why) = agent_waits(platform, pending, &workload.team) {
                said.insert((*workload).clone(), why.clone());
                failed.get_or_insert(Status::Materialising {
                    workload: workload.to_string(),
                    why,
                });
                continue;
            }
            // An agent placed again keeps the time it was first placed: its
            // sessions run on as they were.
            // A first placement is tried before it serves: its entry
            // carries the mark until its trial passes.
            let entry = match again_entry.unwrap_or_else(|| {
                PlacedAgent::of(workload, file, Some(crate::now())).map(|entry| {
                    Box::new(PlacedAgent {
                        trying: true,
                        ..entry
                    })
                })
            }) {
                Ok(entry) => entry,
                Err(why) => {
                    said.insert((*workload).clone(), format!("it cannot be placed: {why}"));
                    failed.get_or_insert(Status::Materialising {
                        workload: workload.to_string(),
                        why,
                    });
                    continue;
                }
            };
            // A marked version that serves and a new version that keeps other
            // directories cannot be in one file: held, and said, with the
            // ways on; `crate::versions` says it once on the pull request
            // that brought the change.
            if !entry.kept_apart().is_empty() {
                let why = held_beside_words(&entry, how);
                said.insert((*workload).clone(), why.clone());
                waits.get_or_insert(Status::Materialising {
                    workload: workload.to_string(),
                    why,
                });
                continue;
            }
            let branch = match again {
                Some(_) => place_branch(branch_prefix, &entry, how),
                None => branch(branch_prefix, workload, file),
            };
            match closed.placement(host, &branch, workload).await? {
                Branch::Open(found) if again.is_some() => {
                    said.insert(
                        (*workload).clone(),
                        format!("Tenir places it again in #{}", found.change.number),
                    );
                    continue;
                }
                Branch::Closed(found) if again.is_some() => {
                    said.insert(
                        (*workload).clone(),
                        format!(
                            "#{0}, which places it again on {cluster}, was closed without a merge; to let Tenir go on, change the agent's file again, and Tenir places it again in a change of its own, or reopen #{0}, which was made on main as it was then and may no longer merge",
                            found.change.number
                        ),
                    );
                    continue;
                }
                Branch::Closed(_) | Branch::Open(_) => continue,
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            // Over an agent tried before it serves, its trial's Job was
            // ended first (`crate::serving_trial`): its sessions are the
            // trial's alone.
            let mut next = platform.clone();
            let fields = again.map(|placed| placed.differs(file).join(", "));
            let trying_again = again.is_some_and(|p| p.trying);
            match next.agents.iter_mut().find(|p| &p.workload == *workload) {
                Some(placed) => *placed = (*entry).clone(),
                None => {
                    next.agents.push((*entry).clone());
                    next.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
                }
            }
            // Rendered on trial: an agent that cannot be rendered costs
            // itself alone, says why, and the others go on.
            let files = match execute::platform_files(record, cluster, packs, &next) {
                Ok(files) => files,
                Err(why) => {
                    // The failure may be an agent's already placed, which
                    // `main` does not render either: it is that agent's, and
                    // this one waits for it. Where `main` renders, it is the
                    // entry being placed, and this agent's alone.
                    if let Some(broken) =
                        execute::unrendered_agent(record, cluster, packs, platform)
                    {
                        said.insert(
                            (*workload).clone(),
                            format!("it waits until the placed agent {broken} renders again: every change of the platform waits on it"),
                        );
                        said.insert(broken.clone(), why.clone());
                        // A failure recorded earlier in this pass, a
                        // task's too, stays the keeper's answer.
                        failed.get_or_insert(Status::Materialising {
                            workload: broken.to_string(),
                            why: why.clone(),
                        });
                        unrendered = Some((broken, why));
                        continue;
                    }
                    let why = format!("its placement cannot be rendered: {why}");
                    said.insert((*workload).clone(), why.clone());
                    failed.get_or_insert(Status::Materialising {
                        workload: workload.to_string(),
                        why,
                    });
                    continue;
                }
            };
            let version =
                |e: &PlacedAgent| e.version_name().map(|n| n.to_string()).unwrap_or_default();
            let (title, body) = match &fields {
                Some(_) if how == How::Beside => {
                    let next = entry.next.as_deref().unwrap_or(&entry);
                    (
                        beside_title(workload, cluster),
                        format!(
                            "Tenir places the agent `{workload}`'s new version {}, as it is now accepted, beside its version {}, which serves: `{}`, at {} CPU and {}. New sessions still get {}, and its sessions stay on the version they run. {BESIDE_WORDS}",
                            version(next),
                            version(&entry),
                            image,
                            next.allocation.cpu,
                            next.allocation.memory,
                            version(&entry),
                        ),
                    )
                }
                Some(_) if how == How::Back => (
                    back_title(workload, &version(&entry), cluster),
                    format!(
                        "The accepted file of `{workload}` is again its version {}, which served before and which sessions are still on, so Tenir makes it the version new sessions get again, as accepted, without a new trial. The version that served until now, {}, stays for its sessions; once Agent Substrate holds no actor on it, Tenir drops it. A next version placed beside, if any, goes: the accepted file is no longer it.",
                        version(&entry),
                        again.map(version).unwrap_or_default(),
                    ),
                ),
                Some(fields) if trying_again => (
                    format!("Place {workload} again on {cluster}"),
                    format!(
                        "Tenir places the agent `{workload}` again, as it is now accepted, over its entry, which is still tried before it serves: its change of {fields} is placed whole, a new version too, since it has served no caller, and its only sessions were its trial's. Its image is `{}`. {}",
                        image,
                        crate::serving_trial::PLACED_WORDS
                    ),
                ),
                Some(fields) => (
                    format!("Place {workload} again on {cluster}"),
                    format!(
                        "Tenir places the agent `{workload}` again, as it is now accepted. Its change of {fields} is no new version: its image `{}`, its ready path, its per and tenantsFrom, its limits, its kept directories and its model stay, so the template its sessions' actors name stays and its sessions stay on the version they run. Its file under `apps/` and the door's files under `system/` come with it; the team's session driver takes the new file at its next pass, and the agent's callers, reach and `atOnce` then hold for every request and every session.",
                        image
                    ),
                ),
                None => (
                    format!("Place {workload} on {cluster}"),
                    format!(
                        "Tenir places the agent `{workload}` as it was accepted: `{}`, which Agent Substrate runs as it is, one copy for each session. Its file under `apps/` and its team's session driver under `system/` come with it. {}",
                        image,
                        crate::serving_trial::PLACED_WORDS
                    ),
                ),
            };
            let change = crate::branch::open(
                host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body,
                    files,
                },
            )
            .await?;
            if fields.is_some() {
                said.insert(
                    (*workload).clone(),
                    format!("Tenir places it again in #{}", change.number),
                );
            }
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        // A placed agent whose file became a task stays as placed until
        // retiring is built, and the task waits for it.
        if platform.agents.iter().any(|p| &p.workload == *workload) {
            continue;
        }
        // Nothing is placed while a placed agent does not render.
        if unrendered.is_some() {
            continue;
        }
        let placed = platform.workloads.iter().find(|p| &p.workload == *workload);
        if placed.is_some_and(|p| {
            placed_as_accepted(p, file)
                || p.next
                    .as_deref()
                    .is_some_and(|n| placed_as_accepted(n, file))
        }) {
            continue;
        }
        let branch = branch(branch_prefix, workload, file);
        match closed.placement(host, &branch, workload).await? {
            // Declined for this image; a new image is a new change.
            Branch::Closed(_) => continue,
            // Under way: it waits for its gate.
            Branch::Open(_) => continue,
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        // An image wrapped for this release's AX does not run on another's.
        if let Some(why) = ax_waits(record, cluster, platform, packs) {
            failed.get_or_insert(Status::Materialising {
                workload: workload.to_string(),
                why,
            });
            continue;
        }
        let key = format!("{}.{}", workload.team, workload.name);
        let wrapped = match trials.wrap(&key, image.as_str(), record, cluster).await {
            Wrap::Running => {
                return Ok(Some(Status::Materialising {
                    workload: workload.to_string(),
                    why: "wrapping its image".into(),
                }));
            }
            Wrap::Failed(why) => {
                failed.get_or_insert(Status::Materialising {
                    workload: workload.to_string(),
                    why,
                });
                continue;
            }
            Wrap::Wrapped(wrapped) => wrapped,
        };
        let entry = entry(workload, file, &wrapped, crate::now()).map_err(Error::Change)?;
        // A version whose scenarios passed keeps running while the new one
        // is proven beside it.
        let beside = placed.is_some_and(|p| {
            record
                .workloads
                .get(*workload)
                .is_some_and(|d| !d.scenarios.is_empty())
                && crate::checks::scenario::passed(record, cluster, p) == Some(true)
        });
        let mut next = platform.clone();
        let (title, body) = if beside {
            if let Some(running) = next.workloads.iter_mut().find(|p| &p.workload == *workload) {
                running.next = Some(Box::new(entry));
            }
            (
                format!("Prove {workload}'s new version on {cluster}"),
                format!(
                    "`{workload}` has a new version: `{}` wrapped as `{}`. Tenir runs its scenarios beside the running version, which keeps running until they pass.",
                    image, wrapped.wrapped
                ),
            )
        } else {
            next.workloads.retain(|p| &p.workload != *workload);
            next.workloads.push(entry);
            next.workloads.sort_by(|a, b| a.workload.cmp(&b.workload));
            (
                format!("Place {workload} on {cluster}"),
                format!(
                    "Tenir places `{workload}` as it was accepted: `{}` wrapped as `{}`, running `{}`. Its objects under `system/`, `apps/` and `ax/` come with it.",
                    image,
                    wrapped.wrapped,
                    wrapped.inspection.argv().join(" ")
                ),
            )
        };
        let files =
            execute::platform_files(record, cluster, packs, &next).map_err(Error::Change)?;
        let change = crate::branch::open(
            host,
            NewChange {
                branch,
                title: title.clone(),
                body,
                files,
            },
        )
        .await?;
        trials.clean_wrap(&key).await;
        return Ok(Some(Status::Opened {
            change: change.number,
            title,
        }));
    }
    let failed = failed.or(waits);
    if unrendered.is_some() {
        return Ok(failed);
    }
    Ok(unplace(
        host,
        record,
        cluster,
        platform,
        packs,
        branch_prefix,
        closed,
    )
    .await?
    .or(failed))
}

/// Takes the first placed task that the record no longer accepts off the
/// platform, in a change of its own: nothing when there is none, or when
/// its change is open or a person closed it. Only a task comes off: a placed
/// agent stays until retiring is built. Its own step, so that it goes on
/// while a change that restarts the pool's workers waits for the drivers.
pub async fn unplace<H: GitHost + Sync>(
    host: &H,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    packs: &tenir_packs::Index,
    branch_prefix: &str,
    closed: &crate::branch::Closed,
) -> Result<Option<Status>, Error> {
    let gone: Vec<&WorkloadRef> = platform
        .workloads
        .iter()
        .map(|p| &p.workload)
        .filter(|w| !record.workloads.get(*w).is_some_and(accepts))
        .collect();
    let Some(first) = gone.first() else {
        return Ok(None);
    };
    let branch = format!("{branch_prefix}unplace/{}/{}", first.team, first.name);
    if matches!(
        closed.branch(host, &branch).await?,
        Branch::Open(_) | Branch::Closed(_)
    ) {
        return Ok(None);
    }
    let mut next = platform.clone();
    next.workloads.retain(|p| &p.workload != *first);
    let files = execute::platform_files(record, cluster, packs, &next).map_err(Error::Change)?;
    let title = format!("Take {first} off {cluster}");
    let change = crate::branch::open(
        host,
        NewChange {
            branch,
            title: title.clone(),
            body: format!(
                "`{first}` is no longer accepted, so Tenir takes its objects off the platform.",
            ),
            files,
        },
    )
    .await?;
    Ok(Some(Status::Opened {
        change: change.number,
        title,
    }))
}
