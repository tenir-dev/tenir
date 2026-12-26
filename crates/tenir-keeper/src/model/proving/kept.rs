// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether a model that serves is kept, and what its team reads of it.
//!
//! It is kept when it is what its team accepted, its last proof passed, no
//! question about it is open, and every promise was kept in the last hour that
//! tells ([`Looked::last`]). That is worked out on every tick from the record and
//! from Prometheus, and written down nowhere: any hour can be judged again for
//! as long as Prometheus has it, and what was asked is in the record. So a
//! keeper that starts again says that it has not looked, until it has, and asks
//! nothing on one hour.
//!
//! An hour in which the server went away, or what passes it its calls, says
//! nothing against the promise: that is for ops, and the status says so. Two of
//! them in a row make the model unmet, still for ops ([`Looked::trouble`]). The
//! numbers behind a line are on the model's card.

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::traffic::Slo;
use tenir_record::values::Timestamp;
use tenir_record::{Decision, Id, Name, Snapshot};

use super::super::held;
use super::super::live::{
    Against, Answered, Asked, Between, Blind, IN_A_ROW, Looked, OfClass, Seen as Hour, Span, Stood,
    Target, Trouble, Verdict, WINDOW, Why,
};
use super::super::on_cluster::Server;
use super::super::place::{ASK, Gets, Leads, Next, Seen, Step, as_accepted, of_its_file};
use super::super::server::{At, Before, Of};
use super::promise::{self, Question};
use super::{From, asked, asks, numbers, open_at, serves};
use crate::execute::Checker;
use crate::state::CardLine;
use crate::{Keeper, RecordSource};

/// Within how long Prometheus reads each pod again, so that it has the last
/// calls of a proof that was over before.
const READ_AGAIN: jiff::SignedDuration = jiff::SignedDuration::from_mins(1);

/// From when on the numbers of `version` are of its callers.
pub(in crate::model) fn open_since(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Timestamp> {
    let proven = asked::proven_at(record, cluster, model, version)?;
    Some(Timestamp::from_jiff(proven.as_jiff() + READ_AGAIN))
}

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

/// `chat and documents`.
fn named(classes: &[&Name]) -> String {
    let names: Vec<&str> = classes.iter().map(|class| class.as_str()).collect();
    match names.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => names.concat(),
    }
}

/// `says` as a sentence begins.
fn begun(says: &str) -> String {
    let mut letters = says.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// What the calls of a class with a promise got, by `targets`.
pub(in crate::model) fn got(of: &OfClass, slo: &Slo, targets: &[Target]) -> String {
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
        "ops look at whether it reads the pods of `{called}` in the namespace `{}`",
        models_namespace(&model.team)
    );
    let look = "ops look at it".to_owned();
    match why {
        Why::NoAnswer { address, why, .. } => (
            format!("Prometheus at `{address}` does not answer: {why}"),
            look,
        ),
        Why::LetsNobodyIn { address, status } => (
            format!(
                "Prometheus at `{address}` wants a sign-in that Tenir does not have (HTTP {status})"
            ),
            "ops let the keeper of Tenir ask it without one".to_owned(),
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
            format!("they got {calls} answers, and Prometheus has no number of how those were"),
            reads,
        ),
        Why::NotKept(number) => (
            format!("Prometheus does not keep `{number}`, without which nothing can be told"),
            "ops have it keep that one".to_owned(),
        ),
    }
}

/// How the callers of one class do.
struct Class<'a> {
    name: &'a Name,
    slo: &'a Slo,
    /// What the hour until now says of it.
    now: Option<&'a OfClass>,
    /// Whether the promise was kept in the last hour that tells, and that hour.
    last: Option<(bool, &'a Hour)>,
    /// The same of the hours of the clock that tell, from the last one.
    hours: Vec<(bool, &'a Hour)>,
    /// The question that says that it was missed, where no hour tells: one that
    /// is open, or whose answer holds.
    asked: Option<Question<'a>>,
    /// What keeps it from being judged, hour after hour.
    trouble: Option<Trouble>,
}

impl<'a> Class<'a> {
    /// The last hours of the clock that it takes to ask, or to take that back.
    fn in_a_row(&self) -> impl DoubleEndedIterator<Item = &(bool, &'a Hour)> {
        self.hours.iter().take(IN_A_ROW)
    }

    /// Whether all of those kept the promise, or none, and that is still so.
    fn all(&self, kept: bool) -> bool {
        self.last.is_some_and(|(last, _)| last == kept)
            && self.hours.len() >= IN_A_ROW
            && self.in_a_row().all(|(of, _)| *of == kept)
    }

    /// Whether the last that is known is that its promise is not kept.
    fn misses(&self) -> bool {
        self.last.map_or(self.asked.is_some(), |(kept, _)| !kept)
    }
}

/// What is known of a model that serves.
pub(super) struct Known<'a> {
    pub cluster: &'a Name,
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub looked: &'a Looked,
    /// All that was asked about its promises, from the first.
    pub questions: Vec<Question<'a>>,
    /// What its last proof says, once that let its callers in.
    pub proof: Option<String>,
    /// What the status says of its file, while its callers are not as that says.
    pub of_its_file: Option<String>,
    /// Whether it is all that its file asks for.
    pub is_as_asked: bool,
    /// Whether the version before it is still up, so that one that misses a
    /// promise goes by itself, and nobody is asked about that.
    pub is_held: bool,
    pub now: Timestamp,
}

impl<'a> Known<'a> {
    /// `13:00 to 14:00 UTC`, with the day when it is another than today.
    fn hours(&self, from: &Timestamp, to: &Timestamp) -> String {
        format!("{} to {}", from.as_jiff().strftime("%H:%M"), self.time(to))
    }

    fn hour(&self, of: &Hour) -> String {
        self.hours(&of.from, &of.to)
    }

    /// `13:00 UTC`, with the day when it is another than today.
    fn time(&self, at: &Timestamp) -> String {
        let day = |at: &Timestamp| at.as_jiff().strftime("%Y-%m-%d").to_string();
        let of = day(at);
        let time = at.as_jiff().strftime("%H:%M");
        if of == day(&self.now) {
            format!("{time} UTC")
        } else {
            format!("{time} UTC on {of}")
        }
    }

    fn classes(&self) -> Vec<Class<'a>> {
        let looked = self.looked;
        let promised = self.model.classes.iter();
        let promised = promised.filter_map(|class| Some((&class.name, class.promise.slo()?)));
        promised
            .map(|(name, slo)| {
                let now = looked.now.as_ref().ok();
                let hours = looked.seen();
                let mut questions = self.questions.iter().rev();
                let asked = questions.find(|question| question.is_about(name));
                Class {
                    name,
                    slo,
                    now: now.and_then(|now| now.of(name)),
                    last: looked.last(name),
                    hours: hours.filter_map(|h| Some((h.says(name)?, h))).collect(),
                    asked: asked
                        .filter(|q| q.asked.is_open() || q.holds(self.now))
                        .filter(|_| looked.whole)
                        .copied(),
                    trouble: looked.trouble(name),
                }
            })
            .collect()
    }

    /// The question that waits for an answer.
    fn open(&self) -> Option<&Question<'a>> {
        self.questions.iter().find(|q| q.asked.is_open())
    }

    /// The answer that holds for `class`, however many others were asked about
    /// since.
    fn answer(&self, class: &Class<'_>) -> Option<&Question<'a>> {
        let mut last = self.questions.iter().rev();
        last.find(|question| question.is_about(class.name) && question.holds(self.now))
    }

    /// The numbers of a class that missed its promise in `hour`.
    fn missed(&self, class: &Class<'_>, hour: &Hour) -> String {
        let got = hour.of(class.name).map_or_else(String::new, |of| {
            let Some(Verdict::Missed(targets)) = &of.verdict else {
                return String::new();
            };
            got(of, class.slo, targets)
        });
        format!("From {}, {got}", self.hour(hour))
    }

    /// Since when the promise of a class that misses it now is not kept, by the
    /// hours of the clock. Nothing when that is so of the hour until now alone.
    fn since(&self, class: &Class<'_>) -> Option<String> {
        let missed = class.hours.iter().take_while(|(kept, _)| !kept);
        let (_, first) = missed.last()?;
        // Nobody looked at those before a day ago.
        let ago = self.now.as_jiff().duration_since(first.from.as_jiff());
        let all = self.looked.whole && ago.as_hours() < 24;
        let or_earlier = if all { "" } else { " or earlier" };
        Some(format!("since {}{or_earlier}", self.time(&first.from)))
    }

    /// What the last hour that tells of a class said.
    fn before(&self, class: &Class<'_>, many: bool) -> String {
        let (it, its) = if many {
            ("they", "their")
        } else {
            ("it", "its")
        };
        let when = |did: &str, when: String| {
            format!("; {it} {did} {its} promise when last judged, {when}")
        };
        match (class.last, &class.asked) {
            (Some((true, hour)), _) => when("kept", self.hour(hour)),
            (Some((false, hour)), _) => when("missed", self.hour(hour)),
            (None, Some(question)) => format!(
                "; {it} missed {its} promise when {} was asked about it, on {}",
                self.model.team,
                question.asked_on()
            ),
            (None, None) if self.looked.whole => {
                format!("; no hour of the last day could be judged, so {its} proof stands")
            }
            (None, None) if self.looked.now.is_ok() => {
                "; Tenir has not read the hours before yet, and does so by itself".to_owned()
            }
            (None, None) => String::new(),
        }
    }

    /// What the hour until now says of one class, or of `many` that did the same:
    /// all that follows on their names. `too` when another did well.
    fn did(&self, class: &Class<'_>, hour: &Hour, many: bool, too: bool) -> String {
        let (is, its) = if many {
            ("they are", "their")
        } else {
            ("it is", "its")
        };
        let within = self.within(hour);
        let now = class
            .now
            .and_then(|of| Some((of.gets.calls, of.verdict.as_ref()?)));
        let Some((calls, verdict)) = now else {
            return format!(" had no numbers{within}{}", self.before(class, many));
        };
        let cannot = |why: String| {
            let before = self.before(class, many);
            format!(" could not be judged{within}, since {why}{before}")
        };
        let well = |but: String| {
            let last = class.last.is_none_or(|(kept, _)| !kept);
            let last = last.then(|| self.before(class, many));
            let last = last.unwrap_or_default();
            if too {
                format!(" too, by the answers that ended: {but}{last}")
            } else {
                format!(" got what {is} promised{within}, by the answers that ended: {but}{last}")
            }
        };
        match verdict {
            Verdict::Kept => format!(" got what {is} promised{within}"),
            Verdict::Missed(targets) if hour.stood == Stood::Yes => {
                let what = match targets[..] {
                    [Target::First] => "the first token",
                    [Target::Each] => "the tokens after the first",
                    _ => "their tokens",
                };
                let why = format!("too few of {its} calls got {what} in time");
                match self.since(class) {
                    Some(since) => {
                        let has = if many { "have" } else { "has" };
                        format!(" {has} missed {its} promise {since}: {why}")
                    }
                    None => format!(" missed {its} promise{within}: {why}"),
                }
            }
            Verdict::Missed(_) | Verdict::Unseen(_) if hour.stood == Stood::No => {
                cannot("a pod of the model went away or started again in that hour".to_owned())
            }
            Verdict::Missed(_) => cannot(
                "calls were late or failed, and Tenir cannot tell whether that was the model or a pod of it that went away"
                    .to_owned(),
            ),
            Verdict::TooFew => {
                let calls = match calls.most {
                    0 => "no calls".to_owned(),
                    _ => format!("{} calls", between(calls, |n| n.to_string())),
                };
                let few = if calls == "no calls" { "" } else { ", too few to tell" };
                format!(" had {calls}{within}{few}{}", self.before(class, many))
            }
            Verdict::TooClose(_) => cannot(format!("what it got is too close to what {is} promised")),
            Verdict::Left(left) => well(format!("{left} callers left before theirs did")),
            Verdict::BrokeOff(calls) => {
                well(format!("up to {calls} broke off, and nothing tells why"))
            }
            Verdict::Past(calls) => cannot(format!(
                "up to {calls} calls were not counted, of all models on {} together",
                self.cluster
            )),
            Verdict::Unseen(hole) => cannot(format!(
                "Prometheus lacks some of the numbers from {}",
                self.hours(&hole.from, &hole.to)
            )),
        }
    }

    /// The same of a class in trouble.
    fn troubled(&self, class: &Class<'_>, many: bool) -> Option<String> {
        let trouble = class.trouble?;
        let has = if many { "have" } else { "has" };
        let since = self.time(&trouble.since);
        let did = if trouble.failed {
            format!(" {has} had calls that failed or waited since {since}")
        } else {
            format!(" could not be judged since {since}")
        };
        let why = match (trouble.went, trouble.failed) {
            (true, _) => ", because a pod of the model keeps going away",
            (_, true) => {
                ", and Prometheus does not read every pod of the model, which would tell why"
            }
            _ => ", because Prometheus does not read every pod of the model",
        };
        let last = class.last.map(|_| self.before(class, many));
        Some(format!("{did}{why}{}", last.unwrap_or_default()))
    }

    /// ` in the hour until 14:50 UTC`.
    fn within(&self, hour: &Hour) -> String {
        let of = hour.to.as_jiff().duration_since(hour.from.as_jiff());
        if of.unsigned_abs() < WINDOW {
            // It is open for less than that.
            return format!(" from {}", self.hour(hour));
        }
        format!(" in the hour until {}", self.time(&hour.to))
    }

    /// What each class with a promise got, and until when: those that miss first.
    /// Those that did the same share a clause, and the hour is said once.
    fn got(&self, classes: &[Class<'_>], hour: Option<&Hour>) -> String {
        let is_kept = |class: &Class<'_>| hour.and_then(|hour| hour.says(class.name));
        let too = classes.iter().any(|class| is_kept(class) == Some(true));
        let says = |class: &Class<'_>, many| match hour {
            _ if class.trouble.is_some() && is_kept(class).is_none() => {
                self.troubled(class, many).unwrap_or_default()
            }
            Some(hour) => self.did(class, hour, many, too),
            None => {
                let before = self.before(class, many);
                let after = before.trim_start_matches("; ").to_owned();
                let it = if many { "they " } else { "it " };
                after
                    .strip_prefix(it)
                    .map_or(after.clone(), |did| format!(" {did}"))
            }
        };
        let mut sorted: Vec<&Class<'_>> = classes.iter().collect();
        sorted.sort_by_key(|class| match is_kept(class) {
            _ if class.misses() => 0,
            Some(_) => 1,
            None => 2,
        });
        let mut same: Vec<(String, Vec<&Class<'_>>)> = Vec::new();
        for class in sorted {
            let did = says(class, false);
            match same.iter_mut().find(|(of, _)| *of == did) {
                Some((_, all)) => all.push(class),
                None => same.push((did, vec![class])),
            }
        }
        let clauses = same.iter().filter(|(did, _)| !did.is_empty());
        let clauses = clauses.map(|(did, all)| {
            let names: Vec<&Name> = all.iter().map(|class| class.name).collect();
            let did = match all[..] {
                [first, _, ..] => says(first, true),
                _ => did.clone(),
            };
            if did.starts_with(' ') {
                format!("{}{did}", named(&names))
            } else {
                did
            }
        });
        let said = clauses.collect::<Vec<_>>().join("; ");
        // A time is said once.
        let first = classes.iter().find_map(|class| Some(class.last?.1));
        let (time, again) = match (hour, first) {
            (Some(hour), _) => (self.within(hour), ""),
            (None, Some(hour)) => (format!(" when last judged, {}", self.hour(hour)), " then"),
            (None, None) => return said,
        };
        match said.split_once(&time) {
            Some((before, after)) => format!("{before}{time}{}", after.replace(&time, again)),
            None => said,
        }
    }

    /// Whether nobody called the model in any class since it opened. That is
    /// known for as long as `hour` reaches back to then.
    fn nobody_called(&self, classes: &[Class<'_>], hour: &Hour) -> bool {
        let of = hour.to.as_jiff().duration_since(hour.from.as_jiff());
        let none = |class: &Class<'_>| {
            let verdict = class.now.and_then(|of| of.verdict.as_ref());
            matches!(verdict, Some(Verdict::TooFew))
                && class.last.is_none()
                && class.asked.is_none()
                && class.trouble.is_none()
        };
        of.unsigned_abs() < WINDOW
            && self.proof.is_some()
            && !classes.is_empty()
            && classes.iter().all(none)
            && hour.classes.iter().all(|class| class.gets.calls.most == 0)
            && hour.door.is_none_or(|door| door == Answered::default())
    }

    /// The line of the status: where its callers come in, what they got, and
    /// whose turn it is, when it is somebody's. With `changes`, a change of this
    /// tick says itself what comes next.
    pub fn line(&self, changes: bool) -> String {
        let (team, classes) = (&self.model.team, self.classes());
        let called = version_name(self.model, self.version);
        let namespace = models_namespace(team);
        let mut trouble = classes.iter().filter_map(|class| class.trouble);
        let goes = trouble.clone().any(|trouble| trouble.went);
        let at_pods = if goes {
            format!("ops look at why, in the namespace `{namespace}`")
        } else {
            format!(
                "ops look at whether Prometheus reads the pods of `{called}` in the namespace `{namespace}`"
            )
        };
        let in_trouble = trouble.next().is_some();
        let mut says = Vec::new();
        let mut turns = Vec::new();
        match &self.looked.now {
            Ok(hour) => {
                if classes.is_empty() {
                    says.push("none of them is promised anything".to_owned());
                }
                says.push(if self.nobody_called(&classes, hour) {
                    "Nobody has called it since it opened; its proof stands".to_owned()
                } else {
                    self.got(&classes, Some(hour))
                });
                let went = |class: &Class<'_>| {
                    let verdict = class.now.and_then(|of| of.verdict.as_ref());
                    match verdict {
                        Some(Verdict::Missed(_)) => hour.stood != Stood::Yes,
                        Some(Verdict::Unseen(_)) => hour.stood == Stood::No,
                        _ => false,
                    }
                };
                if in_trouble {
                    turns.push(at_pods);
                } else if classes.iter().any(went) {
                    turns.push(format!("ops look at why, in the namespace `{namespace}`"));
                }
            }
            // That says why there is nothing to see.
            Err(blind) if goes && matches!(blind.why, Why::NoRouter(_) | Why::RouterFails(_)) => {
                says.push(self.got(&classes, None));
                turns.push(at_pods);
            }
            Err(blind) => {
                let (why, turn) = unseen(&blind.why, self.model, &called);
                says.push(blind.since.as_ref().map_or_else(
                    || format!("Tenir cannot see what they get: {why}"),
                    |at| {
                        format!(
                            "Tenir has not seen what they get since {}: {why}",
                            self.time(at)
                        )
                    },
                ));
                says.push(self.got(&classes, None));
                let is_blind = blind.since.is_some_and(|since| !self.is_recent(since));
                let whole = self.looked.whole;
                let is_known = classes.iter().all(|class| whole || class.last.is_some());
                let is_why = in_trouble || classes.iter().any(Class::misses);
                turns.push(if is_why || (self.stands() && is_known) {
                    turn
                } else if is_blind {
                    format!("after an hour without sight the model counts as unmet: {turn}")
                } else {
                    format!("the model is unmet until Tenir has seen that it is kept: {turn}")
                });
            }
        }
        let missed: Vec<&Class<'_>> = classes.iter().filter(|class| class.misses()).collect();
        if let Some(open) = self.open().filter(|_| !changes) {
            turns.push(if missed.iter().any(|class| open.is_about(class.name)) {
                open.turn(self.model)
            } else {
                format!(
                    "Tenir takes its question back once two full hours in a row kept the promise, and until then {}",
                    open.turn(self.model)
                )
            });
        } else if !changes {
            let mut asks = false;
            for class in missed {
                let answer = self.answer(class);
                asks |= answer.is_none() && class.trouble.is_none() && self.looked.now.is_ok();
                let turn = answer.and_then(|a| a.is_to_do(self.model, self.version));
                let left = answer.and_then(|a| a.is_left(self.model));
                match turn {
                    // Another version is on its way already.
                    Some(_) if !self.is_as_asked => {}
                    Some(turn) if !turns.contains(&turn) => turns.push(turn),
                    None => says.extend(left.filter(|left| !says.contains(left))),
                    Some(_) => {}
                }
            }
            if asks && !self.is_held {
                says.push(format!(
                    "Tenir asks {team} what to do once a promise is missed for two full hours in a row"
                ));
            }
        }
        says.retain(|says| !says.is_empty());
        let mut turns = turns.join("; ");
        // The name of a team stays as it is.
        if !turns.starts_with(team.as_str()) {
            turns = begun(&turns);
        }
        let mut line = open_at(self.cluster, self.model);
        let file = self.of_its_file.clone().unwrap_or_default();
        for part in [says.join("; "), turns, file] {
            if !part.is_empty() {
                line.push_str(&format!(". {part}"));
            }
        }
        line
    }

    /// Whether Tenir sees the model, or could less than an hour ago.
    fn stands(&self) -> bool {
        let Err(blind) = &self.looked.now else {
            return true;
        };
        blind.since.is_some_and(|since| self.is_recent(since))
    }

    /// Whether `at` is less than an hour ago.
    fn is_recent(&self, at: Timestamp) -> bool {
        let ago = self.now.as_jiff().duration_since(at.as_jiff());
        ago.as_millis() < i128::try_from(WINDOW.as_millis()).unwrap_or(i128::MAX)
    }

    /// Whether Tenir keeps the model: the last verdict stands for an hour in
    /// which it cannot see, and nobody's proof does before all was looked at.
    pub fn is_kept(&self) -> bool {
        let is_kept = |class: &Class<'_>| match class.last {
            Some((kept, _)) => kept,
            None => self.looked.whole && class.asked.is_none(),
        };
        self.stands()
            && self.is_as_asked
            && self.proof.is_some()
            && self.open().is_none()
            && self
                .classes()
                .iter()
                .all(|class| is_kept(class) && class.trouble.is_none())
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
                && let Some(of) = hour.of(&class.name)
            {
                says(
                    class.name.to_string(),
                    numbers(of, class.promise.slo(), hour),
                );
            }
        }
        for class in self.classes() {
            // Those that are said above, or were already.
            let mut said = vec![self.looked.now.as_ref().ok()];
            for (_, hour) in class.last.iter().chain(class.in_a_row()) {
                if said.contains(&Some(hour)) {
                    continue;
                }
                said.push(Some(hour));
                if let Some(of) = hour.of(class.name) {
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
    /// It has not looked at all that it takes to tell whether what is open is
    /// right by now.
    Holds,
}

impl Known<'_> {
    fn turn(&self, record: &Snapshot) -> Result<Turn, String> {
        let classes = self.classes();
        let otherwise = if self.looked.whole {
            Turn::Nothing
        } else {
            Turn::Holds
        };
        if let Some(question) = self.open() {
            let about = classes.iter().filter(|c| question.is_about(c.name));
            let about: Vec<&Class<'_>> = about.collect();
            if !about.iter().all(|class| class.all(true)) {
                return Ok(otherwise);
            }
            let hours = about.iter().flat_map(|class| {
                class.in_a_row().rev().filter_map(|(_, hour)| {
                    let got = got(
                        hour.of(class.name)?,
                        class.slo,
                        &[Target::First, Target::Each],
                    );
                    Some(format!("{} from {}: {got}", class.name, self.hour(hour)))
                })
            });
            let why = format!(
                "Its callers got what they are promised for two full hours in a row: {}.",
                hours.collect::<Vec<_>>().join(". ")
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
        let misses = classes.iter().filter(|class| class.all(false));
        // What a pod that goes away makes of its calls is for ops.
        let misses = misses.filter(|class| class.trouble.is_none() && self.answer(class).is_none());
        let misses: Vec<&Class<'_>> = misses.collect();
        if misses.is_empty() || self.is_held {
            return Ok(otherwise);
        }
        let numbers = misses.iter().map(|class| {
            let hours = class.in_a_row().rev();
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
        let number = promise::last(&self.questions) + 1;
        let of = (self.model, self.version);
        let (id, asked) = promise::asks(record, self.cluster, of, number, &names, &numbers)?;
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
    /// the change that asks its team about a promise, or takes that back. While
    /// another version is tried or takes over, it is judged by `version` alone:
    /// the one that answered every call when that began.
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
        let of_its_file = of_its_file(model, &dir.workload);
        let just_serves = serves(record, cluster, model);
        let Some(model) = &model.only(&version.id) else {
            return just_serves;
        };
        let questions = promise::questions(record, cluster, model, version);
        let last = promise::last(&questions);
        if let Some(says) = self.is_away(from, model, version, seen).await {
            self.hold_the_question(model, version, last, seen);
            let file = of_its_file;
            let says = file.map_or_else(|| says.clone(), |file| format!("{says}. {file}"));
            seen.lets_in_after(&workload, &says);
            return says;
        }
        let Some(looked) = self.looks(from, model, version, &questions).await else {
            self.hold_the_question(model, version, last, seen);
            return just_serves;
        };
        let known = Known {
            cluster,
            model,
            version,
            looked: &looked,
            questions,
            proof: asked::proven_by(record, cluster, model, version),
            of_its_file,
            is_as_asked: as_accepted(model, &dir.workload),
            is_held: held::is_held(from.platform, &workload),
            now,
        };
        let turn = known.turn(record);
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
        seen.lets_in_after(&workload, &line);
        let lead = |step, id, asked, title, body| Leads {
            workload: workload.clone(),
            branch: self.asks_on(model, version, last, step),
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
                self.hold_the_question(model, version, last, seen);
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
        questions: &[Question<'_>],
    ) -> Option<Looked> {
        let address = numbers::address(from.charter, from.platform)?;
        let prometheus = match from.on.prometheus(&address)? {
            Ok(prometheus) => prometheus,
            Err(why) => {
                return Some(Looked {
                    now: Err(Blind::from(why)),
                    told: Vec::new(),
                    hours: Vec::new(),
                    whole: false,
                });
            }
        };
        // Until then its own proof is in the numbers. Its callers come in a
        // while later still, once that is merged and at the door.
        let since = open_since(from.record, &self.cluster, model, version);
        let of = Asked::of(model, |_| since)?;
        let workload = model.workload();
        let is_open = questions.iter().any(|question| question.asked.is_open());
        let mut watch = self.placing.watch(&workload);
        let looked = watch.look(&prometheus, &of, is_open).await.cloned();
        self.placing.watches(&workload, watch);
        if let Some(Looked {
            now: Err(blind), ..
        }) = &looked
        {
            self.say_once(format!(
                "Tenir cannot see how {workload} does: {}",
                blind.why.in_full()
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
        seen: &Seen,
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
        // The callers go back to the version before while that is up, and what
        // the status says of the switch has that.
        let goes_back = held::is_held(from.platform, &model.workload());
        let look = if goes_back {
            String::new()
        } else {
            format!(
                ". Tenir does not repair a model that serves yet. If that lasts, ops look at `{name}` in the namespace `{namespace}`"
            )
        };
        let again = seen.again.get(&(model.workload(), version.id.clone()));
        let says = match of.read() {
            // A repair of the volume, and not of the model.
            _ if again.is_some() => again.map(|again| again.says.clone()).unwrap_or_default(),
            At::Gone => format!(
                "its server is not on the cluster. Ops look at whether Argo CD has applied `{}`, which brings it",
                self.models.name
            ),
            At::Goes(says) | At::Failing(says) if says.contains(". ") || says.contains(": ") => {
                says
            }
            At::Goes(says) | At::Failing(says) => format!("{says}{look}"),
            At::Fails(fails) if goes_back => {
                format!("its server does not come up: {}", fails.why)
            }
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
        let gets = if of.has_all() {
            "its calls go past its router to any copy that is ready"
        } else if of.answers_at_all() {
            "not every copy of its server answers them now"
        } else {
            "nobody gets an answer now"
        };
        Some(format!(
            "it is open to its callers on {}, at {}, and {gets}: {says}",
            self.cluster,
            super::address(model)
        ))
    }

    fn asks_on(
        &self,
        model: &PlacedModel,
        version: &ModelVersion,
        last: u32,
        step: Step,
    ) -> String {
        let which = if step == Step::TakesBack {
            format!("{last}-kept")
        } else {
            (last + 1).to_string()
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
        last: u32,
        seen: &mut Seen,
    ) {
        for step in [Step::AsksTeam, Step::TakesBack] {
            seen.leads.push(Leads {
                workload: model.workload(),
                branch: self.asks_on(model, version, last, step),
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
