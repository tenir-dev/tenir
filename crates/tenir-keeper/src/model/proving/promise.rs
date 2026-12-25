// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir asks a team about a promise that its model does not keep while it
//! serves, and what the record says of the answer.
//!
//! `decisions/promise-<team>-<model>-<version>-<n>.yaml` names the classes that
//! did not get what they are promised in two hours that could be judged, one
//! after the other. One is open at a time. It is withdrawn once as many hours
//! kept the promise again. An answer holds for [`HOLDS_FOR`], whatever it is:
//! each of them takes a while, and until then the numbers stay as they are.
//!
//! Its cause has the number, since when, and the classes. So the record alone
//! says all of that to a keeper that starts again.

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
    number: u32,
    pub id: &'a Id,
    pub asked: &'a Decision,
    /// Since when they are not kept.
    pub since: Option<Timestamp>,
    classes: &'a str,
}

fn cause(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("promise/{}/{}/{}/", model.team, model.name, version.id)
}

/// The last question about the promises of `version`.
pub(super) fn last<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Question<'a>> {
    let of = cause(model, version);
    let here = record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster == *cluster);
    here.filter_map(|(id, asked)| {
        let mut parts = asked.cause.strip_prefix(&of)?.split('/');
        Some(Question {
            number: parts.next()?.parse().ok()?,
            id,
            asked,
            since: Timestamp::parse(parts.next()?).ok(),
            classes: parts.next()?,
        })
    })
    .max_by_key(|question| question.number)
}

/// The number of the question that comes after `last`.
pub(super) fn next(last: Option<&Question<'_>>) -> u32 {
    last.map_or(0, |last| last.number) + 1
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

    /// Whether nothing is asked about `class` at `now`, since it was.
    pub fn holds_back(&self, class: &Name, now: Timestamp) -> bool {
        let holds = self
            .holds_until()
            .is_some_and(|until| now.as_jiff() < until);
        self.asked.is_open() || (holds && self.is_about(class))
    }

    /// Whose turn it is while it is open, and what they can say.
    pub fn turn(&self, model: &PlacedModel) -> String {
        let options = self.asked.options.iter();
        let options: Vec<String> = options.map(|o| format!("`{}`", o.id)).collect();
        let options = match options.split_last() {
            Some((last, first)) if !first.is_empty() => format!("{} or {last}", first.join(", ")),
            _ => options.concat(),
        };
        format!(
            "{} says what to do about its promise with `tenir decide {} <option>`, which is {options}. Until then it serves on as it is",
            model.team, self.id
        )
    }

    /// What its team decided, while that holds.
    pub fn answered(&self, model: &PlacedModel) -> Option<String> {
        let answer = self.asked.answer.as_ref()?;
        let what = match answer.option.as_str() {
            PROMISE => "to promise its callers less, under another name",
            GPUS => "to ask ops for more GPUs for it",
            _ => "to leave it as it is",
        };
        Some(format!(
            "{} decided on {} {what}. Tenir asks again if it is still so on {}",
            model.team,
            day(answer.at.as_jiff()),
            day(self.holds_until()?)
        ))
    }
}

/// The question number `number`: `misses` says of each class what it got in both
/// hours, the first of which began at `since`.
pub(super) fn asks(
    record: &Snapshot,
    cluster: &Name,
    (model, version): (&PlacedModel, &ModelVersion),
    number: u32,
    since: Timestamp,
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
    let cause = format!(
        "{}{number}/{since}/{}",
        cause(model, version),
        names.join("+")
    );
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
            "{name} serves its callers, and does not keep what it promises them, in two hours one after the other. {misses}. What should be done about it?"
        ),
        options,
        fallback: format!("{name} serves on as it is."),
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    Ok((id, asked))
}
