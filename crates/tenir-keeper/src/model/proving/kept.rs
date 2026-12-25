// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether a model that serves is kept, and what its team reads of it.
//!
//! It is kept when it is what its team accepted, its last proof passed, no
//! question about it is open, and every promise was kept in the last hour that
//! could be judged. That is worked out on every tick from the record and from
//! Prometheus, and written down nowhere: any hour can be judged again for as
//! long as Prometheus has it, and what was asked is in the record. So a keeper
//! that starts again says that it has not looked, until it has, and asks nothing
//! on one hour.
//!
//! An hour in which the server went away, or what passes it its calls, says
//! nothing against the promise: that is for ops, and the status says so.

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::traffic::Slo;
use tenir_record::values::Timestamp;
use tenir_record::{Decision, Id, Name};

use super::super::live::{
    Against, Asked, Between, Blind, IN_A_ROW, Looked, OfClass, Seen as Hour, Span, Target, Verdict,
    WINDOW, Why,
};
use super::super::on_cluster::Server;
use super::super::place::{ASK, Gets, Leads, Next, Seen, Step, as_accepted};
use super::super::server::{At, Before, Of, went_away};
use super::promise::{self, Question};
use super::{From, asked, asks, numbers, open_at, serves};
use crate::execute::Checker;
use crate::state::CardLine;
use crate::{Keeper, RecordSource};

/// A share in hundredths of a percent.
fn percent(share: u32) -> String {
    let text = format!("{}.{:02}", share / 100, share % 100);
    format!("{}%", text.trim_end_matches('0').trim_end_matches('.'))
}

fn between<T: Copy + PartialEq>(of: Between<T>, says: impl Fn(T) -> String) -> String {
    if of.least == of.most {
        says(of.most)
    } else {
        format!("between {} and {}", says(of.least), says(of.most))
    }
}

/// So many millionths of a second.
fn long(micros: u64) -> String {
    let (whole, part, unit) = if micros >= 1_000_000 {
        (micros / 1_000_000, micros % 1_000_000 / 1_000, "s")
    } else {
        (micros / 1_000, micros % 1_000, "ms")
    };
    let text = format!("{whole}.{part:03}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text}{unit}")
}

/// `the class chat`, or several of them.
fn named(classes: &[&Name]) -> String {
    let names: Vec<&str> = classes.iter().map(|class| class.as_str()).collect();
    match names.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => names.concat(),
    }
}

/// That these classes got what they are promised.
fn got_it(classes: &[&Name]) -> String {
    let what = match classes.len() {
        1 => "it is",
        _ => "they are",
    };
    format!("{} got what {what} promised", named(classes))
}

/// The class `name` of an hour.
fn of_class<'a>(hour: &'a Hour, name: &Name) -> Option<&'a OfClass> {
    hour.classes.iter().find(|of| of.class == *name)
}

/// What the calls of a class with a promise got, by `targets`.
fn got(of: &OfClass, slo: &Slo, targets: &[Target]) -> String {
    let calls = between(of.gets.calls, |n| n.to_string());
    let kept =
        |against: Option<Against>| against.map_or_else(String::new, |of| between(of.kept, percent));
    let first = targets.contains(&Target::First).then(|| {
        let share = kept(of.gets.first.promised);
        (share, format!("got the first token within {}", slo.ttft))
    });
    let each = targets.contains(&Target::Each).then(|| {
        let share = kept(of.gets.each.promised);
        (share, format!("got the next ones within {} each", slo.tpot))
    });
    let mut parts = first.into_iter().chain(each);
    let Some((share, did)) = parts.next() else {
        return String::new();
    };
    let mut said = format!("{share} of its {calls} calls {did}");
    for (share, did) in parts {
        said.push_str(&format!(", and {share} {did}"));
    }
    if of.gets.failed.least > 0 {
        said.push_str(&format!("; {} of them failed", of.gets.failed.least));
    }
    said
}

/// What the calls of a class that is promised nothing got.
fn gets(of: &OfClass) -> String {
    let took = |span: Option<Span>, what: &str| {
        let span = span?;
        Some(match (span.within, span.over) {
            (Some(within), _) => format!("{what} within {}", long(within)),
            (None, Some(over)) => format!("{what} after more than {}", long(over)),
            (None, None) => return None,
        })
    };
    let first = took(of.gets.first.now, "the first token");
    let each = took(of.gets.each.now, "the next ones");
    let parts: Vec<String> = first
        .into_iter()
        .chain(each.map(|each| format!("{each} each")))
        .collect();
    if parts.is_empty() {
        return "it had no answer that says how long one takes".to_owned();
    }
    format!(
        "{} of its {} calls got {}",
        percent(of.gets.share),
        between(of.gets.calls, |n| n.to_string()),
        parts.join(", and ")
    )
}

/// Why Prometheus does not say what the callers get, and what ops do.
fn unseen(why: &Why, model: &PlacedModel, called: &str) -> (String, String) {
    let reads = format!(
        "Ops look at whether it reads the pods of `{called}` in the namespace `{}`",
        models_namespace(&model.team)
    );
    let look = "Ops look at it".to_owned();
    match why {
        Why::NoAnswer { address, why } => (
            format!("Prometheus at `{address}`, which has the numbers, does not answer: {why}"),
            look,
        ),
        Why::LetsNobodyIn { address, status } => (
            format!(
                "Prometheus at `{address}`, which has the numbers, wants a sign-in that Tenir does not have (HTTP {status})"
            ),
            "Ops let the keeper of Tenir ask it without one".to_owned(),
        ),
        Why::Error(why) => (format!("Prometheus answers with an error: {why}"), look),
        Why::InPart(why) => (
            format!("Prometheus has only a part of the numbers: {why}"),
            look,
        ),
        Why::NoSense(_) => (
            "the numbers that Prometheus has of it do not fit each other".to_owned(),
            look,
        ),
        Why::NoRouter(_) | Why::RouterFails(_) => (
            "Prometheus gets no new numbers of the model".to_owned(),
            reads,
        ),
        Why::NotCounted(calls) => (
            format!(
                "its callers got {calls} answers, and Prometheus has no number of how they were"
            ),
            reads,
        ),
        Why::NotKept(number) => (
            format!("Prometheus does not keep `{number}`, without which nothing can be told"),
            "Ops have it keep that one".to_owned(),
        ),
    }
}

/// How the callers of one class do.
struct Class<'a> {
    name: &'a Name,
    slo: &'a Slo,
    /// Whether the promise was kept in the last hour that tells, and that hour.
    last: Option<(bool, &'a Hour)>,
    /// The same of the last hours of the clock that tell.
    in_a_row: Vec<(bool, &'a Hour)>,
}

impl Class<'_> {
    /// Whether all of its last hours of the clock kept the promise, or none.
    fn all(&self, kept: bool) -> bool {
        self.last.is_some_and(|(last, _)| last == kept)
            && self.in_a_row.len() == IN_A_ROW
            && self.in_a_row.iter().all(|(of, _)| *of == kept)
    }
}

/// What is known of a model that serves.
pub(super) struct Known<'a> {
    pub cluster: &'a Name,
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub looked: &'a Looked,
    pub question: Option<Question<'a>>,
    /// What its last proof says, once that let its callers in.
    pub proof: Option<String>,
    /// It is what its team accepted.
    pub as_accepted: bool,
    /// Whether the server went away between two times.
    pub away: &'a dyn Fn(Timestamp, Timestamp) -> bool,
    pub now: Timestamp,
}

impl<'a> Known<'a> {
    /// `13:00 to 14:00 UTC`, with the day when it is another than today.
    fn hours(&self, from: &Timestamp, to: &Timestamp) -> String {
        let time = |at: &Timestamp| at.as_jiff().strftime("%H:%M").to_string();
        format!("{} to {} UTC{}", time(from), time(to), self.day(to))
    }

    fn hour(&self, of: &Hour) -> String {
        self.hours(&of.from, &of.to)
    }

    /// ` on 2026-12-24`, or nothing for today.
    fn day(&self, at: &Timestamp) -> String {
        let day = |at: &Timestamp| at.as_jiff().strftime("%Y-%m-%d").to_string();
        let of = day(at);
        if of == day(&self.now) {
            String::new()
        } else {
            format!(" on {of}")
        }
    }

    /// `13:00 UTC`, with the day when it is another than today.
    fn time(&self, at: &Timestamp) -> String {
        format!("{} UTC{}", at.as_jiff().strftime("%H:%M"), self.day(at))
    }

    /// Whether `hour` says that the promise of `class` was kept. One in which the
    /// server went away says nothing against it.
    fn says(&self, hour: &Hour, class: &Name) -> Option<bool> {
        let says = hour.says(class)?;
        (says || !(self.away)(hour.from, hour.to)).then_some(says)
    }

    fn classes(&self) -> Vec<Class<'a>> {
        let looked = self.looked;
        let promised = self.model.classes.iter();
        let promised = promised.filter_map(|class| Some((&class.name, class.promise.slo()?)));
        promised
            .map(|(name, slo)| {
                let told = |hour: &'a Hour| Some((self.says(hour, name)?, hour));
                let hours = || looked.hours.iter().filter_map(told);
                Class {
                    name,
                    slo,
                    last: looked.now.iter().find_map(told).or_else(|| hours().next()),
                    in_a_row: hours().take(IN_A_ROW).collect(),
                }
            })
            .collect()
    }

    /// Whether the last that is known of `class` is that its promise is not kept.
    fn misses(&self, class: &Class<'_>) -> bool {
        match class.last {
            Some((kept, _)) => !kept,
            None => self.question.is_some_and(|question| {
                question.asked.withdrawn.is_none() && question.is_about(class.name)
            }),
        }
    }

    /// The numbers of a class that missed its promise in `hour`.
    fn missed(&self, class: &Class<'_>, hour: &Hour) -> String {
        let of = of_class(hour, class.name);
        let got = of.map_or_else(String::new, |of| match &of.verdict {
            Some(Verdict::Missed(targets)) => got(of, class.slo, targets),
            _ => String::new(),
        });
        format!("From {}, {got}", self.hour(hour))
    }

    /// Why the hour until now does not tell of `class`, and what the last one
    /// that did says.
    fn cannot_tell(&self, class: &Class<'_>, of: &OfClass, hour: &Hour) -> String {
        let name = class.name;
        let both = [Target::First, Target::Each];
        let numbers = || got(of, class.slo, &both);
        let goal = &class.slo.goodput;
        let why = match &of.verdict {
            None | Some(Verdict::Kept) => String::new(),
            // The server went away in it.
            Some(Verdict::Missed(_)) => {
                return format!(
                    "{name} had calls that failed or waited, since the server of the model went away and came back. That says nothing against its promise. Ops look at why, in the namespace `{}`",
                    models_namespace(&self.model.team)
                );
            }
            Some(Verdict::TooFew) if of.gets.calls.most == 0 => format!("{name} had no calls"),
            Some(Verdict::TooFew) => format!(
                "{name} had {} calls, too few to tell",
                between(of.gets.calls, |n| n.to_string())
            ),
            Some(Verdict::TooClose(targets)) => format!(
                "{name} is too close to its promise of {goal} to tell: {}",
                got(of, class.slo, targets)
            ),
            Some(Verdict::Left(_)) => format!(
                "{name} did well by the answers that ended: {}. Beside those, {} callers left before their answer ended, which counts neither way",
                numbers(),
                between(of.gets.left(), |n| n.to_string())
            ),
            Some(Verdict::BrokeOff(calls)) => format!(
                "{name} did well by the answers that ended: {}. Beside those, up to {calls} broke off, and nothing tells whether the model or the callers ended them",
                numbers()
            ),
            Some(Verdict::Past(calls)) => format!(
                "{name} cannot be judged, since up to {calls} calls were not counted, of all models on {} together",
                self.cluster
            ),
            Some(Verdict::Unseen(hole)) => format!(
                "{name} cannot be judged, since Prometheus lacks some of its numbers from {}",
                self.hours(&hole.from, &hole.to)
            ),
        };
        let last = match class.last {
            Some((_, last)) if last.to.as_jiff() != hour.to.as_jiff() => format!(
                "It got what it is promised in the last hour that could be judged, {}",
                self.hour(last)
            ),
            _ => "No hour of the last day could be judged, so its proof stands".to_owned(),
        };
        format!("{why}. {last}")
    }

    /// What the hour until now says of the classes that do not miss, each in a
    /// sentence, and of those that are promised nothing.
    fn how(&self, classes: &[Class<'_>]) -> String {
        let hour = match &self.looked.now {
            Ok(hour) => hour,
            Err(_) => return self.until_then(classes),
        };
        let told = |class: &&Class<'_>| self.says(hour, class.name).is_some();
        let kept = classes.iter().filter(|class| !self.misses(class));
        let (kept, unsure): (Vec<_>, Vec<_>) = kept.partition(told);
        let mut said = Vec::new();
        if !kept.is_empty() {
            let names: Vec<&Name> = kept.iter().map(|class| class.name).collect();
            said.push(got_it(&names));
        }
        for class in unsure {
            let of = of_class(hour, class.name);
            said.extend(of.map(|of| self.cannot_tell(class, of, hour)));
        }
        for of in hour.classes.iter().filter(|of| of.verdict.is_none()) {
            said.push(format!(
                "{} is promised nothing, and {}",
                of.class,
                gets(of)
            ));
        }
        if said.is_empty() {
            return String::new();
        }
        let said = said.join(". ");
        // Said already, with the numbers of a class that misses.
        let misses = classes.iter().filter(|class| self.misses(class));
        let mut last = misses.filter_map(|class| Some(class.last?.1));
        if last.next_back().is_some_and(|last| last == hour) {
            return format!(". {said}");
        }
        format!(". From {}, {said}", self.hour(hour))
    }

    /// What was known of the classes that do not miss before Tenir could no
    /// longer see.
    fn until_then(&self, classes: &[Class<'_>]) -> String {
        let mut by_hour: Vec<(&Hour, Vec<&Name>)> = Vec::new();
        for class in classes {
            if let Some((true, hour)) = class.last {
                match by_hour.iter_mut().find(|(of, _)| *of == hour) {
                    Some((_, names)) => names.push(class.name),
                    None => by_hour.push((hour, vec![class.name])),
                }
            }
        }
        let said = by_hour.iter().map(|(hour, names)| {
            format!(
                ". The last that it saw, from {}, is that {}",
                self.hour(hour),
                got_it(names)
            )
        });
        said.collect()
    }

    /// Since when Tenir cannot see, why and whose turn it is.
    fn blind(&self, blind: &Blind) -> String {
        let called = version_name(self.model, self.version);
        let (why, turn) = unseen(&blind.why, self.model, &called);
        let since = blind.since.as_ref().map_or_else(
            || "Tenir cannot see what they get".to_owned(),
            |at| format!("Tenir has not seen what they get since {}", self.time(at)),
        );
        format!("{since}: {why}. {turn}, and Tenir asks again by itself")
    }

    /// What comes next where a promise is not kept.
    fn next(&self, missed: &[&Class<'_>]) -> String {
        let model = self.model;
        match self.question {
            Some(question) if question.asked.is_open() => question.turn(model),
            Some(question)
                if missed
                    .iter()
                    .all(|class| question.holds_back(class.name, self.now)) =>
            {
                question.answered(model).unwrap_or_default()
            }
            _ => {
                // While Tenir cannot see, it is the turn of ops.
                let rests = match &self.looked.now {
                    Ok(_) => "Nobody has to do anything yet. ",
                    Err(_) => "",
                };
                format!(
                    "{rests}Tenir asks {} what to do about it once that is so for two full hours in a row",
                    model.team
                )
            }
        }
    }

    /// The line of the status. With `changes`, a change of this tick says itself
    /// what comes next.
    pub fn line(&self, changes: bool) -> String {
        let classes = self.classes();
        let open_at = open_at(self.cluster, self.model);
        let missed: Vec<&Class<'_>> = classes.iter().filter(|c| self.misses(c)).collect();
        let is_asked = self.question.is_some_and(|q| q.asked.is_open());
        let mut line = if !missed.is_empty() {
            let names: Vec<&Name> = missed.iter().map(|class| class.name).collect();
            let what = match names.len() {
                1 => "does not get what it is promised",
                _ => "do not get what they are promised",
            };
            format!("{open_at}, and {} {what}", named(&names))
        } else if self.is_kept() {
            format!("{open_at}, and Tenir keeps it")
        } else {
            open_at
        };
        if let Err(blind) = &self.looked.now {
            line.push_str(&format!(". {}", self.blind(blind)));
        }
        if !self.as_accepted {
            line.push_str(&format!(
                ". Its file has changed, and this is still the model as it was before: Tenir cannot change one that serves yet. {} takes that change back, or declares the model again under another name",
                self.model.team
            ));
        }
        for class in &missed {
            if let Some((_, hour)) = class.last {
                line.push_str(&format!(
                    ". {}, and {} is promised",
                    self.missed(class, hour),
                    class.slo.goodput
                ));
            }
            let since = self.since(class);
            let hour = class.last.map(|(_, hour)| hour.from);
            if let Some(since) =
                since.filter(|since| hour.is_none_or(|from| since.as_jiff() < from.as_jiff()))
            {
                line.push_str(&format!(". That has been so since {}", self.time(&since)));
            }
        }
        line.push_str(&self.how(&classes));
        if !missed.is_empty() {
            if !changes {
                line.push_str(&format!(". {}", self.next(&missed)));
            }
        } else if let Some(question) = self.question.filter(|_| is_asked && !changes) {
            line.push_str(&format!(
                ". {}. Tenir takes its question back once the promise is kept for two full hours in a row",
                question.turn(self.model)
            ));
        }
        line
    }

    /// Since when the promise of a class that misses is not kept.
    fn since(&self, class: &Class<'_>) -> Option<Timestamp> {
        let asked = self
            .question
            .filter(|question| question.asked.withdrawn.is_none() && question.is_about(class.name));
        let asked = asked.and_then(|question| question.since);
        let hours = class.in_a_row.iter().take_while(|(kept, _)| !kept);
        asked.or_else(|| hours.last().map(|(_, hour)| hour.from))
    }

    /// Whether Tenir keeps the model: the last verdict stands for an hour in
    /// which it cannot see.
    pub fn is_kept(&self) -> bool {
        let sees = match &self.looked.now {
            Ok(_) => true,
            Err(blind) => {
                let since = blind.since.map(|since| since.as_jiff());
                let blind = since.map(|since| self.now.as_jiff().duration_since(since));
                blind.is_some_and(|blind| blind.unsigned_abs() < WINDOW)
                    && !self.looked.hours.is_empty()
            }
        };
        sees && self.as_accepted
            && self.proof.is_some()
            && self
                .question
                .is_none_or(|question| !question.asked.is_open())
            && !self.classes().iter().any(|class| self.misses(class))
    }

    /// The numbers behind the line, each with its hour.
    pub fn card(&self) -> Vec<CardLine> {
        let mut card = Vec::new();
        let mut says = |label: String, value: String| card.push(CardLine { label, value });
        let numbers = |of: &OfClass, slo: Option<&Slo>, hour: &Hour| {
            let mut said = match slo {
                Some(slo) if of.gets.calls.most > 0 => format!(
                    "{}; {} is promised",
                    got(of, slo, &[Target::First, Target::Each]),
                    slo.goodput
                ),
                Some(slo) => format!("no calls; {} is promised", slo.goodput),
                None => format!("{}; nothing is promised", gets(of)),
            };
            let left = of.gets.left();
            if left.most > 0 {
                let left = between(left, |n| n.to_string());
                said.push_str(&format!("; {left} callers left before their answer ended"));
            }
            format!("{said} ({})", self.hour(hour))
        };
        for class in &self.model.classes {
            if let Ok(hour) = &self.looked.now
                && let Some(of) = of_class(hour, &class.name)
            {
                says(
                    class.name.to_string(),
                    numbers(of, class.promise.slo(), hour),
                );
            }
        }
        for class in self.classes() {
            let is_now = |hour: &Hour| {
                let now = self.looked.now.as_ref();
                now.is_ok_and(|now| now.to.as_jiff() == hour.to.as_jiff())
            };
            for (n, (_, hour)) in class.last.iter().chain(&class.in_a_row).enumerate() {
                // What is said above, and one that is both.
                if is_now(hour) || (n > 0 && class.last.is_some_and(|(_, last)| last == *hour)) {
                    continue;
                }
                if let Some(of) = of_class(hour, class.name) {
                    says(
                        format!("{}, before", class.name),
                        numbers(of, Some(class.slo), hour),
                    );
                }
            }
        }
        if let Ok(hour) = &self.looked.now
            && let Some(door) = &hour.door
        {
            let value = format!(
                "{} calls answered, {} refused for what the caller sent, {} failed ({})",
                door.well,
                door.callers,
                door.failed,
                self.hour(hour)
            );
            says("all classes".to_owned(), value);
        }
        if let Some(proof) = &self.proof {
            says("proof".to_owned(), proof.clone());
        }
        card
    }
}

/// What this tick does about the question of a model.
enum Turn {
    Nothing,
    /// It asks it, or goes on doing so.
    Asks(Id, Decision, String),
    TakesBack(Id, Decision, String),
    /// It does not see whether what is open is right by now.
    Holds,
}

impl Known<'_> {
    fn turn(&self, record: &tenir_record::Snapshot) -> Result<Turn, String> {
        let classes = self.classes();
        if let Some(question) = self.question.filter(|q| q.asked.is_open()) {
            let mut about = classes.iter().filter(|c| question.is_about(c.name));
            if about.all(|class| class.all(true)) {
                let why = format!(
                    "Its callers got what they are promised for two full hours in a row: {}.",
                    classes
                        .iter()
                        .filter(|c| question.is_about(c.name))
                        .flat_map(|class| {
                            let hours = class.in_a_row.iter().rev();
                            hours.filter_map(|(_, hour)| {
                                let of = of_class(hour, class.name)?;
                                let got = got(of, class.slo, &[Target::First, Target::Each]);
                                Some(format!("{} from {}: {got}", class.name, self.hour(hour)))
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(". ")
                );
                let withdrawn = tenir_record::decision::Withdrawn {
                    at: crate::now(),
                    why: why.clone(),
                };
                let asked = Decision {
                    withdrawn: Some(withdrawn),
                    ..question.asked.clone()
                };
                return Ok(Turn::TakesBack(question.id.clone(), asked, why));
            }
            return Ok(if self.looked.whole {
                Turn::Nothing
            } else {
                Turn::Holds
            });
        }
        let held = |class: &Class<'_>| {
            let question = self.question.as_ref();
            question.is_some_and(|question| question.holds_back(class.name, self.now))
        };
        let misses: Vec<&Class<'_>> = classes
            .iter()
            .filter(|class| class.all(false) && !held(class))
            .collect();
        let since = misses.iter().filter_map(|c| c.in_a_row.last());
        let since = since
            .map(|(_, hour)| hour.from)
            .min_by_key(Timestamp::as_jiff);
        let Some(since) = since else {
            return Ok(if self.looked.whole {
                Turn::Nothing
            } else {
                Turn::Holds
            });
        };
        let numbers = misses.iter().map(|class| {
            let hours = class.in_a_row.iter().rev();
            let hours: Vec<String> = hours.map(|(_, hour)| self.missed(class, hour)).collect();
            format!(
                "{} is promised {}. {}",
                class.name,
                class.slo.goodput,
                hours.join(". ")
            )
        });
        let numbers = numbers.collect::<Vec<_>>().join(". ");
        let names: Vec<&Name> = misses.iter().map(|class| class.name).collect();
        let number = promise::next(self.question.as_ref());
        let of = (self.model, self.version);
        let (id, asked) = promise::asks(record, self.cluster, of, number, since, &names, &numbers)?;
        let body = asks(&id, &asked);
        Ok(Turn::Asks(id, asked, body))
    }
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// What the status says of a model that the door lets callers in to, with
    /// the change that asks its team about a promise, or takes that back.
    pub(super) async fn keeps(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        dir: &WorkloadDir,
        seen: &mut Seen,
    ) -> String {
        let (cluster, record) = (&self.cluster, from.record);
        let (workload, now) = (model.workload(), crate::now());
        let question = promise::last(record, cluster, model, version);
        if let Some(says) = self.is_away(from, model, version).await {
            self.hold_the_question(model, version, question.as_ref(), seen);
            return says;
        }
        let is_open = question.is_some_and(|question| question.asked.is_open());
        let Some(looked) = self.looks(from, model, version, is_open, now).await else {
            self.hold_the_question(model, version, question.as_ref(), seen);
            return serves(record, cluster, model);
        };
        // Only a promise that was missed needs the pods.
        let missed = |hour: &Hour| {
            let classes = hour.classes.iter();
            classes
                .filter_map(|of| of.verdict.as_ref()?.says())
                .any(|kept| !kept)
        };
        let called = version_name(model, version);
        let pods = if looked.now.iter().chain(&looked.hours).any(missed) {
            from.on.pods_of(&model.team, &called).await
        } else {
            Ok(Vec::new())
        };
        let away = |since: Timestamp, until: Timestamp| {
            let pods = pods.as_ref();
            pods.is_ok_and(|p| went_away(p, &called, version.replicas, (since, until)).is_some())
        };
        let known = Known {
            cluster,
            model,
            version,
            looked: &looked,
            question,
            proof: asked::proven_by(record, cluster, model, version),
            as_accepted: as_accepted(model, &dir.workload),
            away: &away,
            now,
        };
        let turn = match &pods {
            Ok(_) => known.turn(record),
            Err(why) => {
                self.say_once(format!("the pods of {workload} could not be read: {why}"));
                Ok(Turn::Holds)
            }
        };
        let turn = turn.unwrap_or_else(|why| {
            self.say_once(format!(
                "{} cannot be asked about {workload}: {why}",
                model.team
            ));
            Turn::Nothing
        });
        let gets = Gets {
            kept: known.is_kept(),
            card: known.card(),
        };
        seen.gets.insert(workload.clone(), gets);
        let line = known.line(matches!(turn, Turn::Asks(..) | Turn::TakesBack(..)));
        let lead = |step, id, asked, title, body| Leads {
            workload: workload.clone(),
            branch: self.asks_on(model, version, question.as_ref(), step),
            title,
            body,
            next: Next::Now(Box::new(from.platform.clone())),
            step,
            why: Some(line.clone()),
            decisions: vec![(id, asked)],
            entry: None,
        };
        let lead = match turn {
            Turn::Nothing => return line,
            Turn::Holds => {
                self.hold_the_question(model, version, question.as_ref(), seen);
                return line;
            }
            Turn::Asks(id, asked, body) => {
                let title = format!(
                    "Ask {} about {workload} on {cluster}, which does not keep what it promises",
                    model.team
                );
                lead(Step::AsksTeam, id, asked, title, body)
            }
            Turn::TakesBack(id, asked, why) => {
                let title = format!(
                    "Take back the question about {workload} on {cluster}, which keeps what it promises again"
                );
                lead(Step::TakesBack, id, asked, title, why)
            }
        };
        let says = lead.now(cluster, None);
        seen.leads.push(lead);
        says
    }

    /// What is known of what the callers of `version` get, or nothing before
    /// Tenir has looked.
    async fn looks(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        in_a_row: bool,
        now: Timestamp,
    ) -> Option<Looked> {
        let address = numbers::address(from.charter, from.platform)?;
        let prometheus = match from.on.prometheus(&address)? {
            Ok(prometheus) => prometheus,
            Err(why) => {
                return Some(Looked {
                    now: Err(Blind::from(why)),
                    hours: Vec::new(),
                    whole: false,
                });
            }
        };
        // Until then its own proof is in the numbers.
        let since = asked::proven_at(from.record, &self.cluster, model, version);
        let of = Asked::of(model, |_| since)?;
        let workload = model.workload();
        let mut watch = self.placing.watch(&workload);
        let looked = watch.look(&prometheus, &of, in_a_row, &now).await.cloned();
        self.placing.watches(&workload, watch);
        if let Some(Looked {
            now: Err(blind), ..
        }) = &looked
        {
            self.say_once(format!(
                "Tenir cannot see how {workload} does: {}",
                blind.why
            ));
        }
        looked
    }

    /// What the status says of a model that is open and answers nobody now, and
    /// whose turn it is: Tenir repairs none of that yet.
    async fn is_away(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
    ) -> Option<String> {
        let name = version_name(model, version);
        let server = from.on.server(&model.team, &name, version.replicas).await;
        let Ok(Server::Starting(shown)) = server else {
            return None;
        };
        let of = Of {
            cluster: &self.cluster,
            charter: from.charter,
            model,
            version,
            shown: &shown,
            before: Before::default(),
            now: jiff::Timestamp::now(),
        };
        if of.answers() {
            return None;
        }
        let namespace = models_namespace(&model.team);
        let look = format!(
            "Tenir does not repair a model that serves yet. If that lasts, ops look at `{name}` in the namespace `{namespace}`"
        );
        let says = match of.read() {
            At::Gone => format!(
                "its server is not on the cluster. Ops look at whether Argo CD has applied `{}`, which brings it",
                self.models.name
            ),
            At::Goes(says) | At::Failing(says) if says.contains(". ") || says.contains(": ") => {
                says
            }
            At::Goes(says) | At::Failing(says) => format!("{says}. {look}"),
            At::Fails(fails) => {
                let ops = fails.ops;
                let ops = ops
                    .unwrap_or_else(|| format!("look at `{name}` in the namespace `{namespace}`"));
                format!(
                    "its server does not come up: {}. Tenir does not repair a model that serves yet. Ops {ops}",
                    fails.why
                )
            }
        };
        Some(format!(
            "it is open to its callers on {}, at `{}`, and nobody gets an answer now: {says}",
            self.cluster,
            super::address(model)
        ))
    }

    fn asks_on(
        &self,
        model: &PlacedModel,
        version: &ModelVersion,
        question: Option<&Question<'_>>,
        step: Step,
    ) -> String {
        let next = promise::next(question);
        let which = if step == Step::TakesBack {
            format!("{}-kept", next - 1)
        } else {
            next.to_string()
        };
        format!(
            "{}{ASK}{}/{}-{}-promise-{which}",
            self.branch_prefix,
            self.cluster,
            model.workload(),
            version.id
        )
    }

    /// Holds the changes of a model's question as they are, if one is open.
    fn hold_the_question(
        &self,
        model: &PlacedModel,
        version: &ModelVersion,
        question: Option<&Question<'_>>,
        seen: &mut Seen,
    ) {
        for step in [Step::AsksTeam, Step::TakesBack] {
            seen.leads.push(Leads {
                workload: model.workload(),
                branch: self.asks_on(model, version, question, step),
                title: String::new(),
                body: String::new(),
                next: Next::Later,
                step,
                why: None,
                decisions: Vec::new(),
                entry: None,
            });
        }
    }
}
