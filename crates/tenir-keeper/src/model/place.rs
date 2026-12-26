// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An accepted model on its way onto the platform, and off it.
//!
//! Each step is a change of Tenir's own to `platform.yaml`, which the gate
//! judges:
//!
//! 1. The model comes, with one version that answers nobody, as `fetching`
//!    where the charter keeps the files of models in volumes, and as `proving`
//!    where each copy of a server fetches them itself.
//! 2. Once every file is in the volume ([`super::fetching`]), that version
//!    goes to `proving`, and nothing else of the entry moves.
//! 3. A server that does not come up is taken down, and its team is asked how
//!    it goes on (`super::stopped`). What it waits for until then is
//!    `super::server`'s to say.
//! 4. A version whose server is ready is proven, and what comes of that opens
//!    it to its callers or stops it (`super::proving`).
//! 5. A file that asks for another version of a model that serves has it tried
//!    beside the one that does, and the callers move to it once it is proven
//!    (`super::beside`).
//! 6. A model that the record no longer accepts leaves, once no fetch of it
//!    is on the cluster. A note of it stays, for its callers to read.
//!
//! On each tick the keeper works out from the record and the cluster what
//! each model leads to now, and holds its open pull requests to that: one is
//! merged, built again on main, left to wait, or closed. A model that waits,
//! or that the gate refuses, holds up no other.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{ChangeStatus, Gate, GitHost, NewChange, Revision};
use tenir_packs::needs::MODEL_DOOR;
use tenir_packs::render::model;
use tenir_packs::render::model_door::{self, models_namespace, version_name};
use tenir_packs::render::model_proof::load::{proven, unprovable};
use tenir_record::agent::Caller;
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::model::{
    ModelPhase, ModelVersion, PlacedModel, RETIRED_DAYS, Step as SwitchStep,
};
use tenir_record::platform::{Phase, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{Date, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{ChangelogEntry, Decision, Id, Name, RecordPath, Snapshot};

use super::beside::{self, SWITCH, TRY, serves_beside, views};
use super::card::{Cannot, Longest, to_be_named};
use super::declared::{WAIT, is_accepted, others, some_download};
use super::fetching::{Files, Placing};
use super::held::{BACK, is_of_a_switch};
use super::on_cluster::{OnCluster, Server};
use super::proving;
use super::reads::{CannotRead, Cure, Wanted};
use super::scale::{self, SCALE};
use super::server::{At, Before, Fails, Of};
use super::size::choose;
use super::stopped::{self, Answer, BY_AN_EARLIER_FILE, Made};
use crate::branch::{self, Branch};
use crate::checks::waits::quote;
use crate::execute::{self, Checker};
use crate::for_models::acted;
use crate::in_turn::{May, Unpassed};
use crate::plan::{self, Part};
use crate::state::CardLine;
use crate::{Error, Keeper, RecordSource, Status};

/// The kinds of these changes, which their branches begin with. No task's and
/// no agent's begins so.
const PLACE: &str = "place-model/";
const FETCHED: &str = "fetched-model/";
const UNPLACE: &str = "unplace-model/";
const STOP: &str = "stop-model/";
pub(super) const START: &str = "start-model/";
pub(super) const PROVE: &str = "prove-model/";
pub(super) const ASK: &str = "ask-about-model/";

/// Whether `rest`, the name of a branch after Tenir's prefix, is of a change
/// that places a model, moves it on, stops or starts its server, holds its
/// proof or a question about that, tries another version of it, moves its
/// callers there or back, sets how many copies it has, or takes it off.
pub(crate) fn of_a_model(rest: &str) -> bool {
    [
        PLACE, FETCHED, UNPLACE, STOP, START, PROVE, ASK, TRY, SWITCH, SCALE, BACK,
    ]
    .iter()
    .any(|k| rest.starts_with(k))
}

/// Whether `rest` is of a change that holds the proof of a model on `cluster`,
/// or a question about that, or writes what scales one. Such a change may leave
/// the platform's own file as it is.
pub(crate) fn of_a_proof(rest: &str, cluster: &Name) -> bool {
    let kind = [PROVE, ASK, SCALE]
        .iter()
        .find_map(|k| rest.strip_prefix(k));
    let here = kind.and_then(|rest| rest.strip_prefix(cluster.as_str()));
    here.is_some_and(|rest| rest.starts_with('/'))
}

/// The branch of the change that places `accepted`, the file of `workload`:
/// one for each file, so that a placement that a person closed holds back no
/// later one.
pub fn branch(branch_prefix: &str, workload: &WorkloadRef, accepted: &Workload) -> String {
    format!("{branch_prefix}{PLACE}{workload}-{}", short(accepted))
}

/// The branch of the change that takes `placed` off the platform: one for
/// each entry, so that one that a person closed holds back no later one.
pub fn branch_off(branch_prefix: &str, placed: &PlacedModel) -> String {
    let workload = placed.workload();
    format!("{branch_prefix}{UNPLACE}{workload}-{}", short(placed))
}

/// The start of the hash of `of`, for the name of a branch.
pub(super) fn short(of: &impl serde::Serialize) -> String {
    let text = serde_json::to_string(of).unwrap_or_default();
    let hash = Sha256::digest(text.as_bytes());
    hash.iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether the record accepts the workload of `dir` as a model.
pub(crate) fn accepts(dir: &WorkloadDir) -> bool {
    dir.workload.workload_type == WorkloadType::Model && is_accepted(dir)
}

/// Whether `placed` is what its team accepted. Its GPUs and its longest call
/// are in no field of the entry's own, so they are held to its versions.
pub(super) fn as_accepted(placed: &PlacedModel, accepted: &Workload) -> bool {
    placed.differs(accepted).is_empty() && holds(placed, accepted)
}

/// The part of [`as_accepted`] that is in the versions of `placed`.
fn holds(placed: &PlacedModel, accepted: &Workload) -> bool {
    let Some(model) = &accepted.model else {
        return false;
    };
    let longest = Longest::of(&model.traffic).map_or(0, |l| {
        l.traffic
            .prompt_tokens
            .saturating_add(l.traffic.answer_tokens)
    });
    placed.versions.iter().all(|v| {
        let may_hold = model.gpus.get(&v.gpu.kind).copied().unwrap_or(0);
        v.source == model.source && v.gpu.count <= may_hold && u64::from(v.max_model_len) >= longest
    })
}

/// Whether what `file` changes of `placed`, whose version is being proven, is
/// nothing that its proof is of, as another caller is not.
fn proves_the_same(placed: &PlacedModel, file: &Workload) -> bool {
    let (Some(model), [version]) = (&file.model, &placed.versions[..]) else {
        return false;
    };
    let now = proven_of(placed, version, file);
    version.phase == ModelPhase::Proving
        && holds(placed, file)
        && now.is_some()
        && now == proven(placed, version, &model.traffic).ok()
}

/// What the status says of `file` while the callers of `model`, which serves,
/// are not as it says. Those who may call it follow the file in a change of
/// their own. The name that they send does not: a call that names the old one
/// would fail. The rest of the file takes another version ([`super::beside`]).
pub(super) fn of_its_file(model: &PlacedModel, file: &Workload) -> Option<String> {
    let of = file.model.as_ref()?;
    let differs = model.differs(file);
    let callers = differs
        .contains(&"serve.callers")
        .then(|| other_callers(model, &of.callers));
    let name = of.name.as_ref().filter(|_| differs.contains(&"model.name"));
    let name = name.map(|name| {
        format!(
            "Its file calls it `{name}` by now, and calls still have to name it `{}`: {} takes that back, or declares the model again under another name",
            model.served_name, model.team
        )
    });
    let said: Vec<String> = callers.into_iter().chain(name).collect();
    (!said.is_empty()).then(|| said.join(". "))
}

/// Which callers `file` adds to `model`, which serves, or takes from it.
fn other_callers(model: &PlacedModel, file: &[Caller]) -> String {
    let not_in = |of: &[Caller], those: &[Caller]| {
        let left = of.iter().filter(|c| !those.contains(c));
        left.map(ToString::to_string).collect::<Vec<_>>().join(", ")
    };
    let (added, dropped) = (not_in(file, &model.callers), not_in(&model.callers, file));
    let until = "which the door still admits until the change is merged";
    match (added.as_str(), dropped.as_str()) {
        (added, "") => format!("Its file now lets in {added}"),
        ("", dropped) => format!("Its file no longer lets in {dropped}, {until}"),
        _ => format!("Its file now lets in {added}, and no longer {dropped}, {until}"),
    }
}

/// What a proof of `version` is of, with the name and the classes that `file`
/// gives the model.
pub(super) fn proven_of(
    placed: &PlacedModel,
    version: &ModelVersion,
    file: &Workload,
) -> Option<String> {
    let versions = placed.versions.clone();
    let as_the_file = PlacedModel::of(&placed.workload(), file, versions, None).ok()?;
    proven(&as_the_file, version, &file.model.as_ref()?.traffic).ok()
}

/// What a model's file says that could not be read now, for its status.
pub(super) fn unread(why: &CannotRead) -> String {
    let words = Cannot::read(why).once_accepted();
    match why.cure() {
        Cure::Time => {
            format!("Tenir could not read the model yet, and asks again by itself: {words}")
        }
        _ => words,
    }
}

/// What a tick found of a model, for its status.
#[derive(Debug, Clone)]
pub(crate) struct Said {
    /// What the record told then ([`by_the_record`]): once that is another,
    /// the words are old.
    pub by_record: String,
    pub words: String,
    pub gets: Gets,
}

/// What a tick found of what the callers of a model get.
#[derive(Debug, Clone, Default)]
pub(crate) struct Gets {
    /// It is what its team accepted, and every promise was kept in the last hour
    /// that could be judged.
    pub kept: bool,
    /// The numbers behind that, each with its hour.
    pub card: Vec<CardLine>,
}

/// What the record alone tells of the model `workload`, for its status:
/// nothing for a workload that is no model, or that is nowhere.
pub(crate) fn by_the_record(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
) -> Option<String> {
    let platform = record.platforms.get(cluster);
    let placed = platform.and_then(|p| p.models.iter().find(|m| m.workload() == *workload));
    let dir = record.workloads.get(workload);
    if dir.is_some_and(|dir| dir.workload.workload_type != WorkloadType::Model) {
        return None;
    }
    let accepted = dir.is_some_and(is_accepted);
    if let Some(placed) = placed {
        return Some(of_the_entry(record, placed, accepted, cluster));
    }
    let dir = dir?;
    if !accepted {
        let missing = dir.workload.missing(dir.scenarios.len()).join(", ");
        return Some(format!("its file still misses {missing}"));
    }
    let door = platform.and_then(|p| p.component(MODEL_DOOR));
    let there = door.is_some_and(|door| {
        let change = door.change.as_ref();
        change.is_none_or(|change| change.phase != Phase::Install)
    });
    // It is the last of what models run on, and Tenir's own on every cluster.
    Some(if there {
        format!("accepted: Tenir is placing it on {cluster}")
    } else {
        format!(
            "accepted: Tenir first puts in place on {cluster} what models run on, of which {} is still missing",
            plan::called(MODEL_DOOR)
        )
    })
}

/// What the record tells of the model `workload` once it is another than when
/// `Said` was found, as after the merge that opens it. `before` is what it told
/// then: one that was open already says nothing here.
pub(crate) fn since_then(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    before: &str,
) -> Option<String> {
    if proving::was_open(cluster, before) {
        return None;
    }
    let mut models = record.platforms.get(cluster)?.models.iter();
    let placed = models.find(|m| m.workload() == *workload)?;
    let mut versions = placed.versions.iter();
    versions
        .any(|v| v.phase == ModelPhase::Serving)
        .then(|| proving::just_opened(cluster, placed))
}

/// What the entry of a model alone tells, for its status.
fn of_the_entry(record: &Snapshot, placed: &PlacedModel, accepted: bool, cluster: &Name) -> String {
    if !accepted {
        return Step::TakesOff.now(cluster, None);
    }
    if let Some(version) = placed.versions.first().filter(|_| placed.stopped) {
        if let Some(left) = proving::left(record, cluster, placed, version) {
            return format!("placed on {cluster}: {}", left.words(placed));
        }
        let answer = stopped::answer(record, cluster, placed, version);
        return format!("placed on {cluster}: {}", stopped::words(placed, answer));
    }
    let has = |phase| placed.versions.iter().any(|v| v.phase == phase);
    if has(ModelPhase::Serving) {
        let serves = proving::serves(record, cluster, placed);
        match beside::by_the_record(record, placed) {
            Some(next) => format!("{serves}. {next}"),
            None => serves,
        }
    } else if has(ModelPhase::Fetching) {
        format!("placed on {cluster}: its files are being fetched")
    } else {
        format!("placed on {cluster}: its server is starting")
    }
}

/// The notes of `before` that `next` drops because they are over, for whoever
/// approves the change: who reaches the door no more.
fn dropped_notes(before: &Platform, next: &Platform, today: &Date) -> Option<String> {
    let retired = before.retired_models.iter().filter(|r| {
        let stays = next.retired_models.contains(r);
        !stays && r.is_over(today)
    });
    let retired = retired.map(|r| {
        let (model, day) = (r.workload(), r.retired.as_str());
        format!("- `{model}`, retired on {day}")
    });
    let former = before.former_callers.iter().filter(|f| {
        let stays = next.former_callers.contains(f);
        !stays && f.is_over(today)
    });
    let former = former.map(|f| {
        let (caller, model, day) = (&f.caller, f.workload(), f.dropped.as_str());
        format!("- `{caller}`, no caller of `{model}` since {day}")
    });
    let notes: Vec<String> = retired.chain(former).collect();
    (!notes.is_empty()).then(|| {
        format!(
            "It also drops these notes, which are older than {RETIRED_DAYS} days. By them a former caller reached the door, to read there whom to ask:\n\n{}",
            notes.join("\n")
        )
    })
}

/// What a model leads to now.
pub(super) enum Next {
    /// This platform.
    Now(Box<Platform>),
    /// The change that is open for it, if one is, merges as it is: nothing
    /// that it was made from changed on main, and Tenir cannot make it again
    /// now.
    AsItIs,
    /// That change stays open, and waits.
    Later,
}

impl Next {
    pub(super) fn is_now(&self) -> bool {
        matches!(self, Self::Now(_))
    }
}

/// A change that a model leads to.
pub(super) struct Leads {
    pub workload: WorkloadRef,
    pub branch: String,
    pub title: String,
    pub body: String,
    pub next: Next,
    pub step: Step,
    /// Why, where the status says that beside the step, or what it does of
    /// which callers.
    pub why: Option<String>,
    /// The decisions that it opens or withdraws.
    pub decisions: Vec<(Id, Decision)>,
    /// The entry of a proof that it writes into the changelog.
    pub entry: Option<(Id, ChangelogEntry)>,
}

/// What a model's change does, for its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Places,
    PlacesAgain,
    Starts,
    Stops,
    StartsAgain,
    /// Its callers change, and nothing of its server, which stays stopped or
    /// is being proven.
    Follows {
        stopped: bool,
    },
    /// The callers of one that serves change, and nothing else of it.
    LetsIn,
    TakesOff,
    Proof(proving::Does),
    /// It asks the team about a promise that is not kept. Nothing that serves
    /// is touched.
    AsksTeam,
    /// It takes that question back.
    TakesBack,
    /// It has another version tried beside the one that serves, or in place of
    /// the one that is.
    Tries,
    /// It takes the version away that is tried beside the one that serves.
    Drops,
    /// It asks ops for the GPUs that another version needs meanwhile.
    AsksForGpus,
    /// It takes questions back about versions that nobody wants any more.
    Forgets,
    /// It moves the callers one step on to the version that takes over.
    Moves(SwitchStep),
    /// It changes how many copies of one that serves run, or a question about
    /// that.
    Copies(scale::Does),
    /// It takes them all back to the version before that one.
    SendsBack,
}

impl Step {
    /// What is true of the model before the change.
    fn before(self, cluster: &Name) -> String {
        match self {
            Self::Places => "accepted: ".to_owned(),
            Self::PlacesAgain => "accepted as changed: ".to_owned(),
            Self::Starts => format!("placed on {cluster}: its files are there, and "),
            Self::Stops => format!("placed on {cluster}: its server does not come up, and "),
            Self::StartsAgain => format!("placed on {cluster}: its server was stopped, and "),
            Self::Follows { stopped: true } => {
                format!("placed on {cluster}: its server stays stopped, and ")
            }
            Self::Follows { stopped: false } => {
                format!("placed on {cluster}: its server stays as it is, and ")
            }
            Self::TakesOff => "no longer accepted: ".to_owned(),
            Self::Proof(does) => format!("placed on {cluster}: {}", does.before()),
            // The lead says all of it itself.
            Self::LetsIn
            | Self::AsksTeam
            | Self::TakesBack
            | Self::Tries
            | Self::Drops
            | Self::AsksForGpus
            | Self::Forgets
            | Self::Moves(_)
            | Self::Copies(_)
            | Self::SendsBack => String::new(),
        }
    }

    /// What the change does, after `Tenir` or `#<n>`.
    fn does(self, cluster: &Name) -> String {
        match self {
            Self::Places => format!("places it on {cluster}"),
            Self::PlacesAgain => format!("places it on {cluster} again"),
            Self::Starts => "starts its server".to_owned(),
            Self::Stops => "takes it down and asks its team".to_owned(),
            Self::StartsAgain => "starts it again".to_owned(),
            Self::Follows { .. } => "writes what changed in its file into the platform".to_owned(),
            Self::LetsIn => "writes its callers alone into the platform".to_owned(),
            Self::TakesOff => format!("takes it off {cluster}"),
            Self::Proof(does) => does.does().to_owned(),
            Self::AsksTeam => "asks its team what to do about it".to_owned(),
            Self::TakesBack => "takes its question back".to_owned(),
            Self::Tries => "places that beside the one that serves".to_owned(),
            Self::Drops => "takes away the version that was tried until now".to_owned(),
            Self::AsksForGpus => "asks ops for more".to_owned(),
            Self::Forgets => "takes its question about it back".to_owned(),
            Self::Moves(SwitchStep::Opens | SwitchStep::Shifts) => {
                "sends it more of the calls".to_owned()
            }
            Self::Moves(SwitchStep::Grows) => "gives it one copy more".to_owned(),
            Self::Moves(SwitchStep::Ends) => "takes the older one away".to_owned(),
            Self::Copies(does) => does.does(),
            Self::Moves(SwitchStep::Clears) => "takes the newer one away".to_owned(),
            Self::SendsBack => "sends every call back to the version before".to_owned(),
        }
    }

    /// The step under way: in a pull request, where `at` names one.
    pub(super) fn now(self, cluster: &Name, at: Option<&str>) -> String {
        let does = match self {
            Self::Places => format!("is placing it on {cluster}"),
            Self::PlacesAgain => format!("is placing it on {cluster} again"),
            Self::Starts
            | Self::Stops
            | Self::StartsAgain
            | Self::Follows { .. }
            | Self::LetsIn
            | Self::Proof(_)
            | Self::AsksTeam
            | Self::TakesBack
            | Self::Tries
            | Self::Drops
            | Self::AsksForGpus
            | Self::Forgets
            | Self::Moves(_)
            | Self::Copies(_)
            | Self::SendsBack => self.does(cluster),
            Self::TakesOff => format!("is taking it off {cluster}"),
        };
        let at = at.map_or_else(String::new, |at| format!(" in {at}"));
        format!("{}Tenir {does}{at}", self.before(cluster))
    }

    /// Whether the status says of the model what its callers get, and then
    /// this step.
    fn is_beside_what_they_get(self) -> bool {
        self == Self::LetsIn || self.is_of_a_promise()
    }

    /// Whether it is about a model that serves, and changes a question alone.
    fn is_of_a_promise(self) -> bool {
        matches!(self, Self::AsksTeam | Self::TakesBack)
    }

    /// Whether it is about another version than the one that serves, or about
    /// how many copies of that one run, and its lead says first why.
    fn is_of_the_next(self) -> bool {
        matches!(
            self,
            Self::Tries
                | Self::Drops
                | Self::AsksForGpus
                | Self::Forgets
                | Self::Moves(_)
                | Self::Copies(_)
                | Self::SendsBack
        )
    }

    /// Whether it changes questions, and nothing of the platform.
    fn only_asks(self) -> bool {
        self.is_of_a_promise()
            || matches!(self, Self::AsksForGpus | Self::Forgets)
            || matches!(self, Self::Copies(does) if does.only_asks())
    }

    /// Whether the server of a version on trial goes with it.
    pub(super) fn takes_the_server_away(self) -> bool {
        matches!(
            self,
            Self::PlacesAgain | Self::TakesOff | Self::Stops | Self::Tries | Self::Drops
        )
    }

    /// The step that comes only once something else is over, which `then`
    /// says.
    pub(super) fn later(self, cluster: &Name, at: Option<&str>, then: &str) -> String {
        let at = at.map_or_else(String::new, |at| format!(" in {at}"));
        let (before, does) = (self.before(cluster), self.does(cluster));
        format!("{before}Tenir {does}{at} {then}")
    }

    /// The step in a pull request that a person closed.
    pub(super) fn closed(self, cluster: &Name, number: u64) -> String {
        let (before, does) = (self.before(cluster), self.does(cluster));
        format!(
            "{before}#{number}, which {does}, was closed without a merge. Tenir goes on once someone opens it again"
        )
    }
}

/// Why no entry can be made for an accepted model now.
pub(super) enum Stops {
    /// Its files were not read yet.
    Unread(String),
    /// Something has to change first.
    Until(String),
}

/// What a tick works out of all models before it changes anything.
#[derive(Default)]
pub(super) struct Seen {
    pub leads: Vec<Leads>,
    said: Words,
    /// One whose way the keeper follows, so that it is not idle.
    pub on_its_way: Option<WorkloadRef>,
    /// The models whose server is ready, and answers nobody yet.
    pub ready: BTreeSet<WorkloadRef>,
    /// What the callers of those that serve get.
    pub gets: BTreeMap<WorkloadRef, Gets>,
    /// Those whose callers stay with the version that serves for now, though a
    /// newer one is there: its copies are counted as if it were alone.
    pub callers_stay: BTreeSet<WorkloadRef>,
}

/// What the status says of each model.
#[derive(Default)]
pub(super) struct Words {
    said: BTreeMap<WorkloadRef, String>,
    /// The models that serve.
    serving: BTreeMap<WorkloadRef, Serving>,
}

/// What it says of one that serves: a line about that, one about its copies
/// where their number can be another, and one about the version that is next,
/// where one is.
#[derive(Default)]
struct Serving {
    line: String,
    copies: Option<String>,
    next: Option<String>,
    /// The version that is tried beside the one that serves.
    tried: Option<String>,
}

impl Words {
    /// Has it say `line` of `workload`, which serves.
    pub(super) fn serves(&mut self, workload: WorkloadRef, line: String) {
        self.serving.entry(workload).or_default().line = line;
    }

    /// The version `id` of `workload` is tried beside the one that serves.
    pub(super) fn tries(&mut self, workload: WorkloadRef, id: &str) {
        self.serving.entry(workload).or_default().tried = Some(id.to_owned());
    }

    /// Has it say `words` of `workload`, and where that serves, of the version
    /// that is next.
    pub(super) fn insert(&mut self, workload: WorkloadRef, words: String) {
        let Some(of) = self.serving.get_mut(&workload) else {
            self.said.insert(workload, words);
            return;
        };
        // What is said of a model that serves nobody yet is so of this version.
        let placed = words.strip_prefix("placed on ");
        let rest = placed.and_then(|rest| rest.split_once(": "));
        of.next = Some(match (rest, &of.tried) {
            (Some((_, rest)), Some(id)) => format!("Its new version {id}: {rest}"),
            _ => words,
        });
    }

    /// Has it say `words` of what `lead` is about.
    fn of(&mut self, lead: &Leads, words: String) {
        match self.serving.get_mut(&lead.workload) {
            Some(of) if lead.step.is_beside_what_they_get() => of.line = words,
            Some(of) if matches!(lead.step, Step::Copies(_)) => of.copies = Some(words),
            _ => self.insert(lead.workload.clone(), words),
        }
    }

    pub(super) fn get(&self, workload: &WorkloadRef) -> Option<String> {
        let Some(of) = self.serving.get(workload) else {
            return self.said.get(workload).cloned();
        };
        let parts = [Some(&of.line), of.copies.as_ref(), of.next.as_ref()];
        let parts: Vec<&str> = parts.into_iter().flatten().map(String::as_str).collect();
        Some(parts.join(". "))
    }

    fn all(&self) -> BTreeMap<WorkloadRef, String> {
        let all = self.said.keys().chain(self.serving.keys());
        all.filter_map(|w| Some((w.clone(), self.get(w)?)))
            .collect()
    }
}

impl Seen {
    /// Has the status say `words` of `workload`, and where that serves, of the
    /// version that is next.
    pub(super) fn says(&mut self, workload: WorkloadRef, words: String) {
        self.said.insert(workload, words);
    }

    /// Has the status say `line` of `workload`, which serves.
    pub(super) fn serves(&mut self, workload: WorkloadRef, line: String) {
        self.said.serves(workload, line);
    }

    /// The version `id` of `workload` is tried beside the one that serves.
    pub(super) fn tries(&mut self, workload: &WorkloadRef, id: &str) {
        self.said.tries(workload.clone(), id);
    }

    /// Has the status say `words` of the copies of `workload`, which serves.
    pub(super) fn copies(&mut self, workload: &WorkloadRef, words: String) {
        let of = self.said.serving.entry(workload.clone()).or_default();
        of.copies = Some(words);
    }

    /// Has a model lead to `lead`, which is about its copies, and the status say
    /// so.
    pub(super) fn leads_to_copies(&mut self, cluster: &Name, lead: Leads) {
        let words = lead.now(cluster, None);
        self.said.of(&lead, words);
        self.leads.push(lead);
    }

    /// Has the change of the callers of `workload`, where it has one, say
    /// `line` before what it does.
    pub(super) fn lets_in_after(&mut self, workload: &WorkloadRef, line: &str) {
        let mut leads = self.leads.iter_mut();
        if let Some(lead) = leads.find(|l| l.workload == *workload && l.step == Step::LetsIn) {
            lead.why = Some(line.to_owned());
        }
    }
}

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// The same keeper, placing the models that the record accepts, on this
    /// cluster.
    #[must_use]
    pub fn with_models_on(mut self, on: std::sync::Arc<dyn OnCluster>) -> Self {
        self.placing.on = Some(on);
        self
    }
}

impl Placing {
    /// What the status says of each model, by the last tick.
    pub(crate) fn said(&self) -> BTreeMap<WorkloadRef, Said> {
        let said = self.said.lock();
        said.map(|said| said.clone()).unwrap_or_default()
    }
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Carries every model of the record one step on. `open` are Tenir's open
    /// changes of models, and `may` whether one may change main now. `runs_on`
    /// is what the tick did about what models run on: while a component of
    /// that is under change, or once the tick changed the record for one, no
    /// model's change moves, but one that takes callers back. The fetches go on
    /// either way.
    pub(crate) async fn place_models(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: Vec<ChangeStatus>,
        may: May,
        runs_on: Option<&Status>,
    ) -> Result<Option<Status>, Error> {
        let Some(on) = self
            .placing
            .on
            .clone()
            // Without either, nothing can be told of a model.
            .filter(|_| self.for_models.is_some() && self.declared.reads.is_some())
        else {
            return Ok(None);
        };
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Ok(None);
        };
        let under_change = platform
            .components
            .iter()
            .any(|c| c.change.is_some() && plan::is_for_models(c.pack.as_str()));
        let views = views(platform);
        let from = proving::From {
            views: &views,
            on: on.as_ref(),
            record,
            head,
            charter,
            platform,
            under_change: under_change || runs_on.is_some_and(acted),
        };
        let mut seen = self.see_models(&from, &may, runs_on).await;
        self.note_retired(platform, &open, &mut seen).await;
        let may = match (may, runs_on) {
            (may @ (May::Look(_) | May::TakeBack(_)), _) => may,
            (_, Some(status)) if under_change || acted(status) => {
                May::beside(status, self.after(platform, status).await)
            }
            (May::Move, None) if under_change => {
                May::TakeBack("the change of what models run on, which is under way".to_owned())
            }
            (may, _) => may,
        };
        let done = self
            .move_models(record, head, platform, &open, &may, &mut seen)
            .await;
        let has_acted = !matches!(&done, Ok(status) if !status.as_ref().is_some_and(acted));
        let shaped = self.shapes(&from, &may, has_acted, &mut seen).await;
        let on_its_way = seen.on_its_way.take();
        let why = on_its_way.as_ref().and_then(|w| seen.said.get(w));
        self.say_models(record, seen.said.all(), seen.gets);
        // What fails or waits there holds up nothing else.
        let shaped = shaped.unwrap_or_else(|why| {
            self.say_once(format!(
                "the shapes of the models were not looked at: {why}"
            ));
            None
        });
        Ok(shaped.or(done?).or_else(|| {
            Some(Status::Materialising {
                workload: on_its_way?.to_string(),
                why: why?,
            })
        }))
    }

    /// Has each change that a model leads to leave a note of the model that it
    /// takes off and of the callers that it drops, and drop the notes that are
    /// over, which its text says. No change is made for that alone, and one
    /// that is open keeps the notes it was made with.
    async fn note_retired(&self, platform: &Platform, open: &[ChangeStatus], seen: &mut Seen) {
        let Ok(today) = Date::parse(&jiff::Timestamp::now().strftime("%Y-%m-%d").to_string())
        else {
            return;
        };
        for lead in &mut seen.leads {
            // The way back holds nothing else.
            if lead.step == Step::SendsBack {
                continue;
            }
            let Next::Now(next) = &mut lead.next else {
                continue;
            };
            let written = match open.iter().find(|c| c.change.branch == lead.branch) {
                Some(change) => self.platform_in(&change.head).await,
                None => None,
            };
            next.note_retired(platform, &today, written.as_ref());
            if let Some(dropped) = dropped_notes(platform, next, &today) {
                lead.body = format!("{}\n\n{dropped}", lead.body);
            }
        }
    }

    /// The platform that the head of an open change has.
    async fn platform_in(&self, head: &Revision) -> Option<Platform> {
        let history = self.source.history().await.ok()?;
        let cluster = self.cluster.clone();
        let path = RecordPath::Platform { cluster };
        let file = format!("{}:{path}", head.0);
        let text = tenir_githost::repo::run(&history, &["show", &file]).ok()?;
        tenir_record::from_yaml(&text).ok()
    }

    /// What each model leads to, with the fetches carried one step on.
    async fn see_models(
        &self,
        from: &proving::From<'_>,
        may: &May,
        runs_on: Option<&Status>,
    ) -> Seen {
        let proving::From {
            on,
            record,
            head,
            charter,
            platform,
            ..
        } = *from;
        let cluster = &self.cluster;
        let mut seen = Seen::default();
        let mut left = WAIT;
        let accepted: BTreeMap<&WorkloadRef, &WorkloadDir> = record
            .workloads
            .iter()
            .filter(|(_, dir)| accepts(dir))
            .collect();
        let placed: BTreeSet<WorkloadRef> = platform.models.iter().map(|m| m.workload()).collect();
        let known = placed.iter().chain(accepted.keys().copied()).cloned();
        self.placing.keep(&known.collect());
        let Some(reads) = self.declared.reads.clone() else {
            return seen;
        };

        let mut fetches = BTreeMap::new();
        let files: Files = self
            .fetch_files(
                on,
                &reads,
                charter,
                platform,
                head,
                |model| accepted.contains_key(&model.workload()),
                &mut left,
                &mut fetches,
            )
            .await;
        // What the next version of each model that serves is made and proven by.
        let mut asked: BTreeMap<WorkloadRef, WorkloadDir> = BTreeMap::new();
        for model in &platform.models {
            let workload = model.workload();
            let Some(dir) = accepted.get(&workload) else {
                let why = "The model is no longer accepted, and Tenir takes it off";
                let Some(then) = self.has_no_other_count(from, model, why, &mut seen).await else {
                    self.leaves(record, platform, model, &files, &mut seen);
                    continue;
                };
                seen.on_its_way.get_or_insert_with(|| workload.clone());
                if model.scaling.is_none() {
                    let says = Step::TakesOff.later(cluster, None, &then);
                    seen.said.insert(workload, says);
                }
                continue;
            };
            if model.answers() {
                seen.serves(workload.clone(), proving::serves(record, cluster, model));
                // Whatever else its file asks for by now: who may call it does
                // not wait for a new version.
                if model.differs(&dir.workload).contains(&"serve.callers") {
                    seen.leads
                        .extend(self.lets_in(record, platform, model, &dir.workload));
                }
                let asks = beside::as_it_serves(model, dir);
                self.carries_next(
                    from,
                    model,
                    &asks,
                    &files,
                    &mut fetches,
                    &mut left,
                    &mut seen,
                )
                .await;
                asked.insert(workload, asks);
                continue;
            }
            let mut changed = !as_accepted(model, &dir.workload);
            let says = if let Some(version) = model
                .versions
                .iter()
                .find(|v| v.phase == ModelPhase::Fetching)
            {
                self.fetching_says(from, model, version, &files, &mut fetches, &mut seen)
            } else if model.stopped {
                // Only what its file sets for the server starts it anew: what
                // Tenir would choose for the same file changes with the charter
                // and with the other models too.
                let file = &dir.workload;
                let version = model.versions.first();
                let left = version.and_then(|v| proving::left(record, cluster, model, v));
                let moved = version
                    .and_then(|v| match &left {
                        Some(left) => left.has_moved(model, v, file),
                        None => stopped::has_moved(record, cluster, model, v, file),
                    })
                    .unwrap_or_else(|| !holds(model, file));
                let follows = changed && !moved;
                changed = moved;
                let says = match (version, &left) {
                    (Some(version), Some(left)) => {
                        self.stopped_after_a_proof(
                            on, record, platform, model, version, left, &mut seen,
                        )
                        .await
                    }
                    _ => {
                        self.stopped_says(on, record, platform, model, &mut seen)
                            .await
                    }
                };
                if follows && let Some(lead) = self.follows(platform, model, file) {
                    seen.leads.push(lead);
                }
                says
            } else {
                let says = self
                    .server_says(
                        on,
                        record,
                        charter,
                        platform,
                        model,
                        &dir.workload,
                        &mut seen,
                    )
                    .await;
                // For a shorter call, a server that comes up still does.
                let fails = seen
                    .leads
                    .iter()
                    .any(|l| l.workload == workload && l.step == Step::Stops && l.next.is_now());
                let shorter = |v| stopped::is_for_shorter(&dir.workload, v);
                let never = dir.workload.model.as_ref();
                let never = never.is_some_and(|model| unprovable(&model.traffic).is_some());
                if never {
                    // It is stopped, and its team is asked ([`Self::prove_models`]).
                    changed = false;
                } else if fails && model.versions.iter().any(shorter) {
                    changed = true;
                } else if changed
                    && proves_the_same(model, &dir.workload)
                    && let Some(lead) = self.follows(platform, model, &dir.workload)
                {
                    seen.leads.push(lead);
                    changed = false;
                }
                says
            };
            seen.said.insert(workload.clone(), says);
            if changed {
                self.comes(
                    on, record, charter, head, platform, &workload, dir, None, &mut left, &mut seen,
                )
                .await;
            }
        }
        let placed_and_accepted = accepted.clone();
        let not_yet = self.not_yet(record, platform, may, runs_on).await;
        for (workload, dir) in accepted {
            if !placed.contains(workload) {
                let not_yet = not_yet.as_deref();
                self.comes(
                    on, record, charter, head, platform, workload, dir, not_yet, &mut left,
                    &mut seen,
                )
                .await;
            }
        }
        let mut proven_by = placed_and_accepted.clone();
        proven_by.extend(&asked);
        self.prove_models(from, &placed_and_accepted, &proven_by, &mut seen)
            .await;
        self.counts_copies(from, |w| placed_and_accepted.contains_key(w), &mut seen)
            .await;
        seen
    }

    /// What the status says of `version`, whose files are fetched, with the
    /// change that ends that once they are all there.
    pub(super) fn fetching_says(
        &self,
        from: &proving::From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        files: &Files,
        fetches: &mut BTreeMap<WorkloadRef, String>,
        seen: &mut Seen,
    ) -> String {
        let (workload, cluster) = (model.workload(), &self.cluster);
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        if files
            .there
            .contains(&(workload.clone(), version.id.clone()))
        {
            seen.leads.push(self.fetched(from.platform, model, version));
        } else if files.unread.contains(&workload) {
            // One that is open is not judged by what was not read.
            let lead = self.fetched(from.platform, model, version);
            seen.leads.push(Leads {
                next: Next::Later,
                ..lead
            });
        }
        match fetches.remove(&workload) {
            Some(says) => format!("placed on {cluster}: {says}"),
            None if !from.charter.fetches(&version.source) => format!(
                "placed on {cluster}: its files go into a volume, and the charter names no storage class for one any more. Ops put `checkpoints.storageClass` back in `charter/{cluster}.yaml`"
            ),
            None => of_the_entry(from.record, model, true, cluster),
        }
    }

    /// Why no new model is placed on the platform now: something that models
    /// run on is not in place.
    async fn not_yet(
        &self,
        record: &Snapshot,
        platform: &Platform,
        may: &May,
        runs_on: Option<&Status>,
    ) -> Option<String> {
        let plan = self.part(Part::Models, record);
        if let Some(why) = plan.no_model {
            return Some(format!(
                "no new model is placed on {} now. {why}",
                self.cluster
            ));
        }
        let coming = platform
            .components
            .iter()
            .filter(|c| c.change.is_some() && plan::is_for_models(c.pack.as_str()))
            .map(|c| c.pack.as_str());
        // An upgrade that is still to come holds back no model.
        let installs = plan.components.iter().filter(|p| p.phase == Phase::Install);
        let installs: Vec<_> = installs.collect();
        let mut waits: Vec<&str> = Vec::new();
        for pack in coming.chain(installs.iter().map(|p| p.component.pack.as_str())) {
            let called = plan::called(pack);
            if !waits.contains(&called) {
                waits.push(called);
            }
        }
        if waits.is_empty() {
            return None;
        }
        let declined =
            |p: &&plan::Planned| execute::declined(record, &self.cluster, &execute::stem(p));
        if installs.iter().any(declined) {
            return Some(format!(
                "ops declined what models run on ({}). Tenir goes on once they take that back",
                waits.join(", ")
            ));
        }
        let at = match (may.after(), runs_on) {
            (Some(after), _) => format!(" after {after}"),
            (None, Some(status @ (Status::Waiting { .. } | Status::Opened { .. }))) => {
                format!(" in {}", self.after(platform, status).await)
            }
            (None, Some(Status::HeldBack { component })) => format!(
                ". That goes on once ops have decided about {}",
                plan::called(component)
            ),
            (None, _) => String::new(),
        };
        Some(format!(
            "Tenir first puts in place what models run on ({}){at}",
            waits.join(", ")
        ))
    }

    /// The change that places the model of `dir`, or places it anew.
    #[allow(clippy::too_many_arguments)]
    async fn comes(
        &self,
        on: &dyn OnCluster,
        record: &Snapshot,
        charter: &Charter,
        head: &Revision,
        platform: &Platform,
        workload: &WorkloadRef,
        dir: &WorkloadDir,
        not_yet: Option<&str>,
        left: &mut std::time::Duration,
        seen: &mut Seen,
    ) {
        let cluster = &self.cluster;
        let was = platform.models.iter().find(|m| m.workload() == *workload);
        let mut leads = Leads {
            workload: workload.clone(),
            branch: branch(&self.branch_prefix, workload, &dir.workload),
            title: format!("Place {workload} on {cluster}"),
            body: String::new(),
            next: Next::Later,
            step: match was {
                None => Step::Places,
                Some(_) => Step::PlacesAgain,
            },
            why: None,
            decisions: Vec::new(),
            entry: None,
        };
        let step = leads.step;
        let accepted = if was.is_some() {
            "accepted as changed"
        } else {
            "accepted"
        };
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        if let Some(why) = not_yet {
            seen.said
                .insert(workload.clone(), format!("{accepted}: {why}"));
            seen.leads.push(leads);
            return;
        }
        let entry = self
            .entry(record, charter, head, workload, dir, was, left)
            .await;
        let says = match entry {
            Ok(entry) => {
                leads.body = placed_words(workload, &entry, cluster);
                let why = "The model's file has other settings now, and Tenir places it anew.";
                leads.decisions = stopped::withdrawn(record, cluster, workload, why);
                // The same server again, which starts after the last one.
                let same = was.filter(|was| was.stopped).and_then(|was| {
                    let mut versions = was.versions.iter();
                    Some((was, versions.find(|v| v.id == entry.versions[0].id)?))
                });
                if let Some((was, version)) = same
                    && let Err(then) = self.is_gone(on, was, version).await
                {
                    let says = step.later(cluster, None, &then);
                    seen.leads.push(leads);
                    seen.said.insert(workload.clone(), says);
                    return;
                }
                let mut next = platform.clone();
                match next.models.iter_mut().find(|m| m.workload() == *workload) {
                    Some(slot) => *slot = entry,
                    None => next.models.push(entry),
                }
                if next == *platform {
                    return;
                }
                leads.next = Next::Now(Box::new(next));
                seen.leads.push(leads);
                step.now(cluster, None)
            }
            Err(Stops::Unread(why)) => {
                leads.next = Next::AsItIs;
                seen.leads.push(leads);
                format!("{accepted}: {why}")
            }
            Err(Stops::Until(why)) => {
                format!("{accepted}, and Tenir cannot place it on {cluster} now: {why}")
            }
        };
        seen.said.insert(workload.clone(), says);
    }

    /// The entry of an accepted model, with the settings that its files and
    /// the charter's GPUs give by now. `was` is its entry until now.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn entry(
        &self,
        record: &Snapshot,
        charter: &Charter,
        head: &Revision,
        workload: &WorkloadRef,
        dir: &WorkloadDir,
        was: Option<&PlacedModel>,
        left: &mut std::time::Duration,
    ) -> Result<PlacedModel, Stops> {
        let until = |cannot: Cannot| Stops::Until(cannot.once_accepted());
        let (Some(model), Some(reads)) = (&dir.workload.model, &self.declared.reads) else {
            return Err(Stops::Until(format!("{workload} is not a model")));
        };
        let kind = WorkloadType::Model;
        if !charter.allows(kind, kind.sandbox()) {
            return Err(until(Cannot::not_allowed(charter)));
        }
        if !tenir_api::actions::is_readable(&model.source) {
            return Err(until(Cannot::elsewhere()));
        }
        let read = self
            .placing
            .checkpoint(
                reads,
                workload,
                head,
                Wanted::of(&model.source, charter),
                self.draft_again_after,
                left,
            )
            .await;
        let found = match read {
            None => return Err(Stops::Unread("Tenir is reading the model's files".into())),
            Some(Err(why)) if why.cure() == Cure::Time => {
                return Err(Stops::Unread(unread(&why)));
            }
            Some(Err(why)) => return Err(Stops::Until(unread(&why))),
            Some(Ok(found)) => found,
        };
        if found.signed_in && charter.checkpoint_class().is_none() {
            let downloads = some_download(record, &self.cluster);
            return Err(until(Cannot::nowhere_to_keep(&found, charter, downloads)));
        }
        let Some(longest) = Longest::of(&model.traffic) else {
            return Err(Stops::Until("its file names no call".into()));
        };
        if let Some(never) = unprovable(&model.traffic) {
            return Err(until(Cannot::never_proven(&never)));
        }
        let team = &workload.team;
        let choice = choose(
            &found.checkpoint,
            charter,
            team,
            &others(record, workload),
            &model.gpus,
            longest.traffic,
        )
        .map_err(|why| {
            let name = &found.checkpoint.model;
            until(Cannot::choice(&why, name, charter, team, Some(&longest)))
        })?;
        let mut version = beside::settings(&model.source, &choice);
        if charter.fetches(&model.source) {
            version.phase = ModelPhase::Fetching;
        }
        // The same settings are the same version, which stays where it is.
        let same = was.and_then(|was| was.versions.iter().find(|v| v.id == version.id));
        let version = same.cloned().unwrap_or(version);
        let volume = charter.volume_for(was, std::slice::from_ref(&version));
        let volume = volume.map(|volume| volume.size);
        PlacedModel::of(workload, &dir.workload, vec![version], volume).map_err(Stops::Until)
    }

    /// The change that writes what `file` says of the callers of a model into
    /// its entry, whose server stays stopped, or goes on as it is.
    fn follows(&self, platform: &Platform, model: &PlacedModel, file: &Workload) -> Option<Leads> {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let (versions, size) = (model.versions.clone(), model.volume_size.clone());
        let entry = PlacedModel::of(&workload, file, versions, size).ok()?;
        let mut next = platform.clone();
        let mut models = next.models.iter_mut();
        *models.find(|m| m.workload() == workload)? = PlacedModel {
            stopped: model.stopped,
            ..entry
        };
        let stays = if model.stopped {
            format!(
                "which stays stopped until {} says how it goes on",
                model.team
            )
        } else {
            "and the proof that is under way goes on".to_owned()
        };
        Some(Leads {
            branch: branch(&self.branch_prefix, &workload, file),
            title: format!("Follow the file of {workload} on {cluster}"),
            body: format!(
                "The file of `{workload}` says something else of its callers, its classes or its name now, and this writes it into its entry. It changes nothing of its server, {stays}."
            ),
            next: Next::Now(Box::new(next)),
            step: Step::Follows {
                stopped: model.stopped,
            },
            why: None,
            decisions: Vec::new(),
            entry: None,
            workload,
        })
    }

    /// The change that writes the callers of `file` alone into the entry of a
    /// model that serves. The rest of its file may ask for what nothing proved.
    fn lets_in(
        &self,
        record: &Snapshot,
        platform: &Platform,
        model: &PlacedModel,
        file: &Workload,
    ) -> Option<Leads> {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let callers = &file.model.as_ref()?.callers;
        let mut next = platform.clone();
        let mut models = next.models.iter_mut();
        models
            .find(|m| m.workload() == workload)?
            .callers
            .clone_from(callers);
        let mut body = format!(
            "The file of `{workload}` names other callers now, and this writes them into its entry, and nothing else of the file. It changes nothing of its server, which goes on serving."
        );
        // A task or an agent that is new here has an address of its own.
        let was = &model.callers;
        let new: Vec<Caller> = callers
            .iter()
            .filter(|c| !was.contains(c))
            .cloned()
            .collect();
        if let Some(theirs) = model_door::workloads_address(&new, &workload) {
            body.push_str(&format!(
                "\n\nA task or an agent that names it under `reach.models` calls it at `{theirs}`."
            ));
            for needs in to_be_named(record, &workload, &new) {
                body.push_str(&format!("\n\n{needs}."));
            }
        }
        Some(Leads {
            branch: branch(&self.branch_prefix, &workload, file),
            title: format!("Follow the callers of {workload} on {cluster}"),
            body,
            next: Next::Now(Box::new(next)),
            step: Step::LetsIn,
            why: Some(proving::serves(record, cluster, model)),
            decisions: Vec::new(),
            entry: None,
            workload,
        })
    }

    /// Whether the last server of `version` is gone, or once what Tenir starts
    /// the next one: it would take the end of the last for the end of the next.
    pub(super) async fn is_gone(
        &self,
        on: &dyn OnCluster,
        model: &PlacedModel,
        version: &ModelVersion,
    ) -> Result<(), String> {
        let workload = model.workload();
        let name = version_name(model, version);
        let once = "once the last one is gone";
        match on.server(&model.team, &name, version.replicas).await {
            Ok(Server::Starting(shown)) if shown.is_gone() => {
                self.placing.has_come(&workload);
                Ok(())
            }
            Ok(there) => {
                let hangs = match &there {
                    Server::Starting(shown) => shown.hangs(jiff::Timestamp::now()),
                    _ => None,
                };
                let late = || self.placing.misses(&workload) >= self.apply_within;
                Err(match hangs {
                    Some(why) => format!("{once}. {why}"),
                    None if late() => format!(
                        "{once}. It is still there. Ops look at whether Argo CD has applied `{}`, which takes the LLMInferenceService `{name}` out of the namespace `{}`",
                        self.models.name,
                        models_namespace(&model.team)
                    ),
                    None => once.to_owned(),
                })
            }
            Err(why) => {
                self.say_once(format!("the server of {workload} could not be read: {why}"));
                Err("once it sees that the last one is gone. The cluster does not say so now, and Tenir asks again by itself".to_owned())
            }
        }
    }

    /// The hash of the image of the model server that this release brings.
    pub(super) fn server_image(&self) -> String {
        let pack = self.packs.get(model::PACK);
        short(&pack.and_then(|pack| pack.images.get("server")))
    }

    /// The change that ends the fetch of `version`, whose files are all there.
    fn fetched(&self, platform: &Platform, model: &PlacedModel, version: &ModelVersion) -> Leads {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let mut next = platform.clone();
        let versions = next.models.iter_mut().filter(|m| m.workload() == workload);
        for slot in versions.flat_map(|m| &mut m.versions) {
            if slot.id == version.id {
                slot.phase = ModelPhase::Proving;
            }
        }
        let title = match serves_beside(platform, &workload) {
            Some(_) => format!(
                "Start version {} of {workload} on {cluster}, now that its files are there",
                version.id
            ),
            None => format!("Start {workload} on {cluster}, now that its files are there"),
        };
        Leads {
            branch: format!("{}{FETCHED}{workload}-{}", self.branch_prefix, version.id),
            title,
            body: format!(
                "Every file of `{}` is in the volume of `{workload}`, each checked against its size and its hash. This starts its server, which holds {} `{}` from now on. It answers nobody before it is proven.",
                version.source, version.gpu.count, version.gpu.kind
            ),
            next: Next::Now(Box::new(next)),
            step: Step::Starts,
            why: None,
            decisions: Vec::new(),
            entry: None,
            workload,
        }
    }

    /// `platform` with the server of `workload` stopped, or no longer. Beside a
    /// version that serves, the one that is tried goes instead.
    pub(super) fn with_stopped(platform: &Platform, workload: &WorkloadRef, stopped: bool) -> Next {
        let mut next = platform.clone();
        let mut models = next.models.iter_mut();
        if let Some(slot) = models.find(|m| m.workload() == *workload) {
            match slot.without_tried() {
                Some(rest) => *slot = rest,
                None => slot.stopped = stopped,
            }
        }
        Next::Now(Box::new(next))
    }

    /// The change that takes a server down that does not come up, and asks its
    /// team how it goes on.
    #[allow(clippy::too_many_arguments)]
    fn stops(
        &self,
        record: &Snapshot,
        charter: &Charter,
        platform: &Platform,
        model: &PlacedModel,
        version: &ModelVersion,
        file: &Workload,
        fails: Fails,
    ) -> Result<Leads, String> {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let number = stopped::number(record, cluster, model, version);
        let earlier = !holds(model, file) || stopped::is_for_shorter(file, version);
        let made = Made {
            set: if earlier {
                BY_AN_EARLIER_FILE.to_owned()
            } else {
                stopped::set_by(file)
            },
            image: self.server_image(),
        };
        let serves = serves_beside(platform, &workload);
        let asked = stopped::asked(
            record, cluster, charter, model, version, &fails, &made, serves,
        )?;
        let stays = if serves.is_some() {
            " The version that serves stays as it is."
        } else if charter.fetches(&version.source) {
            " What was fetched of the model stays."
        } else if version.source.is_a_volume() {
            ""
        } else {
            " What the server downloaded goes with it, and another try downloads it again."
        };
        let which = match serves {
            Some(_) => format!("version {} of ", version.id),
            None => String::new(),
        };
        let mut body = format!(
            "The server of {which}`{workload}` does not come up: {}. This takes it down, so {} `{}` {} free meanwhile, and asks {} how it goes on.{stays}",
            fails.why,
            version.gpu.count,
            version.gpu.kind,
            if version.gpu.count == 1 { "is" } else { "are" },
            model.team
        );
        if let Some((id, asked)) = &asked {
            body.push_str(&format!("\n\n{}\n", asked.question));
            for option in &asked.options {
                body.push_str(&format!(
                    "\n- `{}`: {} {}",
                    option.id, option.summary, option.cost
                ));
            }
            body.push_str(&format!(
                "\n\nMeanwhile: {}\n\nOnce this is merged, answer it with `tenir decide {id} <option>`.",
                asked.fallback
            ));
        }
        Ok(Leads {
            branch: self.stops_on(&workload, version, number),
            title: format!(
                "Stop the server of {which}{workload} on {cluster}, and ask {} how it goes on",
                model.team
            ),
            body,
            next: Self::with_stopped(platform, &workload, true),
            step: Step::Stops,
            why: Some(fails.why),
            decisions: asked.into_iter().collect(),
            entry: None,
            workload,
        })
    }

    fn stops_on(&self, workload: &WorkloadRef, version: &ModelVersion, number: u32) -> String {
        let id = &version.id;
        format!("{}{STOP}{workload}-{id}-{number}", self.branch_prefix)
    }

    /// Holds the change that stops the server of `version` as it is, if one is
    /// open: this tick does not see whether it is right by now.
    fn holds_the_stop(
        &self,
        record: &Snapshot,
        model: &PlacedModel,
        version: &ModelVersion,
        seen: &mut Seen,
    ) {
        let workload = model.workload();
        let number = stopped::number(record, &self.cluster, model, version);
        seen.leads.push(Leads {
            branch: self.stops_on(&workload, version, number),
            title: String::new(),
            body: String::new(),
            next: Next::Later,
            step: Step::Stops,
            why: None,
            decisions: Vec::new(),
            entry: None,
            workload,
        });
    }

    /// What the status says of a model whose server is stopped, with the change
    /// that starts it again once its team wants that. That waits until the last
    /// one is gone: Tenir would take its end for the end of the next.
    async fn stopped_says(
        &self,
        on: &dyn OnCluster,
        record: &Snapshot,
        platform: &Platform,
        model: &PlacedModel,
        seen: &mut Seen,
    ) -> String {
        let cluster = &self.cluster;
        let words = of_the_entry(record, model, true, cluster);
        let Some(version) = model.versions.first() else {
            return words;
        };
        let workload = model.workload();
        // Whatever was seen of the server that is stopped is over.
        self.placing.before(&workload, None);
        match stopped::answer(record, cluster, model, version) {
            Answer::Again => {}
            Answer::Waits(image) if image != self.server_image() => {}
            _ => return words,
        }
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        let (next, says) = match self.is_gone(on, model, version).await {
            Ok(()) => (
                Self::with_stopped(platform, &workload, false),
                Step::StartsAgain.now(cluster, None),
            ),
            Err(then) => (Next::Later, Step::StartsAgain.later(cluster, None, &then)),
        };
        let number = stopped::number(record, cluster, model, version);
        seen.leads.push(Leads {
            branch: format!(
                "{}{START}{workload}-{}-{number}",
                self.branch_prefix, version.id
            ),
            title: format!("Start the server of {workload} on {cluster} again"),
            body: format!(
                "The server of `{workload}` was stopped, since it did not come up. This starts it again with the same settings, as {} wants it. It holds {} `{}` from now on, and answers nobody before it is proven.",
                model.team, version.gpu.count, version.gpu.kind
            ),
            next,
            step: Step::StartsAgain,
            why: None,
            decisions: Vec::new(),
            entry: None,
            workload,
        });
        says
    }

    /// The change that takes a model off the platform, once its fetch is gone.
    fn leaves(
        &self,
        record: &Snapshot,
        platform: &Platform,
        model: &PlacedModel,
        files: &Files,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let busy = files.busy.contains(&workload);
        let mut next = platform.clone();
        next.models.retain(|m| m.workload() != workload);
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        let step = Step::TakesOff;
        let says = if files.unread.contains(&workload) {
            let then = "once it knows that no fetch of its files runs. The cluster does not say so now, and Tenir asks again by itself";
            step.later(cluster, None, then)
        } else if busy {
            step.later(cluster, None, "once the fetch of its files has stopped")
        } else {
            step.now(cluster, None)
        };
        seen.said.insert(workload.clone(), says);
        seen.leads.push(Leads {
            branch: branch_off(&self.branch_prefix, model),
            title: format!("Take {workload} off {cluster}"),
            body: format!(
                "`{workload}` is no longer accepted, so Tenir takes it off the platform: its server and its router, and the volume with its files. For 30 days, or until the door itself goes, its callers read there that it was retired."
            ),
            next: if busy {
                Next::Later
            } else {
                Next::Now(Box::new(next))
            },
            step: Step::TakesOff,
            why: None,
            decisions: stopped::withdrawn(
                record,
                cluster,
                &workload,
                "The model is no longer accepted, and Tenir takes it off.",
            ),
            entry: None,
            workload,
        });
    }

    /// What the status says of a model whose files are fetched, or that
    /// fetches them itself.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn server_says(
        &self,
        on: &dyn OnCluster,
        record: &Snapshot,
        charter: &Charter,
        platform: &Platform,
        model: &PlacedModel,
        file: &Workload,
        seen: &mut Seen,
    ) -> String {
        let cluster = &self.cluster;
        let mut versions = model.versions.iter();
        let Some(version) = versions
            .find(|v| v.phase == ModelPhase::Proving)
            .filter(|_| model.versions.iter().all(|v| v.phase.on_trial()))
        else {
            return of_the_entry(record, model, true, cluster);
        };
        let workload = model.workload();
        let there = charter.fetches(&version.source);
        let name = version_name(model, version);
        let (refused, why) = match on.server(&model.team, &name, version.replicas).await {
            Ok(Server::Ready) => {
                self.placing.has_come(&workload);
                self.placing.before(&workload, None);
                seen.ready.insert(workload);
                return format!(
                    "placed on {cluster}: its server is ready, and nobody may call it before it is proven"
                );
            }
            Ok(Server::Starting(shown)) => {
                seen.on_its_way.get_or_insert_with(|| workload.clone());
                let mut of = Of {
                    cluster,
                    charter,
                    model,
                    version,
                    shown: &shown,
                    before: Before::default(),
                    now: jiff::Timestamp::now(),
                };
                of.before = self.placing.before(&workload, of.last().as_ref());
                let at = of.read();
                if at != At::Gone {
                    self.placing.has_come(&workload);
                }
                let says = match at {
                    // It comes with a sync of Argo CD's.
                    At::Gone if self.placing.misses(&workload) >= self.apply_within => format!(
                        "{}. It is not on the cluster yet. Ops look at whether Argo CD has applied `{}`, which brings it",
                        of.starts(false),
                        self.models.name
                    ),
                    At::Gone => of.starts(false).to_owned(),
                    At::Goes(says) => says,
                    At::Failing(says) => {
                        self.holds_the_stop(record, model, version, seen);
                        says
                    }
                    At::Fails(fails) => {
                        let why = fails.why.clone();
                        match self.stops(record, charter, platform, model, version, file, fails) {
                            Ok(lead) => {
                                let says = lead.now(cluster, None);
                                seen.leads.push(lead);
                                return says;
                            }
                            Err(e) => {
                                self.say_once(format!("{workload} cannot be stopped: {e}"));
                                format!("its server does not come up: {why}")
                            }
                        }
                    }
                };
                return format!("placed on {cluster}: {says}");
            }
            Ok(Server::Refused(why)) => (true, why),
            Err(why) => (false, why),
        };
        self.say_once(format!("the server of {workload} could not be read: {why}"));
        self.holds_the_stop(record, model, version, seen);
        // The right to look comes with a sync of Argo CD's.
        let unseen = if refused && self.placing.misses(&workload) >= self.apply_within {
            format!(
                "Tenir cannot see its server, since the cluster does not let it. Ops look at whether Argo CD has applied `{}`, which brings that right. The cluster says: `{}`",
                self.app.name,
                quote(&why).unwrap_or_else(|| "nothing".to_owned())
            )
        } else {
            "Tenir cannot see its server now, and asks again by itself".to_owned()
        };
        seen.on_its_way.get_or_insert(workload);
        let files = if there { "its files are there. " } else { "" };
        format!("placed on {cluster}: {files}{unseen}")
    }

    /// Has no server stopped that a change places anew: that one takes it away,
    /// and nobody has to be asked. A stop that is open waits for it, and goes
    /// on where it is refused or was closed.
    async fn stop_only_what_is_not_replaced(
        &self,
        open: &[&ChangeStatus],
        seen: &mut Seen,
    ) -> Result<(), Error> {
        let stops = |l: &Leads| l.step == Step::Stops && l.next.is_now();
        let stopped: Vec<WorkloadRef> = seen
            .leads
            .iter()
            .filter(|l| stops(l))
            .map(|l| l.workload.clone())
            .collect();
        for workload in stopped {
            let mut leads = seen.leads.iter();
            let Some(anew) = leads
                .find(|l| l.workload == workload && l.step == Step::PlacesAgain && l.next.is_now())
            else {
                continue;
            };
            let comes = match open.iter().find(|c| c.change.branch == anew.branch) {
                Some(change) => !matches!(change.gate, Gate::Failed { .. }),
                None => {
                    let found = self.closed.branch(&self.host, &anew.branch).await?;
                    !matches!(found, Branch::Closed(_))
                }
            };
            if comes {
                let mut leads = seen.leads.iter_mut();
                if let Some(stop) = leads.find(|l| l.workload == workload && stops(l)) {
                    stop.next = Next::Later;
                }
            }
        }
        Ok(())
    }

    /// Holds Tenir's open changes of models to what the models lead to now,
    /// then opens the first that is not open. `may` is what this tick lets
    /// them do.
    async fn move_models(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: &[ChangeStatus],
        may: &May,
        seen: &mut Seen,
    ) -> Result<Option<Status>, Error> {
        let cluster = &self.cluster;
        let moves = matches!(may, May::Move | May::NotMerge(_));
        // The way back waits for nothing else, and goes first.
        let passes = |lead: &Leads| lead.step == Step::SendsBack && !matches!(may, May::Look(_));
        seen.leads.sort_by_key(|lead| lead.step != Step::SendsBack);
        let mut open: Vec<&ChangeStatus> = open.iter().collect();
        let is_back = |c: &ChangeStatus| {
            let rest = c.change.branch.strip_prefix(&self.branch_prefix);
            rest.is_some_and(|rest| rest.starts_with(BACK))
        };
        open.sort_by_key(|change| !is_back(change));
        self.stop_only_what_is_not_replaced(&open, seen).await?;
        let mut waits = None;
        let after = may.after().map(|after| format!("after {after}"));
        if let Some(after) = &after {
            // While it waits for something of its own, that is what is said.
            let leads = seen.leads.iter();
            for lead in leads.filter(|l| matches!(l.next, Next::Now(_)) && !passes(l)) {
                let says = lead.later(cluster, None, after);
                seen.said.of(lead, says);
            }
        }
        for change in open.iter().copied() {
            let at = format!("#{}", change.change.number);
            let lead = seen.leads.iter().find(|l| l.branch == change.change.branch);
            let Some(lead) = lead else {
                if moves {
                    self.withdraw_change(
                        change,
                        "The model, its file, what is placed of it or its fetched files are not as they were, and Tenir opens what the model leads to now.",
                    )
                    .await?;
                    self.forget_open();
                }
                continue;
            };
            let passed = change.gate == Gate::Passed;
            let behind = self.host.behind(&change.head).await?;
            let passes = passes(lead);
            let after = after.as_ref().filter(|_| !passes);
            let says = match (&change.gate, after) {
                (Gate::Failed { .. }, _) => {
                    let words = self.gate_words(change).await;
                    lead.now(cluster, Some(&words))
                }
                (_, Some(after)) => lead.later(cluster, Some(&at), after),
                (Gate::Pending | Gate::Passed, None) => lead.now(cluster, Some(&at)),
            };
            let later = matches!(lead.next, Next::Later);
            let mut fits = !behind;
            if (moves || passes)
                && behind
                && let Next::Now(next) = &lead.next
            {
                match self.files_of(record, lead, next, Some(change)).await? {
                    Ok(files) => {
                        // One that passed, or that people have approved, stays
                        // as it is while merging it gives the same. The gate
                        // judges any other anew against main as it is.
                        let keeps = passed
                            || (!change.approvals.is_empty()
                                && !matches!(self.unpassed(change).await, Unpassed::Refuses(_)));
                        fits = keeps && self.fits(record, head, change, &files).await?;
                        if !fits {
                            let (title, again) = (lead.title.clone(), lead.change(files));
                            seen.said.of(lead, says);
                            self.host
                                .rebuild_change(&change.change, &change.head, again)
                                .await?;
                            if keeps {
                                self.say_built_again(change).await;
                            }
                            return Ok(Some(Status::Rebuilt {
                                change: change.change.number,
                                title,
                            }));
                        }
                    }
                    Err(why) => {
                        self.say_once(format!("{at} could not be built again: {why}"));
                    }
                }
            }
            if (*may == May::Move || passes) && passed && fits && !later {
                seen.said.of(lead, says);
                let revision = self.host.merge(&change.change).await?;
                return Ok(Some(Status::Merged {
                    change: change.change.number,
                    revision: revision.0,
                }));
            }
            // While it waits for something else, that is what is said.
            if !later {
                seen.said.of(lead, says);
            }
            let waiting = self.waiting(change.clone()).await;
            waits.get_or_insert(waiting);
        }
        for lead in seen.leads.iter().filter(|lead| moves || passes(lead)) {
            let Next::Now(next) = &lead.next else {
                continue;
            };
            if open.iter().any(|c| c.change.branch == lead.branch) {
                continue;
            }
            let found = self.closed.branch(&self.host, &lead.branch).await?;
            match found {
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
                Branch::Open(_) => continue,
                Branch::Closed(found) => {
                    let says = lead.closed(cluster, found.change.number);
                    seen.said.of(lead, says);
                    continue;
                }
            }
            // One that does not render holds up no other.
            let files = match self.files_of(record, lead, next, None).await? {
                Ok(files) => files,
                Err(why) => {
                    let says = format!("Tenir cannot make the change \"{}\": {why}", lead.title);
                    seen.said.of(lead, says);
                    continue;
                }
            };
            let renews = [
                Step::Proof(proving::Does::Renews),
                Step::Copies(scale::Does::WritesAgain),
                Step::Copies(scale::Does::TakesAway),
            ]
            .contains(&lead.step);
            if platform == &**next && !renews && lead.entry.is_none() && lead.decisions.is_empty() {
                continue;
            }
            let opened = branch::open(&self.host, lead.change(files)).await?;
            let at = format!("#{}", opened.number);
            for (_, asked) in lead.decisions.iter().filter(|(_, d)| d.is_open()) {
                if let Some(notifier) = &self.notifier {
                    let line = format!("A decision for {}: {}", asked.owner, asked.question);
                    let link = notifier.change(opened.number);
                    self.tell(record, &asked.owner, &line, link).await;
                }
            }
            let says = lead.now(cluster, Some(&at));
            seen.said.of(lead, says);
            return Ok(Some(Status::Opened {
                change: opened.number,
                title: lead.title.clone(),
            }));
        }
        Ok(waits)
    }

    /// The files of the change that `lead` makes, or why they cannot be made. A
    /// decision that `open` holds already stays as people read it there: made
    /// again, it would have another time and maybe other words.
    async fn files_of(
        &self,
        record: &Snapshot,
        lead: &Leads,
        next: &Platform,
        open: Option<&ChangeStatus>,
    ) -> Result<Result<tenir_githost::Files, String>, Error> {
        // A question about a model that serves changes nothing that serves.
        let platform = if lead.step.only_asks() {
            Ok(tenir_githost::Files::new())
        } else {
            execute::platform_files(record, &self.cluster, &self.packs, next)
        };
        let made = platform.and_then(|files| Ok((files, stopped::files(&lead.decisions)?)));
        let (mut files, mut decisions) = match made {
            Ok(made) => made,
            Err(why) => return Ok(Err(why)),
        };
        if let Some(open) = open.filter(|_| !decisions.is_empty()) {
            let (there, _) = self.source.record(&open.head).await?;
            for (path, bytes) in &mut decisions {
                let there = there.files.get(path);
                if let Some(there) = there.filter(|b| record.files.get(path) != Some(*b)) {
                    *bytes = Some(there.clone());
                }
            }
        }
        files.extend(decisions);
        if let Some((id, entry)) = &lead.entry {
            let path = RecordPath::ChangelogEntry {
                cluster: self.cluster.clone(),
                entry: id.clone(),
            };
            // So does the entry of a switch, whose last times are those of the
            // change that ends it.
            if let Some(open) = open.filter(|_| is_of_a_switch(id)) {
                let (there, _) = self.source.record(&open.head).await?;
                if let Some(there) = there.files.get(&path.to_string()) {
                    files.insert(path.to_string(), Some(there.clone()));
                    return Ok(Ok(files));
                }
            }
            match serde_saphyr::to_string(entry) {
                Ok(text) => files.insert(path.to_string(), Some(text.into_bytes())),
                Err(why) => return Ok(Err(why.to_string())),
            };
        }
        Ok(Ok(files))
    }

    /// Has the status say `said` of the models from now on: its views were
    /// made before this part of the tick.
    fn say_models(
        &self,
        record: &Snapshot,
        said: BTreeMap<WorkloadRef, String>,
        mut gets: BTreeMap<WorkloadRef, Gets>,
    ) {
        let said: BTreeMap<WorkloadRef, Said> = said
            .into_iter()
            .filter_map(|(workload, words)| {
                let by_record = by_the_record(record, &self.cluster, &workload)?;
                let gets = gets.remove(&workload).unwrap_or_default();
                let said = Said {
                    by_record,
                    words,
                    gets,
                };
                Some((workload, said))
            })
            .collect();
        if let Ok(mut views) = self.views.lock()
            && let Some(views) = views.as_mut()
        {
            crate::state::name_models(&mut views.workloads, record, &self.cluster, &said);
            crate::state::name_gate(&mut views.workloads, &self.gate.words());
            // Another step of the tick starts its words again from these.
            if let Ok(mut bases) = self.view_bases.lock() {
                for view in &views.workloads {
                    if said.keys().any(|w| w.to_string() == view.workload) {
                        bases.insert(view.workload.clone(), view.because.clone());
                    }
                }
            }
        }
        if let Ok(mut last) = self.placing.said.lock() {
            *last = said;
        }
    }
}

impl Leads {
    /// `says` with why, where the status says that too. The number of the pull
    /// request comes after it, so that whoever adds what that one waits for can
    /// put it at the end.
    fn with_why(&self, cluster: &Name, says: String) -> String {
        let Some(why) = &self.why else {
            return says;
        };
        if self.step.is_beside_what_they_get() || self.step.is_of_the_next() {
            return format!("{why}. {says}");
        }
        let before = self.step.before(cluster);
        let does = says.strip_prefix(&before).unwrap_or(&says);
        let before = before.strip_suffix(", and ").unwrap_or(&before);
        format!("{before}. What went wrong: {why}. {does}")
    }

    pub(super) fn now(&self, cluster: &Name, at: Option<&str>) -> String {
        self.with_why(cluster, self.step.now(cluster, at))
    }

    fn later(&self, cluster: &Name, at: Option<&str>, then: &str) -> String {
        self.with_why(cluster, self.step.later(cluster, at, then))
    }

    /// What it waits for before it is made.
    pub(super) fn waits(&self, cluster: &Name, then: &str) -> String {
        if self.step.is_of_the_next() {
            return self.later(cluster, None, then);
        }
        self.step.later(cluster, None, then)
    }

    pub(super) fn closed(&self, cluster: &Name, number: u64) -> String {
        self.with_why(cluster, self.step.closed(cluster, number))
    }

    fn change(&self, files: tenir_githost::Files) -> NewChange {
        NewChange {
            branch: self.branch.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
            files,
        }
    }
}

/// What the pull request that places a model says.
fn placed_words(workload: &WorkloadRef, entry: &PlacedModel, cluster: &Name) -> String {
    let Some(version) = entry.versions.first() else {
        return String::new();
    };
    let first = match (&version.phase, &entry.volume_size) {
        (ModelPhase::Fetching, Some(size)) => format!(
            "Its files are fetched first, into a volume of {size}, and no GPU is held meanwhile. A second change starts its server once they are all there."
        ),
        _ => "Its server holds the GPUs from the start.".to_owned(),
    };
    format!(
        "`{workload}` is accepted. This places it on {cluster}: one copy of `{}` on {} `{}`, for a prompt and its answer of {} tokens at most, together. {first} It answers nobody before it is proven.",
        version.source, version.gpu.count, version.gpu.kind, version.max_model_len
    )
}
