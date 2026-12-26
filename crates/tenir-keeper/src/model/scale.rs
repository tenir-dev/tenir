// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How many copies of a model serve, and who counts them.
//!
//! Between which numbers a model runs, and at how many calls one more copy
//! comes, is worked out from the record alone
//! ([`tenir_record::model::scaling`]), and written into its entry. From then on
//! KEDA counts the copies, by the numbers that the servers say of themselves.
//! Tenir reads the count that is there, says it, and changes none of it.
//!
//! One party counts them at any time:
//!
//! 1. While one version serves, KEDA does, also while another is fetched and
//!    proven beside it. That one has the copy that is kept free, and its number
//!    never changes.
//! 2. Before the callers move, the number of the older one is fixed at what runs,
//!    in a change of its own. Its callers move only once nothing scales it on the
//!    cluster any more. From there on both numbers are the steps' to change
//!    (`super::beside`).
//! 3. Once the newer one alone serves, its copies follow its callers by its own
//!    proof.
//!
//! A model that leaves goes the same way: its number is fixed, and it goes once
//! what scaled it is gone. KEDA lets that go only while it watches the team's
//! namespace, which would hang for ever otherwise.
//!
//! When KEDA gets no number, the copies stay as they are. The status says so, and
//! when it lasts for [`LASTS`], ops are asked once.
//!
//! All of it is worked out on each tick from the record and the cluster, and the
//! keeper's memory has none of it.

use jiff::SignedDuration;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::api::DynamicObject;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_packs::render::model_scale::prometheus_address;
use tenir_record::decision::{Crew, Decision, DecisionKind, Withdrawn};
use tenir_record::model::scaling::{self, HEADROOM, Scaling};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Id, Name, RecordPath, RelPath, Snapshot, Tree, Version};

use super::place::{ASK, Leads, Next, Seen, Step};
use super::proving::{From, asks, id_of, option};
use crate::checks::waits::{self, quote};
use crate::execute::{Checker, platform_files};
use crate::state::CardLine;
use crate::{Keeper, RecordSource, plan};

/// The kind of the changes that set how many copies a model has.
pub(super) const SCALE: &str = "scale-model/";

/// For how long nothing scales a model before ops are asked.
const LASTS: SignedDuration = SignedDuration::from_hours(1);

/// The options of that question.
const REPAIR: &str = "repair";
const LEAVE: &str = "leave";

/// What the cluster says of the copies of one version.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Copies {
    /// How many there are to be now, or nothing while its Deployment is not
    /// there.
    pub asked: Option<u32>,
    /// How many of them answer.
    pub ready: u32,
    /// What changes their number, while that is on the cluster.
    pub scaler: Option<Scaler>,
}

/// What changes how many copies a version has.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scaler {
    /// It does not, and since when.
    pub stopped: Option<Stopped>,
}

/// Why nothing scales a version now.
#[derive(Debug, Clone, PartialEq)]
pub struct Stopped {
    pub since: Timestamp,
    /// Whose turn it is, in a few words of Tenir's own.
    pub why: String,
    /// What the cluster says of it.
    pub words: String,
}

impl Scaler {
    /// By KEDA's object of a version, and what KEDA made of it for Kubernetes.
    /// Nothing while neither is there.
    pub fn of(
        object: Option<&DynamicObject>,
        made: Option<&HorizontalPodAutoscaler>,
    ) -> Option<Self> {
        let conditions = made.and_then(|made| made.status.as_ref()?.conditions.as_ref());
        // Kubernetes says of itself whether it knows the number of copies, and
        // whether it can change it.
        let fails = conditions.into_iter().flatten().find(|c| {
            ["ScalingActive", "AbleToScale"].contains(&c.type_.as_str()) && c.status != "True"
        });
        let no_number = keda_says(object, "Ready", "False");
        let stopped = match (object, made, fails) {
            (None, None, _) => return None,
            (_, Some(_), None) => None,
            (_, Some(made), Some(fails)) => Some(Stopped {
                since: since(
                    fails
                        .last_transition_time
                        .as_ref()
                        .or(made.metadata.creation_timestamp.as_ref()),
                ),
                why: match &no_number {
                    Some(_) => "KEDA gets no number of its calls from Prometheus",
                    None => "Kubernetes gets no number of its calls from KEDA",
                }
                .to_owned(),
                words: no_number
                    .or_else(|| fails.message.clone())
                    .unwrap_or_default(),
            }),
            (Some(object), None, _) => Some(Stopped {
                since: since(object.metadata.creation_timestamp.as_ref()),
                why: "KEDA does not take it up".to_owned(),
                words: no_number.unwrap_or_default(),
            }),
        };
        Some(Self { stopped })
    }
}

/// The time that Kubernetes gives, or now where it gives none: what is there and
/// does not work is never taken for something that is not there.
fn since(time: Option<&Time>) -> Timestamp {
    let time = time.and_then(waits::at);
    time.map_or_else(crate::now, Timestamp::from_jiff)
}

/// What KEDA says of its object where the condition `kind` is `status`.
fn keda_says(object: Option<&DynamicObject>, kind: &str, status: &str) -> Option<String> {
    let conditions = object?.data["status"]["conditions"].as_array()?;
    let says = conditions
        .iter()
        .find(|c| c["type"] == kind && c["status"] == status)?;
    let text = |field: &str| says[field].as_str().filter(|t| !t.is_empty());
    let words = text("message").or_else(|| text("reason"));
    Some(words.unwrap_or("it says no reason").to_owned())
}

/// What a change of the copies does, for its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Does {
    /// It has their number follow the callers, or between other numbers.
    Follows,
    /// It sets a number that nothing else changes.
    Sets(u32),
    /// The same at what runs now, before the model goes or its callers move.
    Fixes(u32),
    /// It writes what scales it again.
    WritesAgain,
    /// It asks ops.
    Asks,
    /// It takes that question back.
    TakesBack,
}

impl Does {
    /// What it does, after `Tenir` or `#<n>`.
    pub(super) fn does(self) -> String {
        match self {
            Self::Follows => "has the number of its copies follow its callers".to_owned(),
            Self::Sets(count) => format!("sets the number of its copies to {count}"),
            Self::Fixes(count) => format!("fixes the number of its copies at {count}"),
            Self::WritesAgain => "writes what scales it again".to_owned(),
            Self::Asks => "asks ops about it".to_owned(),
            Self::TakesBack => "takes its question to ops back".to_owned(),
        }
    }

    /// Whether it changes a question alone.
    pub(super) fn only_asks(self) -> bool {
        matches!(self, Self::Asks | Self::TakesBack)
    }
}

/// `1 copy` or `3 copies`.
fn copies(count: u32) -> String {
    match count {
        1 => "1 copy".to_owned(),
        n => format!("{n} copies"),
    }
}

/// The same, with its verb.
fn serve(count: u32) -> String {
    match count {
        1 => "1 copy serves".to_owned(),
        n => format!("{n} copies serve"),
    }
}

/// `10:02 UTC on 2026-12-05`.
fn at(time: Timestamp) -> String {
    time.as_jiff().strftime("%H:%M UTC on %Y-%m-%d").to_string()
}

/// Whether the number of copies is KEDA's or fixed, by what the record says.
struct Due {
    least: u32,
    most: u32,
    /// Whether the GPUs of one copy more stay free.
    keeps_one_free: bool,
    /// At how many calls on each a copy more comes, where that was measured.
    calls: Option<u32>,
}

impl Due {
    /// Of `version` of `model`, the only one that serves.
    fn of(
        from: &From<'_>,
        cluster: &Name,
        model: &PlacedModel,
        version: &ModelVersion,
    ) -> Option<Self> {
        let may = scaling::may_hold(from.record, cluster, from.charter, model, version);
        let copies = scaling::copies(version.gpu.count, may)?;
        let measured = scaling::measured(from.record, cluster, model, version);
        Some(Self {
            least: copies.least,
            most: copies.most,
            keeps_one_free: copies.keeps_one_free,
            calls: measured.and_then(scaling::calls_per_copy),
        })
    }

    fn can_follow(&self) -> bool {
        self.least < self.most
    }

    /// `model` as it is due, where KEDA is there if `keda`.
    fn entry(&self, model: &PlacedModel, id: &str, keda: bool) -> Option<PlacedModel> {
        let mut next = model.clone();
        let version = next.versions.iter_mut().find(|v| v.id == id)?;
        let had = next.scaling.as_ref();
        let calls = self.calls.or(had.map(|had| had.calls_per_copy));
        // What scales it already stays while KEDA is looked for.
        let calls = calls.filter(|_| self.can_follow() && (keda || had.is_some()));
        version.replicas = match calls {
            Some(_) => self.most,
            None => version.replicas.clamp(self.least, self.most),
        };
        next.scaling = calls.map(|calls_per_copy| Scaling {
            least: self.least,
            calls_per_copy,
        });
        Some(next)
    }

    fn keeps(&self) -> &'static str {
        if self.keeps_one_free {
            "the GPUs of one copy more stay free, to try a new version"
        } else {
            "no GPU is kept free to try a new version, since its file and its team's share leave none"
        }
    }
}

/// The questions to ops about what scales `workload`, by their numbers.
fn questions<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
) -> Option<(u32, &'a Id, &'a Decision)> {
    let of = format!("scaling/{workload}/");
    let all = record.decisions.iter().filter_map(|(id, d)| {
        let number: u32 = d.cause.strip_prefix(&of)?.parse().ok()?;
        (d.cluster == *cluster).then_some((number, id, d))
    });
    all.max_by_key(|(number, ..)| *number)
}

/// The question to ops about what has not scaled `version` for so long.
fn asks_ops(
    from: &From<'_>,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    runs: u32,
    stopped: &Stopped,
    number: u32,
) -> Result<(Id, Decision), String> {
    let (workload, name) = (model.workload(), &model.name);
    let namespace = models_namespace(&model.team);
    let object = version_name(model, version);
    let words = quote(&stopped.words)
        .map_or_else(String::new, |words| format!(" The cluster says: {words}."));
    let decision = Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Ops,
        cause: format!("scaling/{workload}/{number}"),
        about: Some(workload.clone()),
        question: format!(
            "Nothing has changed how many copies of {name} run since {}: {}.{words} {} now, and no more come when its callers need them. What do ops do about it?",
            at(stopped.since),
            stopped.why,
            serve(runs),
        ),
        options: vec![
            option(
                REPAIR,
                "Mend what scales it.",
                format!(
                    "Ops look at the ScaledObject `{object}` in the namespace `{namespace}`, at KEDA's pods and at Prometheus. The copies follow the callers again as soon as KEDA gets a number, and Tenir takes the question back then."
                ),
            )?,
            option(
                LEAVE,
                "Leave the copies as they are.",
                format!(
                    "{}, however many callers come, until what scales it works again. Tenir does not ask again about this time.",
                    copies(runs)
                ),
            )?,
        ],
        fallback: format!("{} of {name}, as now. No answer is cut.", copies(runs)),
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    let first = format!("scaling-{}-{name}-{number}", model.team);
    let id = id_of(from.record, cluster, &first, &decision.cause)?;
    Ok((id, decision))
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// What the status says of the copies of each model that serves, with the
    /// change that sets by what their number follows the callers.
    pub(super) async fn counts_copies(
        &self,
        from: &From<'_>,
        is_accepted: impl Fn(&WorkloadRef) -> bool,
        seen: &mut Seen,
    ) {
        for model in &from.platform.models {
            let Some(version) = model.answering() else {
                continue;
            };
            // While the callers move, both numbers are the steps' to change.
            let one = model.versions.iter().filter(|v| !v.phase.on_trial());
            if one.count() == 1 && is_accepted(&model.workload()) {
                self.counts(from, model, version, seen).await;
            }
        }
    }

    async fn counts(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        // A file that lets it hold no copy any more takes another version.
        let Some(due) = Due::of(from, cluster, model, version) else {
            return;
        };
        let name = version_name(model, version);
        let there = from.on.copies(&model.team, &name).await;
        let there = there.map_err(|why| {
            self.say_once(format!("the copies of {workload} could not be read: {why}"));
        });
        let there = there.ok();
        let scales = model.scales(version);
        let runs = there.as_ref().and_then(|there| there.asked);
        let stopped = there.as_ref().and_then(|there| {
            let scaler = there.scaler.as_ref()?;
            scaler.stopped.as_ref().filter(|_| scales.is_some())
        });
        if let Some(value) = card(&due, scales, version, there.as_ref()) {
            let gets = seen.gets.entry(workload.clone()).or_default();
            gets.card.push(CardLine {
                label: "copies".to_owned(),
                value,
            });
        }
        let keda = self.keda_is_there(from);
        let when = match (keda, model.tried()) {
            (false, _) => Some("once KEDA is there"),
            (true, Some(_)) => Some("again once the new version has taken over"),
            (true, None) => None,
        };
        let line = says(&due, scales, version, there.as_ref(), when);
        if let Some(line) = &line {
            seen.copies(&workload, line.clone());
        }
        // The number is being fixed, so that its callers can move.
        if seen.leads.iter().any(|lead| {
            lead.workload == workload && matches!(lead.step, Step::Copies(Does::Fixes(_)))
        }) {
            return;
        }
        let line = line.unwrap_or_else(|| serve(version.replicas));
        self.asks_about(
            from,
            model,
            version,
            (runs, stopped),
            &line,
            there.is_some(),
            seen,
        );
        // A version on trial is made for the numbers that are there.
        let entry = due.entry(model, &version.id, keda);
        let entry = entry.filter(|entry| model.tried().is_none() && entry != model);
        if let Some(entry) = entry {
            self.sets(from, model, version, &due, entry, line, seen);
        } else if self.is_written_otherwise(from, model) {
            let mut lead = self.of_copies(model, version, Does::WritesAgain, line);
            lead.branch = format!("{}-again", lead.branch);
            lead.title = format!("Write what scales {workload} on {cluster} again");
            lead.body = format!(
                "What scales `{workload}` is due otherwise by now than the platform has it, as after the charter names another Prometheus. This writes it again, and no copy comes or goes for it."
            );
            lead.next = Next::Now(Box::new(from.platform.clone()));
            seen.leads_to_copies(cluster, lead);
        }
    }

    /// Whether KEDA can scale a model: Tenir's own once it is installed, or the
    /// cluster's.
    fn keda_is_there(&self, from: &From<'_>) -> bool {
        let facts = self.for_models_kept.lock().map(|kept| kept.facts()).ok();
        let answers = prometheus_address(from.charter, from.platform).is_some();
        answers && plan::has_keda(from.platform, facts.as_ref())
    }

    /// Whether the platform's file of what scales `model` is not what Tenir
    /// writes by now, as after the charter names another Prometheus.
    fn is_written_otherwise(&self, from: &From<'_>, model: &PlacedModel) -> bool {
        let file = format!("{}/{}/scaler.yaml", model.team, model.name);
        let Ok(file) = RelPath::new(file) else {
            return false;
        };
        let path = RecordPath::Generated {
            cluster: self.cluster.clone(),
            tree: Tree::Models,
            file,
        }
        .to_string();
        let due = platform_files(from.record, &self.cluster, &self.packs, from.platform);
        // What stays as it is may or may not be among them.
        due.is_ok_and(|due| match due.get(&path) {
            Some(Some(due)) => from.record.files.get(&path) != Some(due),
            Some(None) | None => false,
        })
    }

    fn of_copies(
        &self,
        model: &PlacedModel,
        version: &ModelVersion,
        does: Does,
        why: String,
    ) -> Leads {
        let workload = model.workload();
        Leads {
            branch: format!(
                "{}{SCALE}{}/{workload}-{}",
                self.branch_prefix, self.cluster, version.id
            ),
            title: String::new(),
            body: String::new(),
            next: Next::Later,
            step: Step::Copies(does),
            why: Some(why),
            decisions: Vec::new(),
            entry: None,
            workload,
        }
    }

    /// The change that gives `model` the numbers that are due.
    #[allow(clippy::too_many_arguments)]
    fn sets(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        due: &Due,
        entry: PlacedModel,
        line: String,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let count = entry.answering().map_or(due.least, |v| v.replicas);
        let does = match &entry.scaling {
            Some(_) => Does::Follows,
            None => Does::Sets(count),
        };
        let mut lead = self.of_copies(model, version, does, line);
        // Each number has a branch of its own, so that one that a person closed
        // holds back no later one.
        let gpus = format!("{} `{}`", version.gpu.count, version.gpu.kind);
        (lead.branch, lead.title, lead.body) = match &entry.scaling {
            Some(scaling) => (
                format!(
                    "{}-{}-{count}-{}",
                    lead.branch, scaling.least, scaling.calls_per_copy
                ),
                format!("Have the copies of {workload} on {cluster} follow its callers"),
                format!(
                    "From now on between {} and {count} copies of version {} of `{workload}` run, on {gpus} each. One more comes when its servers have more than {} calls at a time on each: {HEADROOM} out of 100 of what one copy held in the proof that let the callers in. One goes when fewer have been enough for {} minutes, one at a time, and it ends the answers that it began. {}. KEDA counts, and Tenir changes the number no more.",
                    scaling.least,
                    version.id,
                    scaling.calls_per_copy,
                    tenir_packs::render::model_scale::DOWN_SECONDS / 60,
                    begun(due.keeps()),
                ),
            ),
            None => (
                format!("{}-{count}", lead.branch),
                format!("Run {} of {workload} on {cluster}", copies(count)),
                format!(
                    "This has {} of version {} of `{workload}` run, on {gpus} each, by what its file and the share of {} leave it: {}. A copy that goes ends the answers that it began.",
                    copies(count),
                    version.id,
                    model.team,
                    due.keeps(),
                ),
            ),
        };
        lead.next = Self::with_entry(from.platform, entry);
        seen.leads_to_copies(cluster, lead);
    }

    /// Asks ops about what does not scale `model`, once that lasts, and takes the
    /// question back once it does again.
    #[allow(clippy::too_many_arguments)]
    fn asks_about(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        (runs, stopped): (Option<u32>, Option<&Stopped>),
        line: &str,
        is_read: bool,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let last = questions(from.record, cluster, &workload);
        let number = last.map_or(0, |(number, ..)| number);
        let branch = |rest: String| {
            let id = &version.id;
            format!(
                "{}{ASK}{cluster}/{workload}-{id}-scaling-{rest}",
                self.branch_prefix
            )
        };
        let open = last.filter(|(.., asked)| asked.is_open());
        let lead = |does, branch| Leads {
            branch,
            next: Next::Now(Box::new(from.platform.clone())),
            ..self.of_copies(model, version, does, line.to_owned())
        };
        if !is_read {
            // What is open is not judged by what was not read.
            for (does, rest) in [
                (Does::Asks, (number + 1).to_string()),
                (Does::TakesBack, format!("{number}-over")),
            ] {
                let mut lead = lead(does, branch(rest));
                lead.next = Next::Later;
                seen.leads.push(lead);
            }
            return;
        }
        match (stopped, open) {
            (Some(_), Some((_, id, _))) => {
                seen.copies(
                    &workload,
                    format!("{line}. Ops say with `tenir decide {id} <option>` whether they mend it, `{REPAIR}`, or leave it, `{LEAVE}`"),
                );
            }
            (None, Some((_, id, asked))) => {
                let why =
                    "The copies of the model follow its callers again, or their number is fixed.";
                let mut lead = lead(Does::TakesBack, branch(format!("{number}-over")));
                lead.title =
                    format!("Take back the question about what scales {workload} on {cluster}");
                why.clone_into(&mut lead.body);
                lead.decisions = vec![(
                    id.clone(),
                    Decision {
                        withdrawn: Some(Withdrawn {
                            at: crate::now(),
                            why: why.to_owned(),
                        }),
                        ..asked.clone()
                    },
                )];
                seen.leads_to_copies(cluster, lead);
            }
            (Some(stopped), None) => {
                let since = stopped.since.as_jiff();
                let lasts = crate::now().as_jiff().duration_since(since) >= LASTS;
                // One question for each time that it stops.
                let asked = last.is_some_and(|(.., asked)| asked.opened_at.as_jiff() >= since);
                if !lasts || asked || from.under_change {
                    return;
                }
                let runs = runs.unwrap_or(version.replicas);
                let (id, asked) =
                    match asks_ops(from, cluster, model, version, runs, stopped, number + 1) {
                        Ok(asked) => asked,
                        Err(why) => {
                            self.say_once(format!("ops cannot be asked about {workload}: {why}"));
                            return;
                        }
                    };
                let mut lead = lead(Does::Asks, branch((number + 1).to_string()));
                lead.title = format!("Ask ops about {workload} on {cluster}, which nothing scales");
                lead.body = asks(&id, &asked);
                lead.decisions = vec![(id, asked)];
                seen.leads_to_copies(cluster, lead);
            }
            (None, None) => {}
        }
    }

    /// Has nothing but Tenir count the copies of `model`, which leaves or whose
    /// callers move. Nothing once that is so, on the cluster too, or else once
    /// what it is.
    pub(super) async fn has_no_other_count(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        why: &str,
        seen: &mut Seen,
    ) -> Option<String> {
        let version = model.answering()?;
        let (workload, cluster) = (model.workload(), &self.cluster);
        let name = version_name(model, version);
        let there = match from.on.copies(&model.team, &name).await {
            Ok(there) => there,
            Err(why) => {
                self.say_once(format!("the copies of {workload} could not be read: {why}"));
                return Some("once it sees how many copies run and what scales them. The cluster does not say so now, and Tenir asks again by itself".to_owned());
            }
        };
        let Some(fixed) = model.fixed_at(there.asked.unwrap_or(0)) else {
            return if there.scaler.is_some() {
                let late = self.placing.misses(&workload) >= self.apply_within;
                let look = if late {
                    format!(
                        ". It is still there. Ops look at whether Argo CD has applied `{}`, and at KEDA, which takes the ScaledObject `{name}` out of the namespace `{}`",
                        self.models.name,
                        models_namespace(&model.team)
                    )
                } else {
                    String::new()
                };
                Some(format!(
                    "once what scaled its copies is gone from the cluster{look}"
                ))
            } else {
                self.placing.has_come(&workload);
                None
            };
        };
        let count = fixed.answering().map_or(0, |v| v.replicas);
        // What the status says of the newer version has the reason already.
        let says = now(Some(&there)).filter(|_| model.tried().is_some());
        let says = says.unwrap_or_else(|| why.to_owned());
        let mut lead = self.of_copies(model, version, Does::Fixes(count), says);
        lead.branch = format!("{}-fixed-{count}", lead.branch);
        lead.title = format!("Fix the copies of {workload} on {cluster} at {count}");
        lead.body = format!(
            "{why}. Before that, this fixes the copies of version {} of `{workload}` at {count}, which is what runs, so that nothing else changes their number meanwhile. KEDA lets go of them, and no copy goes for it.",
            version.id
        );
        lead.next = Self::with_entry(from.platform, fixed);
        seen.leads_to_copies(cluster, lead);
        Some("once nothing else changes how many copies of the older one run".to_owned())
    }

    /// Whether `newer`, which passed its proof, waits before the callers of
    /// `workload` move to it: until the GPUs are there for as many copies of both
    /// versions as serve, and until nothing else changes that number.
    pub(super) async fn waits_for_the_count(
        &self,
        from: &From<'_>,
        workload: &WorkloadRef,
        newer: &ModelVersion,
        seen: &mut Seen,
    ) -> bool {
        let mut models = from.platform.models.iter();
        let model = models.find(|m| m.workload() == *workload);
        let Some((model, serves)) = model.and_then(|m| Some((m, m.answering()?))) else {
            return false;
        };
        let id = &newer.id;
        let then = match self.lacks_for_both(from, model, serves, newer).await {
            Some(then) => Some(then),
            None => {
                let why = format!(
                    "Version {id} passed its proof, and the callers move to it, step by step"
                );
                self.has_no_other_count(from, model, &why, seen).await
            }
        };
        let Some(then) = then else {
            return false;
        };
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        let says =
            format!("Its new version {id}: it passed its proof. Its callers move to it {then}");
        seen.says(workload.clone(), says);
        true
    }

    /// Until when `newer` cannot take the callers of `serves` over: both versions
    /// need as many copies as serve now, and the GPUs are not there for that.
    pub(super) async fn lacks_for_both(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        serves: &ModelVersion,
        newer: &ModelVersion,
    ) -> Option<String> {
        let scaling = model.scales(serves)?;
        let name = version_name(model, serves);
        let runs = from.on.copies(&model.team, &name).await.ok()?.asked?;
        let runs = runs.clamp(scaling.least, serves.replicas);
        let fit = fit_both(from, &self.cluster, model, serves, newer);
        if runs <= fit {
            return None;
        }
        let (workload, team, kind) = (model.workload(), &model.team, &newer.gpu.kind);
        let needs = if serves.gpu.kind == *kind {
            runs * (serves.gpu.count + newer.gpu.count)
        } else {
            runs * newer.gpu.count
        };
        Some(format!(
            "once {} enough for its calls: {} now, and until the new version has taken over both need as many. {team} has it sooner with `{kind}` at {needs} under `allocation.gpus` in `workloads/{workload}/workload.yaml`, as far as its share goes",
            match fit {
                1 => "1 copy is".to_owned(),
                n => format!("{n} copies are"),
            },
            serve(runs),
        ))
    }
}

/// With how many copies each both versions of `model` fit into what it may hold.
fn fit_both(
    from: &From<'_>,
    cluster: &Name,
    model: &PlacedModel,
    serves: &ModelVersion,
    newer: &ModelVersion,
) -> u32 {
    let may = |v| scaling::may_hold(from.record, cluster, from.charter, model, v);
    if serves.gpu.kind == newer.gpu.kind {
        return may(newer) / (serves.gpu.count + newer.gpu.count).max(1);
    }
    // What serves on another type of GPU keeps what it has.
    may(newer) / newer.gpu.count.max(1)
}

/// `says` as a sentence begins.
fn begun(says: &str) -> String {
    let mut letters = says.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// How many copies serve now, by the cluster.
fn now(there: Option<&Copies>) -> Option<String> {
    let there = there?;
    let asked = there.asked?;
    Some(if there.ready < asked {
        format!("{} of its {asked} copies serve now", there.ready)
    } else {
        format!("{} now", serve(asked))
    })
}

/// What the status says of the copies of `version`, after what its callers get.
/// Nothing of a model that never has another number than one. `when` is when a
/// fixed number that can follow the callers does so, where that is not next.
fn says(
    due: &Due,
    scales: Option<&Scaling>,
    version: &ModelVersion,
    there: Option<&Copies>,
    when: Option<&str>,
) -> Option<String> {
    let most = version.replicas;
    let Some(scaling) = scales else {
        if most <= 1 && !due.can_follow() {
            return None;
        }
        let now = now(there).unwrap_or_else(|| serve(most));
        return Some(match (due.can_follow(), due.calls) {
            (false, _) => format!("{now}, and that number stays"),
            (true, Some(_)) => match when {
                Some(when) => format!("{now}. That number follows its callers {when}"),
                None => now,
            },
            (true, None) => format!(
                "{now}, and that number stays for now: its proof did not measure how many calls one copy holds at a time, and the next proof of a version does"
            ),
        });
    };
    let between = format!(
        "between {} and {most}, as its callers need them",
        scaling.least
    );
    let Some(there) = there else {
        return Some(format!(
            "How many copies serve could not be read now: {between}"
        ));
    };
    let counted = now(Some(there)).unwrap_or_else(|| "No copy is on the cluster yet".to_owned());
    Some(match &there.scaler {
        Some(Scaler { stopped: None }) => format!("{counted}, {between}"),
        Some(Scaler {
            stopped: Some(stopped),
        }) => format!(
            "{counted}, and their number has not followed its callers since {}: {}. They stay as they are",
            at(stopped.since),
            stopped.why
        ),
        None => format!(
            "{counted}. Their number follows its callers, {between}, once Argo CD has applied what scales them"
        ),
    })
}

/// The same for the model's card, with what is kept free.
fn card(
    due: &Due,
    scales: Option<&Scaling>,
    version: &ModelVersion,
    there: Option<&Copies>,
) -> Option<String> {
    let now = now(there).or_else(|| scales.is_none().then(|| serve(version.replicas)))?;
    let numbers = match scales {
        Some(scaling) => format!(
            "between {} and {}, one more at {} calls at a time on each",
            scaling.least, version.replicas, scaling.calls_per_copy
        ),
        None => "that number stays".to_owned(),
    };
    Some(format!("{now}; {numbers}; {}", due.keeps()))
}

#[cfg(test)]
mod tests;
