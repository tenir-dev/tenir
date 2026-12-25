// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir asks a team about a promise that its model does not keep while it
//! serves, and what the record says of the answer.
//!
//! `decisions/promise-<team>-<model>-<version>-<n>.yaml` names the classes that
//! did not get what they are promised in two full hours, one after the other.
//! One is open at a time. It is withdrawn once as many hours kept the promise
//! again. An answer holds for [`HOLDS_FOR`] for each class that it is about,
//! whatever it is and whatever is asked later: each of them takes a while, and
//! until then the numbers stay as they are.
//!
//! Its cause has the number and the classes. So the record alone says both to a
//! keeper that starts again.

use tenir_record::decision::{Crew, Decision, DecisionKind};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;
use tenir_record::{Id, Name, Snapshot, Version};

use super::asked::{id_of, option};

/// The options.
const PROMISE: &str = "promise";
const GPUS: &str = "gpus";
const LEAVE: &str = "leave";

/// How long an answer holds.
const HOLDS_FOR: jiff::SignedDuration = jiff::SignedDuration::from_hours(30 * 24);

/// A question about the promises of a version.
#[derive(Debug, Clone, Copy)]
pub(super) struct Question<'a> {
    pub number: u32,
    pub id: &'a Id,
    pub asked: &'a Decision,
    classes: &'a str,
}

fn cause(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("promise/{}/{}/{}/", model.team, model.name, version.id)
}

/// All questions about the promises of `version`, from the first.
pub(super) fn questions<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Vec<Question<'a>> {
    let of = cause(model, version);
    let here = record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster == *cluster);
    let mut all: Vec<Question<'a>> = here
        .filter_map(|(id, asked)| {
            let (number, classes) = asked.cause.strip_prefix(&of)?.split_once('/')?;
            Some(Question {
                number: number.parse().ok()?,
                id,
                asked,
                classes,
            })
        })
        .collect();
    all.sort_by_key(|question| question.number);
    all
}

/// The number of the last one, or 0 before the first.
pub(super) fn last(questions: &[Question<'_>]) -> u32 {
    questions.last().map_or(0, |question| question.number)
}

/// When each class of `model` was last asked about, where that still says
/// something of its promise.
pub(super) fn asked(model: &PlacedModel, questions: &[Question<'_>]) -> Vec<(Name, Timestamp)> {
    let classes = model.classes.iter().map(|class| &class.name);
    let last = classes.filter_map(|class| {
        let last = questions.iter().rev().find(|q| q.is_about(class))?;
        let stands = last.asked.withdrawn.is_none();
        stands.then(|| (class.clone(), last.asked.opened_at))
    });
    last.collect()
}

/// The day of `at`.
fn day(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%d").to_string()
}

impl Question<'_> {
    pub fn is_about(&self, class: &Name) -> bool {
        self.classes.split('+').any(|of| of == class.as_str())
    }

    /// Until when its answer holds, once there is one.
    fn holds_until(&self) -> Option<jiff::Timestamp> {
        let answer = self.asked.answer.as_ref()?;
        answer.at.as_jiff().checked_add(HOLDS_FOR).ok()
    }

    /// Whether its answer holds at `now`.
    pub fn holds(&self, now: Timestamp) -> bool {
        self.holds_until()
            .is_some_and(|until| now.as_jiff() < until)
    }

    /// How its team answers it, for the end of a sentence.
    pub fn is_answered_by(&self) -> String {
        let options = self.asked.options.iter();
        let options: Vec<String> = options.map(|o| format!("`{}`", o.id)).collect();
        let options = match options.split_last() {
            Some((last, first)) if !first.is_empty() => format!("{} or {last}", first.join(", ")),
            _ => options.concat(),
        };
        format!("`tenir decide {} <option>`: {options}", self.id)
    }

    /// Whose turn it is while it is open.
    pub fn turn(&self, model: &PlacedModel) -> String {
        format!(
            "{} says what to do with {}",
            model.team,
            self.is_answered_by()
        )
    }

    /// Who does what now that it is answered. Nothing when it is nobody's turn.
    pub fn is_to_do(&self, model: &PlacedModel, version: &ModelVersion) -> Option<String> {
        let answer = self.asked.answer.as_ref()?;
        let (team, on) = (&model.team, day(answer.at.as_jiff()));
        match answer.option.as_str() {
            PROMISE => Some(format!(
                "{team} declares the model again under another name, with a promise that it can keep, as it decided on {on}"
            )),
            GPUS => Some(format!(
                "Ops give {team} more `{}` in `charter/{}.yaml`, as {team} decided on {on}, and {team} then declares the model again under another name",
                version.gpu.kind, self.asked.cluster
            )),
            _ => None,
        }
    }

    /// What its team decided, where it leaves the model as it is.
    pub fn is_left(&self, model: &PlacedModel) -> Option<String> {
        let answer = self.asked.answer.as_ref()?;
        Some(format!(
            "{} left it so on {}, and Tenir asks again from {} on",
            model.team,
            day(answer.at.as_jiff()),
            day(self.holds_until()?)
        ))
    }

    /// The day on which it was asked.
    pub fn asked_on(&self) -> String {
        day(self.asked.opened_at.as_jiff())
    }
}

/// The question number `number`: `misses` says of each class what it got in both
/// hours.
pub(super) fn asks(
    record: &Snapshot,
    cluster: &Name,
    (model, version): (&PlacedModel, &ModelVersion),
    number: u32,
    classes: &[&Name],
    misses: &str,
) -> Result<(Id, Decision), String> {
    let (team, name) = (&model.team, &model.name);
    let count = version.gpu.count * version.replicas.max(1);
    let gpus = format!("{count} `{}`", version.gpu.kind);
    let options = vec![
        option(
            PROMISE,
            "Promise its callers less.",
            format!(
                "Tenir cannot change the promise of a model that serves yet. So {team} declares it again under another name, with a promise that these numbers bear, and its callers move there. That one holds {gpus} beside this one until {team} retires this one."
            ),
        )?,
        option(
            GPUS,
            "Give it more GPUs.",
            format!(
                "Ops give {team} more of them in `charter/{cluster}.yaml`. Tenir cannot add them to a model that serves yet. So {team} declares it again under another name, on larger GPUs or for a part of its callers."
            ),
        )?,
        option(
            LEAVE,
            "Leave it as it is.",
            format!(
                "Its callers go on getting less than they are promised. Tenir asks again in {} days if it is still so.",
                HOLDS_FOR.as_hours() / 24
            ),
        )?,
    ];
    let names: Vec<&str> = classes.iter().map(|class| class.as_str()).collect();
    let cause = format!("{}{number}/{}", cause(model, version), names.join("+"));
    let first = format!("promise-{team}-{name}-{}-{number}", version.id);
    let id = id_of(record, cluster, &first, &cause)?;
    let asked = Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Team(team.clone()),
        cause,
        about: Some(model.workload()),
        question: format!(
            "{name} serves its callers, and did not keep what it promises them in the last two full hours that could be judged. {misses}. What should be done about it?"
        ),
        options,
        fallback: format!("{name} serves on as it is."),
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    Ok((id, asked))
}
