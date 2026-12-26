// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The change executor: one pull request per step. After a step merges, it
//! waits until the GitOps engine reports the revision applied and healthy,
//! runs the step's checks and records their evidence, then opens the next
//! step, or closes the change: in the first step of the plan's next change
//! when the keeper opens one in the same tick, and otherwise in a pull
//! request of its own. A failed check undoes
//! the step by its undo kind and opens a decision for ops. A pull request
//! closed without a merge is a declined change, and the same change is not
//! opened again.
//!
//! Every transition is a new record: the platform file, the changelog
//! entry, a decision when one is needed, and the generated tree rendered
//! from them; the pull request carries the files that differ.

use std::collections::BTreeMap;
use std::future::Future;

use tenir_cluster::gitops::ObjectRef;
use tenir_githost::{Files, NewChange};
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render_with};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, StepResult};
use tenir_record::decision::{Crew, DecisionKind, DecisionOption};
use tenir_record::platform::{Component, InChange, Phase, Platform};
use tenir_record::values::Timestamp;
use tenir_record::{ChangelogEntry, Decision, Id, Name, RecordPath, Snapshot, Version};

/// A team whose session driver has no replica that leads, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverDown {
    pub team: Name,
    pub why: String,
}

/// Runs a step's platform checks, and looks at what the cluster
/// runs already before a component's install.
pub trait Checker {
    fn check(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> impl Future<Output = Vec<CheckRecord>> + Send;

    /// One look at the step's Jobs that have failed, or a try of which has:
    /// how many tries they had, and what the last one said.
    fn tried(
        &self,
        _cluster: &Name,
        _component: &Component,
        _pack: &Pack,
        _step: &Step,
    ) -> impl Future<Output = Vec<CheckRecord>> + Send {
        async { Vec::new() }
    }

    /// The step's pull check, where a pod of the step waits to pull Tenir's
    /// image under a pull Secret that the charter names: its record, with
    /// the kubelet's cause. `Unknown` while the registry refuses the caller
    /// or the cause is not known yet: the words say the Secret, the
    /// namespace and that the user makes it there, and the step waits on it
    /// and is not late meanwhile. `Failed` for any other cause: the step's
    /// time runs as for any step. Asked while the step is not yet applied
    /// and healthy, as its other checks are not. Nothing when the step has
    /// no such check, when no pod waits, or when the cluster could not be
    /// read.
    fn step_pull_wait(
        &self,
        _cluster: &Name,
        _component: &Component,
        _pack: &Pack,
        _step: &Step,
    ) -> impl Future<Output = Option<CheckRecord>> + Send {
        async { None }
    }

    /// What an operator reads when the session driver's pods in `namespace`
    /// wait to pull `image`, Tenir's image, and the charter names the pull
    /// Secret `secret` for it. Nothing when no such pod waits.
    fn driver_pull_wait(
        &self,
        _namespace: &str,
        _secret: &str,
        _image: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// Whether every door pod holds `version`, the routes that the record's
    /// head renders: the door pack's check `routes` (`routesHeld`), asked
    /// for that version rather than for the one the door's ConfigMap holds
    /// now, which lags while Argo CD has not applied the change. `Failed`
    /// names each pod that lags. Nothing when it is not asked.
    fn door_holds(
        &self,
        _cluster: &Name,
        _door: &Component,
        _pack: &Pack,
        _version: &str,
    ) -> impl Future<Output = Option<CheckRecord>> + Send {
        async { None }
    }

    /// Why the pods of the Deployment `deployment` in `namespace` are not all
    /// new and available yet. Nothing once they are, and when it is not asked.
    fn rolling(
        &self,
        _namespace: &str,
        _deployment: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// Whether a team's session driver can hold an agent's file: the
    /// agent's ConfigMap `config_map` in `namespace` holds `file`, the file
    /// the record's head renders, and the driver's Deployment there is
    /// ready. Nothing on the cluster says that the driver has read it: it
    /// reads its agents' ConfigMaps once a pass. Nothing when it is not
    /// asked.
    fn driver_holds(
        &self,
        _namespace: &str,
        _config_map: &str,
        _file: &str,
    ) -> impl Future<Output = Option<CheckRecord>> + Send {
        async { None }
    }

    /// The template of each actor in an Agent Substrate atespace, every
    /// actor in any state; an error when they could not be read, which
    /// this default always is: a checker made for tests alone reads no
    /// actors, and the keeper then drops no version.
    fn actor_templates(
        &self,
        atespace: &str,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        let _ = atespace;
        async { Err("this checker reads no actors of Agent Substrate".to_owned()) }
    }

    /// The teams among `teams` whose session driver has no replica that
    /// leads: its Lease has no holder, its holder is no ready pod of the
    /// driver's Deployment, or the keeper has not seen it renewed within its
    /// duration. Empty when every driver leads, and when the checker does
    /// not ask: this default and `NoChecks` do not, and let every step that
    /// restarts workers go, which suits checkers made for tests alone. The
    /// keeper's production checker, `PlatformChecks`, asks the cluster.
    fn drivers_down(&self, _teams: &[Name]) -> impl Future<Output = Vec<DriverDown>> + Send {
        async { Vec::new() }
    }

    /// Whether [`Checker::drivers_down`] asks the cluster, so that its empty
    /// answer means that every driver leads. This default and `NoChecks` do
    /// not ask: from them the keeper lets a step go, and never writes that a
    /// driver leads.
    fn reads_drivers(&self) -> bool {
        false
    }

    /// The nodes' room: what the schedulable nodes can give pods, less what
    /// the pods bound to them request. Nothing when it could not be read.
    fn capacity(&self) -> impl Future<Output = Option<crate::checks::platform::Room>> + Send {
        async { None }
    }

    /// What a step that is not ready waits for, in the cluster's own words,
    /// or what is still waiting where the cluster gives no reason. Nothing
    /// when nothing waits, or when it is not asked.
    fn held(
        &self,
        _cluster: &Name,
        _component: &Component,
        _pack: &Pack,
        _step: &Step,
    ) -> impl Future<Output = Option<crate::checks::waits::StepWait>> + Send {
        async { None }
    }

    fn survey(
        &self,
        _cluster: &Name,
        _component: &Component,
        _pack: &Pack,
    ) -> impl Future<Output = crate::adopt::Found> + Send {
        async { crate::adopt::Found::Nothing }
    }
}

/// The next record and the pull request that brings it.
pub struct Transition {
    pub platform: Platform,
    pub entry: (Id, ChangelogEntry),
    /// The entry of the change before this one, closed in the same pull
    /// request: that change ends as this one starts.
    pub closes: Option<(Id, ChangelogEntry)>,
    pub decision: Option<(Id, Decision)>,
    pub branch: String,
    pub title: String,
    pub body: String,
}

/// The files a transition changes, against the record at the head.
pub fn files(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    t: &Transition,
) -> Result<Files, String> {
    let mut next = record.clone();
    next.platforms.insert(cluster.clone(), t.platform.clone());
    next.changelog
        .insert((cluster.clone(), t.entry.0.clone()), t.entry.1.clone());
    let mut files: Files = BTreeMap::new();
    let yaml = |value: &dyn erased::Yaml| value.yaml();
    if record.platforms.get(cluster) != Some(&t.platform) {
        files.insert(
            RecordPath::Platform {
                cluster: cluster.clone(),
            }
            .to_string(),
            Some(yaml(&t.platform).into_bytes()),
        );
    }
    files.insert(
        RecordPath::ChangelogEntry {
            cluster: cluster.clone(),
            entry: t.entry.0.clone(),
        }
        .to_string(),
        Some(yaml(&t.entry.1).into_bytes()),
    );
    if let Some((id, entry)) = &t.closes {
        next.changelog
            .insert((cluster.clone(), id.clone()), entry.clone());
        files.insert(
            RecordPath::ChangelogEntry {
                cluster: cluster.clone(),
                entry: id.clone(),
            }
            .to_string(),
            Some(yaml(entry).into_bytes()),
        );
    }
    if let Some((id, decision)) = &t.decision {
        next.decisions.insert(id.clone(), decision.clone());
        files.insert(
            RecordPath::Decision { id: id.clone() }.to_string(),
            Some(yaml(decision).into_bytes()),
        );
    }
    rendered(record, &next, cluster, packs, files).map_err(|why| {
        match unrendered_agent(record, cluster, packs, &t.platform) {
            Some(agent) => format!(
                "the placed agent {agent} no longer renders, and every change of the platform waits until its entry is mended: {why}"
            ),
            None => why,
        }
    })
}

/// The files of a change that brings only a new platform file, such as a
/// workload placed on the platform, against the record at the head.
///
/// When it does not render because of an agent already placed, whose entry
/// no longer renders, the error names that agent.
pub fn platform_files(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    platform: &Platform,
) -> Result<Files, String> {
    files_of(record, cluster, packs, platform).map_err(|why| {
        match unrendered_agent(record, cluster, packs, platform) {
            Some(agent) => format!(
                "the placed agent {agent} no longer renders, and every change of the platform waits until its entry is mended: {why}"
            ),
            None => why,
        }
    })
}

/// The agent placed on `record`'s platform, and still on `platform`,
/// without which `platform` renders: the one whose entry no longer renders.
/// Nothing when `platform` renders, or when no such agent alone explains
/// why it does not.
pub fn unrendered_agent(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    platform: &Platform,
) -> Option<tenir_record::values::WorkloadRef> {
    let placed = record.platforms.get(cluster)?;
    if files_of(record, cluster, packs, platform).is_ok() {
        return None;
    }
    platform
        .agents
        .iter()
        .filter(|a| placed.agents.iter().any(|p| p.workload == a.workload))
        .find(|a| {
            let mut without = platform.clone();
            without.agents.retain(|b| b.workload != a.workload);
            files_of(record, cluster, packs, &without).is_ok()
        })
        .map(|a| a.workload.clone())
}

fn files_of(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    platform: &Platform,
) -> Result<Files, String> {
    let mut next = record.clone();
    next.platforms.insert(cluster.clone(), platform.clone());
    let mut files: Files = BTreeMap::new();
    files.insert(
        RecordPath::Platform {
            cluster: cluster.clone(),
        }
        .to_string(),
        Some(erased::Yaml::yaml(platform).into_bytes()),
    );
    rendered(record, &next, cluster, packs, files)
}

/// `files` with the generated tree of `next`, and what differs from `record`.
fn rendered(
    record: &Snapshot,
    next: &Snapshot,
    cluster: &Name,
    packs: &Index,
    mut files: Files,
) -> Result<Files, String> {
    let tree = render_with(next, record, cluster, packs, &ArgoCd).map_err(|errors| {
        errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    for (path, bytes) in &tree.files {
        let path = path.to_string();
        if record.files.get(&path) != Some(bytes) {
            files.insert(path, Some(bytes.clone()));
        }
    }
    for path in record.files.keys() {
        if let Ok(parsed @ RecordPath::Generated { .. }) = RecordPath::parse(path)
            && parsed.cluster() == Some(cluster)
            && !tree.files.contains_key(&parsed)
        {
            files.insert(path.clone(), None);
        }
    }
    files.retain(|path, bytes| record.files.get(path) != bytes.as_ref());
    Ok(files)
}

/// Whether the record holds a declined change with this stem.
pub fn declined(record: &Snapshot, cluster: &Name, stem: &str) -> bool {
    declined_as(record, cluster, stem).is_some()
}

/// The changelog entry of a declined change with this stem.
pub fn declined_as<'r>(record: &'r Snapshot, cluster: &Name, stem: &str) -> Option<&'r Id> {
    let found = record.changelog.iter().find(|((c, id), entry)| {
        c == cluster
            && entry.outcome == Some(tenir_record::changelog::Outcome::Declined)
            && of_stem(id.as_str(), stem)
    });
    found.map(|((_, id), _)| id)
}

/// Whether the changelog entry `id` is one of a change with this stem: the
/// stem itself, or `<stem>-<n>` for a later episode of the same change.
pub fn of_stem(id: &str, stem: &str) -> bool {
    id == stem
        || id
            .strip_prefix(stem)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
}

/// Whether a failed step of `planned` may take the cluster's whole tree back
/// to the commit the change began from: an upgrade whose every step undoes
/// by a revert. No shipped pack's upgrade does: AX's and Agent Substrate's
/// back their databases up and are restored from there. Such a change begins
/// from a commit where no other change is under way, so that going back to
/// it leaves no change half done.
pub fn goes_back_whole(planned: &crate::plan::Planned) -> bool {
    planned.phase == Phase::Upgrade
        && planned
            .steps
            .iter()
            .all(|s| s.undo == tenir_record::UndoKind::Revert)
}

/// Whether `entry`, a changelog entry's id or a branch named after one, is
/// a change of a component's: what `stem` names, an adoption, or a first
/// build of the whole platform. Tenir's
/// other changes name their kind first, such as `place/` or `repair/`.
pub fn of_a_component(entry: &str) -> bool {
    !entry.contains('/')
        && [
            "install-",
            "upgrade-",
            "remove-",
            "adopt-",
            "build-",
            crate::plan::SETTINGS,
        ]
        .iter()
        .any(|verb| entry.starts_with(verb))
}

/// The stem of a planned change's changelog entry ids.
pub fn stem(planned: &crate::plan::Planned) -> String {
    let verb = match planned.phase {
        Phase::Install => "install",
        Phase::Upgrade => "upgrade",
        Phase::Remove => "remove",
    };
    format!(
        "{verb}-{}-{}",
        planned.component.name,
        planned.component.version.to_lowercase().replace('.', "-")
    )
}

/// The files of a transition that reverts the cluster's tree to `to`, the
/// record at the revision where the change under way began: every file
/// under `platform/<cluster>/` as it was committed there, with the
/// transition's changelog entry and decision. Nothing renders, since a
/// release renders only its own versions.
pub fn reverted_files(record: &Snapshot, cluster: &Name, to: &Snapshot, t: &Transition) -> Files {
    let prefix = format!("platform/{cluster}/");
    let mut files: Files = BTreeMap::new();
    for (path, bytes) in &to.files {
        if path.starts_with(&prefix) && record.files.get(path) != Some(bytes) {
            files.insert(path.clone(), Some(bytes.clone()));
        }
    }
    for path in record.files.keys() {
        if path.starts_with(&prefix) && !to.files.contains_key(path) {
            files.insert(path.clone(), None);
        }
    }
    files.insert(
        RecordPath::ChangelogEntry {
            cluster: cluster.clone(),
            entry: t.entry.0.clone(),
        }
        .to_string(),
        Some(erased::Yaml::yaml(&t.entry.1).into_bytes()),
    );
    if let Some((id, entry)) = &t.closes {
        files.insert(
            RecordPath::ChangelogEntry {
                cluster: cluster.clone(),
                entry: id.clone(),
            }
            .to_string(),
            Some(erased::Yaml::yaml(entry).into_bytes()),
        );
    }
    if let Some((id, decision)) = &t.decision {
        files.insert(
            RecordPath::Decision { id: id.clone() }.to_string(),
            Some(erased::Yaml::yaml(decision).into_bytes()),
        );
    }
    files
}

pub fn new_change(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    t: &Transition,
) -> Result<NewChange, String> {
    Ok(NewChange {
        branch: t.branch.clone(),
        title: t.title.clone(),
        body: t.body.clone(),
        files: files(record, cluster, packs, t)?,
    })
}

/// The steps of a component's change, in order.
/// A phase's steps; an upgrade's from the version it moves from.
pub fn phase_steps<'p>(pack: &'p Pack, phase: Phase, from: &str) -> Vec<&'p Step> {
    match phase {
        Phase::Install => pack.steps.install.iter().collect(),
        Phase::Upgrade => pack.upgrade_steps(from),
        Phase::Remove => pack.steps.remove.iter().collect(),
    }
}

/// How many tries `step` has had in a change's entry: one for each time it
/// started. A step runs again when ops answer `retry` to its failure.
pub fn tries(entry: &ChangelogEntry, step: &str) -> usize {
    entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == step)
        .count()
        .max(1)
}

/// What the names of try `n` of a step end with: nothing for the first,
/// whose names stay as they were, and `-<n>` for a later one.
pub fn try_suffix(n: usize) -> String {
    if n > 1 {
        format!("-{n}")
    } else {
        String::new()
    }
}

/// The id of the decision about the failure of try `n` of `step`. Each
/// failure has a decision of its own, since one is answered only once.
pub fn failed_decision_id(entry: &Id, step: &str, n: usize) -> String {
    format!("{entry}-{step}-check{}", try_suffix(n))
}

/// The Jobs that `step` of `component` has in the record's tree, as
/// `<namespace>/<name>`.
pub fn step_jobs(record: &Snapshot, cluster: &Name, component: &Name, step: &Step) -> Vec<String> {
    let mut tree = tenir_packs::render::Generated::default();
    for (path, bytes) in &record.files {
        if let Ok(parsed @ RecordPath::Generated { .. }) = RecordPath::parse(path)
            && parsed.cluster() == Some(cluster)
        {
            tree.files.insert(parsed, bytes.clone());
        }
    }
    tenir_packs::render::step_objects(&tree, cluster, component, step)
        .into_iter()
        .filter(|o| o.kind == "Job")
        .map(|o| format!("{}/{}", o.namespace, o.name))
        .collect()
}

/// A decision for ops about a step whose checks failed. `jobs` are the
/// step's Jobs, which `retry` deletes and applies anew, so that they run
/// once more: a Job whose manifest stays the same never runs again.
pub fn failed_decision(
    cluster: &Name,
    component: &Component,
    phase: Phase,
    step: &str,
    jobs: &[String],
    evidence: &str,
    now: Timestamp,
) -> Decision {
    // The summary is a button's label in Slack, so it stays short; the
    // cost names the Jobs.
    let (retry, retry_cost) = match jobs {
        [] => (
            format!("Check the {step} step again."),
            "None, if the cause has gone.".to_owned(),
        ),
        [job] => (
            format!("Run the {step} step again: its Job is deleted, then applied anew."),
            format!(
                "{job} runs once more, in two pull requests judged as the step was. Nothing else, if the cause has gone."
            ),
        ),
        jobs => (
            format!("Run the {step} step again: its Jobs are deleted, then applied anew."),
            format!(
                "{} run once more, in two pull requests judged as the step was. Nothing else, if the cause has gone.",
                jobs.join(", ")
            ),
        ),
    };
    let (leave, cost, fallback) = match phase {
        Phase::Install => (
            format!("Leave {} out for now.", component.name),
            "The workloads that need it do not run.".to_owned(),
            format!("{} stays out of the platform.", component.name),
        ),
        Phase::Upgrade => (
            format!("Keep {} at {} for now.", component.name, component.version),
            "It goes without what the new version brings.".to_owned(),
            format!("{} stays at {}.", component.name, component.version),
        ),
        Phase::Remove => (
            format!("Keep {} for now.", component.name),
            "It goes on taking the cluster's resources.".to_owned(),
            format!("{} stays as it is.", component.name),
        ),
    };
    Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Ops,
        cause: format!(
            "check/{}/{}/{step}",
            component.name,
            moving_to(component, phase)
        ),
        about: None,
        question: format!(
            "The {step} step of {} {} failed its checks: {evidence}",
            component.name, component.version
        ),
        options: vec![
            DecisionOption {
                id: Name::new("retry").expect("a name"),
                summary: retry,
                cost: retry_cost,
            },
            DecisionOption {
                id: Name::new("leave").expect("a name"),
                summary: leave,
                cost,
            },
        ],
        fallback,
        opened_at: now,
        answer: None,
        withdrawn: None,
    }
}

/// What it means to be without `component` while its files are gone and its
/// objects go.
fn without(component: &str) -> &'static str {
    match component {
        "kserve" => {
            " Without KServe no model is started or changed, and an LLMInferenceService that is left does not go by itself: only KServe takes its finalizer off."
        }
        "cert-manager" => {
            " Without cert-manager nobody's certificate is renewed, and each ends on its date. Its namespace and its kinds stay."
        }
        "keda" => " Without KEDA each model keeps the copies that it has. Its kinds stay.",
        _ => "",
    }
}

/// What ops answer about a removal whose files went first, to let it go on
/// without being asked again. It is no `leave`: that one keeps a version out
/// ([`left`]), and this one keeps nothing.
const WAIT: &str = "wait";

/// What is so of a removal of `component` whose files went first and that is
/// not over, as sentences: `left` is what Argo CD still has to delete of it,
/// when it says, `failed` its last sync's failure, and `why` its words for
/// the application.
pub fn not_over(
    component: &Component,
    left: Option<&[ObjectRef]>,
    failed: Option<&str>,
    why: &str,
) -> String {
    const NAMED: usize = 5;
    let what = format!("{} {}", component.name, component.version);
    // The words for the application are those of the failed sync, where one
    // failed.
    let why = failed.map_or_else(|| format!(": {why}"), |_| String::new());
    let state = match left {
        Some([]) => format!(
            "Nothing of {what} is left that Argo CD deletes, but the removal ends only once the application tenir-serving is in sync{why}."
        ),
        Some(left) => {
            let named: Vec<String> = left.iter().take(NAMED).map(ToString::to_string).collect();
            let more = match left.len().saturating_sub(NAMED) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            format!(
                "{what} is not gone yet. Still on the cluster: {}{more}.",
                named.join(", ")
            )
        }
        None => format!(
            "The removal of {what} is not over, and Argo CD does not say what is left of it{why}."
        ),
    };
    state + &sync_failed("tenir-serving", failed)
}

/// What Argo CD does after a sync of `app` that failed, when one did.
fn sync_failed(app: &str, failed: Option<&str>) -> String {
    failed
        .map(|failed| {
            format!(
                " Argo CD's sync failed: {failed}. It does not try the same commit again: it tries the next one on main, or this one once ops sync {app} in Argo CD."
            )
        })
        .unwrap_or_default()
}

/// The same of the door in front of models, whose own objects are gone while
/// its routes are not.
pub fn routes_left(component: &Component, failed: Option<&str>, why: &str) -> String {
    let why = failed.map_or_else(|| format!(": {why}"), |_| String::new());
    format!(
        "The removal of {} {} ends once Argo CD has deleted its routes, and the application tenir-models, which has them, is not in sync{why}.{}",
        component.name,
        component.version,
        sync_failed("tenir-models", failed)
    )
}

/// The same where Argo CD has no application for it.
pub fn nothing_deletes(component: &Component) -> String {
    format!(
        "Argo CD has no application tenir-serving, so nothing deletes what {} {} brought. The application tenir-system brings that one back: look at it first.",
        component.name, component.version
    )
}

/// Changes `decision`, about a removal that failed, for a component whose
/// files the removal took first (`Pack::leaves_first`): no answer keeps it,
/// so nothing here says that it stays. `state` is what is so of it now.
pub fn already_leaving(decision: &mut Decision, component: &Component, state: &str, minutes: u64) {
    let name = &component.name;
    decision.question = format!(
        "{state} Its files have left the record, so no answer keeps it.{}",
        without(component.pack.as_str())
    );
    decision.options = vec![
        DecisionOption {
            id: Name::new("retry").expect("a name"),
            summary: format!("Ask again if it is not over in {minutes} minutes."),
            cost: "Until then nothing else for models changes.".into(),
        },
        DecisionOption {
            id: Name::new(WAIT).expect("a name"),
            summary: "Go on without asking again.".into(),
            cost: format!(
                "Nothing else for models changes for as long as something holds the removal, such as a finalizer on an object that is left. Only a new install brings {name} back."
            ),
        },
    ];
    decision.fallback = format!(
        "What models run on waits as after {WAIT}, and Tenir takes the question back once the removal is over. Only a new install brings {name} back."
    );
}

/// Whether ops answered `WAIT` to the failure of the last try of the step
/// that `change` is at, or Tenir took that question back. After that one the
/// step is tried again when it does not end ([`taken_back`]).
pub fn waits_for_the_engine(record: &Snapshot, cluster: &Name, change: &InChange) -> bool {
    let step = change.step.as_str();
    let tries = record
        .changelog
        .get(&(cluster.clone(), change.entry.clone()))
        .map_or(1, |e| tries(e, step));
    let asked = failed_decision_id(&change.entry, step, tries);
    record.decisions.iter().any(|(id, decision)| {
        id.as_str() == asked
            && (decision.withdrawn.is_some()
                || decision
                    .answer
                    .as_ref()
                    .is_some_and(|a| a.option.as_str() == WAIT))
    })
}

/// When Tenir took back the question about the failure of try `n` of the step
/// that `change` is at.
pub fn taken_back(record: &Snapshot, change: &InChange, n: usize) -> Option<Timestamp> {
    let asked = failed_decision_id(&change.entry, change.step.as_str(), n);
    let mut decisions = record.decisions.iter();
    let (_, decision) = decisions.find(|(id, _)| id.as_str() == asked)?;
    Some(decision.withdrawn.as_ref()?.at)
}

/// The version a change moves a component to: an upgrade's target, or the
/// version it installs or removes.
pub(crate) fn moving_to(component: &Component, phase: Phase) -> &str {
    match (
        phase,
        component.change.as_ref().and_then(|c| c.target.as_ref()),
    ) {
        (Phase::Upgrade, Some(target)) => target,
        _ => &component.version,
    }
}

/// Whether ops left a component out at `version`: they answered a
/// decision about a failed step of its change to that version with
/// `leave`. A change to another version is planned again.
pub fn left(record: &Snapshot, cluster: &Name, component: &str, version: &str) -> bool {
    let cause = format!("check/{component}/{version}/");
    record.decisions.values().any(|d| {
        &d.cluster == cluster
            && d.cause.starts_with(&cause)
            && d.answer
                .as_ref()
                .is_some_and(|a| a.option.as_str() == "leave")
    })
}

/// The decision in which ops answered `leave` about a settings change of
/// the values whose stem is `stem`, after a step of one of its episodes
/// failed: `<stem>[-<n>]-<step>-check[-<n>]`. Such an answer holds those
/// values, not every later settings change of the component: a change of
/// other values has another stem.
pub fn left_settings<'r>(record: &'r Snapshot, cluster: &Name, stem: &str) -> Option<&'r Id> {
    record
        .decisions
        .iter()
        .find(|(id, d)| {
            &d.cluster == cluster
                && d.answer
                    .as_ref()
                    .is_some_and(|a| a.option.as_str() == "leave")
                && id
                    .as_str()
                    .strip_prefix(stem)
                    .and_then(|rest| rest.strip_prefix('-'))
                    .map(|rest| match rest.split_once('-') {
                        Some((n, after))
                            if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) =>
                        {
                            after
                        }
                        _ => rest,
                    })
                    .is_some_and(|step| {
                        step.split_once("-check")
                            .is_some_and(|(step, _)| !step.is_empty())
                    })
        })
        .map(|(id, _)| id)
}

/// Whether an unanswered decision holds back a component.
pub fn held_back(record: &Snapshot, cluster: &Name, component: &str) -> bool {
    Name::new(component).is_ok_and(|component| holding(record, cluster, &component).is_some())
}

/// The unanswered decision that holds back a component.
pub fn holding<'r>(
    record: &'r Snapshot,
    cluster: &Name,
    component: &Name,
) -> Option<(&'r Id, &'r Decision)> {
    let cause = format!("check/{component}/");
    record
        .decisions
        .iter()
        .find(|(_, d)| &d.cluster == cluster && d.is_open() && d.cause.starts_with(&cause))
}

/// Whether the last try of `step` failed.
pub fn last_try_failed(entry: &ChangelogEntry, step: &str) -> bool {
    entry
        .steps
        .iter()
        .rev()
        .find(|s| s.id.as_str() == step)
        .is_some_and(|s| s.result == Some(StepResult::Failed))
}

/// A changelog entry id that the record does not use yet, from a stem.
pub fn entry_id(record: &Snapshot, cluster: &Name, stem: &str) -> Id {
    let taken = |id: &str| {
        record
            .changelog
            .keys()
            .any(|(c, e)| c == cluster && e.as_str() == id)
    };
    let mut candidate = stem.to_owned();
    let mut n = 2;
    while taken(&candidate) {
        candidate = format!("{stem}-{n}");
        n += 1;
    }
    Id::new(candidate).expect("a valid id")
}

/// YAML for the record's files, in the record's own field order.
mod erased {
    pub trait Yaml {
        fn yaml(&self) -> String;
    }
    impl<T: serde::Serialize> Yaml for T {
        fn yaml(&self) -> String {
            serde_saphyr::to_string(self).expect("record files serialise")
        }
    }
}

/// The platform that reverts Tenir's change `entry`. A change that moved
/// a component names, in its marker, the commit it began from: the
/// component goes back to what it was there, and the rest of the
/// platform stays as it is now. A change without a marker goes back to
/// the parent of the revision its first step was checked at.
pub async fn reverting<S: crate::RecordSource + Sync>(
    source: &S,
    record: &Snapshot,
    cluster: &Name,
    entry: &str,
) -> Result<Option<Platform>, crate::Error> {
    let Some((_, found)) = record
        .changelog
        .iter()
        .find(|((c, id), _)| c == cluster && id.as_str() == entry)
    else {
        return Ok(None);
    };
    let Some(revision) = found.steps.iter().find_map(|s| s.revision.clone()) else {
        return Ok(None);
    };
    let (checked, _) = source
        .record(&tenir_githost::Revision(revision.clone()))
        .await?;
    let moved = checked.platforms.get(cluster).and_then(|p| {
        p.components.iter().find_map(|c| {
            let change = c.change.as_ref()?;
            (change.entry.as_str() == entry)
                .then(|| (c.name.clone(), change.from.clone()))
                .and_then(|(name, from)| Some((name, from?)))
        })
    });
    if let Some((name, from)) = moved {
        let (began, _) = source.record(&tenir_githost::Revision(from)).await?;
        let Some(now) = record.platforms.get(cluster) else {
            return Ok(None);
        };
        let was = began
            .platforms
            .get(cluster)
            .and_then(|p| p.component(name.as_str()))
            .cloned();
        let mut next = now.clone();
        match (was, next.components.iter().position(|c| c.name == name)) {
            (Some(was), Some(at)) => next.components[at] = was,
            (Some(was), None) => next.components.push(was),
            (None, Some(at)) => {
                next.components.remove(at);
            }
            (None, None) => {}
        }
        return Ok(Some(next));
    }
    let (before, _) = source
        .record(&tenir_githost::Revision(format!("{revision}^")))
        .await?;
    Ok(before.platforms.get(cluster).cloned())
}
