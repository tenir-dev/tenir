// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a model's callers get, class by class, from the last hour's numbers
//! in Prometheus, and whether that is what the model promises.
//!
//! [`Asked`] says of a model what to ask, [`judge`] asks it ([`queries`]) of
//! the [`Prometheus`] that the charter names or of Tenir's own, counts
//! ([`counted`]) and judges ([`mod@verdict`]). [`Watch`] does so beside the
//! keeper's ticks, so that none waits for an answer. [`servers`] reads what the
//! servers of one version say of themselves over any stretch of time.
//!
//! When Tenir cannot see, that is an answer of its own, [`Blind`], and never a
//! verdict or too little traffic.
//!
//! Some calls are in no number that is kept. The router has a time only for an
//! answer that ended: how many began and did not is said ([`Gets::unended`]),
//! and nothing judges by it, since a caller may have left on purpose. A call
//! that the door refused before it asked the router is counted nowhere.
//!
//! Nothing asks yet.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_packs::render::{model, model_door};
use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::Slo;
use tenir_record::values::Timestamp;

mod counted;
mod prometheus;
mod queries;
pub mod servers;
#[cfg(test)]
mod tests;
pub mod verdict;
mod watch;

use counted::{Page, pages, read_until, reads, seen};
pub use prometheus::Prometheus;
use prometheus::Series;
pub use verdict::{Against, Between, Gets, Span, Target, Took, Verdict};
use verdict::{Counted, Elsewhere, NO_END};
pub use watch::Watch;

/// The time that a class is judged over.
pub const WINDOW: Duration = Duration::from_secs(3_600);
/// The fewest calls of a class that say anything of it.
pub const ENOUGH: u64 = 100;
/// How long Prometheus may have read nothing of a pod before Tenir says that
/// it cannot see it, in thousandths of a second. It is as long as Prometheus
/// itself takes a value for the present one.
const BLIND_AFTER: i64 = 300_000;
/// How long all the questions of one judgment may take.
const WITHIN: Duration = Duration::from_secs(30);

/// Why Tenir cannot see what a model's callers get. Each reads as the end of
/// "Tenir cannot see how the model does: …".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Why {
    #[error("Prometheus at {address} does not answer: {why}")]
    NoAnswer { address: String, why: String },
    /// Something in front of it asks for a sign-in, or refuses the keeper.
    #[error(
        "Prometheus at {address} answers HTTP {status}, and Tenir has no credential to give it"
    )]
    LetsNobodyIn { address: String, status: u16 },
    #[error("Prometheus answers with an error: {0}")]
    Error(String),
    #[error("Prometheus answers only in part: {0}")]
    InPart(String),
    #[error("what Prometheus answers makes no sense: {0}")]
    NoSense(String),
    #[error("Prometheus finds no router of {0}")]
    NoRouter(String),
    #[error("Prometheus cannot read the router of {0}")]
    RouterFails(String),
    /// The door had answers for callers, and no router counted a call.
    #[error("the door answered {0} calls, and Prometheus has none of them from a router")]
    NotCounted(u64),
}

/// Tenir cannot see what the callers get. The last verdict stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blind {
    /// The last time it could. Nothing when one answer does not say, which is
    /// so when Prometheus itself is what fails: [`Watch`] remembers it.
    pub since: Option<Timestamp>,
    pub why: Why,
}

impl From<Why> for Blind {
    fn from(why: Why) -> Self {
        Self { since: None, why }
    }
}

/// A time in which Prometheus read nothing of a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hole {
    pub from: Timestamp,
    pub to: Timestamp,
}

/// A version that answers callers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Serves {
    /// Its name on the cluster.
    name: String,
    since: Option<Timestamp>,
}

/// What to ask of one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// `<team>/<model>`.
    model: String,
    namespace: String,
    /// What the router counts its calls under: the name that callers send, and
    /// the one that KServe adds.
    names: Vec<String>,
    /// Each class with its promise and its priority, by which the router tells
    /// it apart.
    classes: Vec<(Name, Option<Slo>, i32)>,
    versions: Vec<Serves>,
}

impl Asked {
    /// What to ask of `model`, or nothing when no version of it serves.
    ///
    /// `since` says from when on a version answers callers. Before that its
    /// router counted its proof under the same classes, so nothing earlier
    /// counts. A version that is leaving is not asked about: what it did says
    /// nothing of the one that took over.
    pub fn of(
        model: &PlacedModel,
        since: impl Fn(&ModelVersion) -> Option<Timestamp>,
    ) -> Option<Self> {
        let serving = model
            .versions
            .iter()
            .filter(|version| version.phase == ModelPhase::Serving);
        let versions: Vec<Serves> = serving
            .map(|version| Serves {
                name: model_door::version_name(model, version),
                since: since(version),
            })
            .collect();
        let namespace = model_door::models_namespace(&model.team);
        let priorities = model::priorities(&model.classes);
        (!versions.is_empty()).then(|| Self {
            model: model.workload().to_string(),
            names: vec![
                model.served_name.to_string(),
                format!("publishers/{namespace}/models/{}", model.served_name),
            ],
            namespace,
            classes: model
                .classes
                .iter()
                .zip(priorities)
                .map(|(class, (name, priority))| {
                    (name.clone(), class.promise.slo().cloned(), priority)
                })
                .collect(),
            versions,
        })
    }
}

/// What the callers of one class got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfClass {
    pub class: Name,
    pub gets: Gets,
    /// Nothing for a class without a promise.
    pub verdict: Option<Verdict>,
}

/// What the door answered to all callers of a model. It knows no class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Answered {
    /// The calls answered with HTTP 2xx, those cut later included.
    pub well: u64,
    /// Those refused for what the caller sent, 4xx.
    pub callers: u64,
    /// Those that failed, 5xx.
    pub failed: u64,
}

/// What the callers of a model got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The time that the numbers are of. A version that serves for less has
    /// its own from then on.
    pub from: Timestamp,
    pub to: Timestamp,
    /// The last part of it in which Prometheus read nothing of a version.
    pub hole: Option<Hole>,
    /// In the order of the model's classes.
    pub classes: Vec<OfClass>,
    /// For the model as a whole. Nothing when Prometheus does not read the
    /// door.
    pub door: Option<Answered>,
}

/// What the callers of a model got, or why Tenir cannot see it.
pub type Judged = Result<Seen, Blind>;

fn time(millis: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(millis).unwrap_or_default())
}

fn at(time: &Timestamp) -> i64 {
    time.as_jiff().as_millisecond()
}

/// What the callers of a model got in the hour before `to`, or before now, and
/// what that says of its promises. An hour that is over can be asked for as
/// long as Prometheus keeps it, so a verdict need not be written down.
pub async fn judge(prometheus: &Prometheus, asked: &Asked, to: Option<Timestamp>) -> Judged {
    let look = async {
        let to = match to {
            Some(to) => to,
            None => prometheus.now().await?,
        };
        let versions: Vec<&str> = asked.versions.iter().map(|v| v.name.as_str()).collect();
        // A little more than the hour: how high each counter was as it began.
        let back = WINDOW + Duration::from_millis(BLIND_AFTER.unsigned_abs());
        let routers = queries::of_routers(&asked.namespace, &versions, &asked.names, back);
        let door = queries::of_the_door(&asked.model, back);
        let servers = queries::of_servers(&asked.namespace, &versions, &[queries::LENGTHS], back);
        let answers = Answers {
            routers: prometheus.ask(&routers, &to).await?,
            door: prometheus.ask(&door, &to).await?,
            servers: prometheus.ask(&servers, &to).await?,
        };
        read(asked, answers, &to)
    };
    prometheus.in_time(WITHIN, look).await
}

/// The answers to the three questions of a judgment.
#[derive(Debug, Default)]
struct Answers {
    routers: Vec<Series>,
    door: Vec<Series>,
    servers: Vec<Series>,
}

/// What the answers say of the hour before `to`.
fn read(asked: &Asked, answers: Answers, to: &Timestamp) -> Judged {
    let end = at(to);
    let start = end - i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
    let routers = pages(answers.routers)?;
    let door = pages(answers.door)?;
    let door: Vec<&Page> = door.iter().map(|(_, page)| page).collect();
    let servers = pages(answers.servers)?;
    let of = |all: &'_ [(String, Page)], version: &str| -> Vec<usize> {
        (0..all.len()).filter(|i| all[*i].0 == version).collect()
    };
    let from = |version: &Serves| version.since.as_ref().map_or(start, |s| at(s).max(start));

    let door_reads = reads(&door);
    let mut hole: Option<Hole> = None;
    for version in &asked.versions {
        let of_it: Vec<&Page> = of(&routers, &version.name)
            .into_iter()
            .map(|i| &routers[i].1)
            .collect();
        let missing = seen(&version.name, &of_it, &door_reads, from(version), end)?;
        if missing.as_ref().map(|h| at(&h.to)) > hole.as_ref().map(|h| at(&h.to)) {
            hole = missing;
        }
    }

    // The three were not read at one moment. What the door and the servers
    // count bounds what a router counted, so the routers' numbers end where
    // the others' do, or before, and begin where they do, or after.
    let door_until = read_until(&door, end);
    let mut single = Some(0);
    let mut until = door_until.unwrap_or(end);
    for version in &asked.versions {
        let of_it: Vec<&Page> = of(&servers, &version.name)
            .into_iter()
            .map(|i| &servers[i].1)
            .collect();
        let read = read_until(&of_it, end);
        until = until.min(read.unwrap_or(end));
        let answers = read.and_then(|_| of_one_token(&of_it, end));
        single = single.zip(answers).map(|(all, more)| all + more);
    }

    let mut counted: BTreeMap<i32, Counted> = BTreeMap::new();
    for version in &asked.versions {
        for i in of(&routers, &version.name) {
            count(&routers[i].1, from(version), until, &mut counted)?;
        }
    }
    let any = counted
        .values()
        .any(|c| c.begun + c.refused + c.not_streamed + c.first.all() > 0);
    let answered =
        |named_only: bool, from: i64| door_until.map(|_| answered(&door, named_only, from, end));
    let latest = asked.versions.iter().map(from).max().unwrap_or(start);
    if let Some(named) = answered(true, latest)
        && !any
        && named.well >= ENOUGH
    {
        return Err(Blind {
            since: Some(time(latest)),
            why: Why::NotCounted(named.well),
        });
    }
    // All that the door had for a class of the model, and a little before.
    let named = answered(true, i64::MIN);
    let elsewhere = Elsewhere {
        single,
        callers: named.map(|named| named.callers),
        failed: named.map(|named| named.failed),
    };
    let none = Counted::default();
    let classes = asked.classes.iter().map(|(class, promise, priority)| {
        let counted = counted.get(priority).unwrap_or(&none);
        let (gets, verdict) = verdict::judged(promise.as_ref(), counted, elsewhere, hole.clone());
        OfClass {
            class: class.clone(),
            gets,
            verdict,
        }
    });
    Ok(Seen {
        from: time(start),
        to: to.clone(),
        classes: classes.collect(),
        hole: hole.clone(),
        door: answered(false, start),
    })
}

/// An edge of a histogram in millionths of a second. Prometheus 3 writes the
/// one of a second as `1.0`, and Prometheus 2 as `1`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn edge(le: &str) -> Option<u64> {
    let edge: f64 = le.parse().ok()?;
    if edge == f64::INFINITY {
        return Some(NO_END);
    }
    (edge.is_finite() && edge >= 0.0).then(|| (edge * 1e6).round() as u64)
}

/// Adds what the router of `page` counted of each class, by its priority.
fn count(page: &Page, from: i64, to: i64, into: &mut BTreeMap<i32, Counted>) -> Result<(), Why> {
    let no_sense = |what: &str, series: &Series| {
        Why::NoSense(format!("{what} in `{}` of a router", series.name()))
    };
    let mut here: BTreeMap<i32, Counted> = BTreeMap::new();
    for (series, rose) in page.series.iter().zip(page.rises(from, to)) {
        let priority = series.label("priority").parse();
        let class = here
            .entry(priority.map_err(|_| no_sense("a priority that is no number", series))?)
            .or_default();
        let le =
            || edge(series.label("le")).ok_or_else(|| no_sense("an edge that is no time", series));
        let streamed = series.label("streaming") == "true";
        match series.name() {
            queries::FIRST if streamed => *class.first.0.entry(le()?).or_default() += rose,
            queries::FIRST if le()? == NO_END => class.not_streamed += rose,
            queries::EACH => *class.each.0.entry(le()?).or_default() += rose,
            queries::BEGUN => class.begun += rose,
            queries::REFUSED if is_ours(series.label("error_code")) => class.refused += rose,
            _ => {}
        }
    }
    for (priority, class) in here {
        let fits = class.first.makes_sense()
            && class.each.makes_sense()
            && class.each.all() <= class.first.all();
        if !fits {
            return Err(Why::NoSense(format!(
                "counts of a router that do not fit each other, for the class of priority {priority}"
            )));
        }
        let all = into.entry(priority).or_default();
        all.first.add(&class.first);
        all.each.add(&class.each);
        all.not_streamed += class.not_streamed;
        all.begun += class.begun;
        all.refused += class.refused;
    }
    Ok(())
}

/// Whether a router's error is one of the model's side: it had no pod or no
/// room for the call. Of the others, one is about what the caller sent, and one
/// is a server's, whose answer is counted as any other.
fn is_ours(code: &str) -> bool {
    matches!(
        code,
        "ServiceUnavailable" | "ResourceExhausted" | "Internal" | "Unknown"
    )
}

/// The answers of one token or none that the servers of a version counted, or
/// nothing when one of them has no such count.
fn of_one_token(servers: &[&Page], to: i64) -> Option<u64> {
    let of_page = |page: &&Page| {
        let mut all = None;
        for (series, rose) in page.series.iter().zip(page.rises(i64::MIN, to)) {
            // The edge is a number of tokens here.
            if series.name() == queries::LENGTHS && edge(series.label("le")) == Some(1_000_000) {
                *all.get_or_insert(0) += rose;
            }
        }
        all
    };
    servers.iter().map(of_page).sum()
}

/// What the door answered after `from`: to all callers, or only to those that
/// named a class of the model.
fn answered(door: &[&Page], named_only: bool, from: i64, to: i64) -> Answered {
    let mut all = Answered::default();
    for page in door {
        for (series, rose) in page.series.iter().zip(page.rises(from, to)) {
            if named_only && !series.label("envoy_route").ends_with("/named") {
                continue;
            }
            match series.label("envoy_response_code_class") {
                "2" => all.well += rose,
                "4" => all.callers += rose,
                "5" => all.failed += rose,
                _ => {}
            }
        }
    }
    all
}
