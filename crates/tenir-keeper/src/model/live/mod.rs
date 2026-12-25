// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a model's callers get, class by class, from the last hour's numbers
//! in Prometheus, and whether that is what the model promises.
//!
//! [`Asked`] says of a model what to ask, [`judge`] asks it (`queries`) of
//! the [`Prometheus`] that the charter names or of Tenir's own, counts
//! (`counted`) and judges ([`mod@verdict`]). [`Watch`] does so beside the
//! keeper's ticks, so that none waits for an answer. [`servers`] reads what the
//! servers of one version say of themselves over any stretch of time.
//!
//! When Tenir cannot see, that is an answer of its own, [`Blind`], and never a
//! verdict or too little traffic.
//!
//! "Kept" and "missed" are said only when nothing that Tenir did not see could
//! turn them. What bounds a class's failures comes from the door and the
//! servers, so a pod of theirs that was not read leaves its bound open
//! ([`Elsewhere`]). An answer that broke off, or that its caller left, has no
//! time: when those could turn "kept", it says how many there are
//! ([`Verdict::BrokeOff`]). A call that nobody read is counted at the door
//! ([`verdict::Unread`]).
//!
//! What the door refuses before it asks a router is in no class's numbers. How
//! many calls that were is said for the whole door ([`Seen::door_itself`]).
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

use counted::{Page, all_the_while, all_there, pages, read_until, reads, seen};
pub use prometheus::Prometheus;
use prometheus::Series;
pub use verdict::{Against, Between, Gets, Span, Target, Took, Verdict};
use verdict::{Counted, Elsewhere, NO_END, Unread};
pub use watch::Watch;

/// The time that a class is judged over.
pub const WINDOW: Duration = Duration::from_secs(3_600);
/// The fewest calls of a class that say anything of it.
pub const ENOUGH: u64 = 100;
/// How long Prometheus may have read nothing of a pod before Tenir says that
/// it cannot see it, in thousandths of a second. It is as long as Prometheus
/// itself takes a value for the present one.
const BLIND_AFTER: i64 = 300_000;
/// How many calls two numbers of one router's page may be apart.
///
/// The router writes a page family by family while calls go on. One that ends
/// in between has its time for each token on it and not yet the one to its
/// first token. A page takes some milliseconds: ten calls that end in them are
/// a thousand a second, more than one router brings. What is further apart is
/// no page of a router. The calls that are apart count against "kept".
const APART: u64 = 10;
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
    /// The rest of what the routers count is there and this is not.
    #[error("Prometheus does not keep `{0}`, and without it no class can be judged")]
    NotKept(&'static str),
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

/// A time in which Prometheus did not read all that a version's routers
/// counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    team: String,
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
            team: model.team.to_string(),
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

/// What callers read from the door and no server said: the door's own refusals,
/// such as when it cannot check tokens or is short of memory, and those by
/// which a router refused a call ([`Counted::refused`]). It is of the whole
/// door, all models together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfDoor {
    /// Refused for what the caller sent, such as no valid token, or for lack
    /// of room, HTTP 429: 4xx.
    pub callers: u64,
    /// Refused through no fault of the caller's, 5xx.
    pub failed: u64,
}

/// What the callers of a model got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The time that the numbers are of. A version that serves for less has
    /// its own from then on.
    pub from: Timestamp,
    pub to: Timestamp,
    /// The last part of it in which Prometheus did not read all that a
    /// version's routers counted.
    pub hole: Option<Hole>,
    /// In the order of the model's classes.
    pub classes: Vec<OfClass>,
    /// For the model as a whole. Nothing when Prometheus did not read every
    /// pod of the door.
    pub door: Option<Answered>,
    /// For the door as a whole. Nothing then either, or when Prometheus does
    /// not keep the number.
    pub door_itself: Option<OfDoor>,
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
        let whole_door = queries::of_the_whole_door(&asked.team, &versions, back);
        let servers = queries::of_servers(&asked.namespace, &versions, &[queries::LENGTHS], back);
        let answers = Answers {
            routers: prometheus.ask(&routers, &to).await?,
            door: prometheus.ask(&door, &to).await?,
            whole_door: prometheus.ask(&whole_door, &to).await?,
            servers: prometheus.ask(&servers, &to).await?,
        };
        read(asked, answers, &to)
    };
    prometheus.in_time(WITHIN, look).await
}

/// The answers to the four questions of a judgment.
#[derive(Debug, Default)]
struct Answers {
    routers: Vec<Series>,
    door: Vec<Series>,
    whole_door: Vec<Series>,
    servers: Vec<Series>,
}

fn pods_of<'a>(all: &'a [(String, Page)], version: &str) -> Vec<&'a Page> {
    all.iter()
        .filter(|(of, _)| of == version)
        .map(|(_, page)| page)
        .collect()
}

fn later(a: Option<Hole>, b: Option<Hole>) -> Option<Hole> {
    a.into_iter().chain(b).max_by_key(|hole| at(&hole.to))
}

/// What the answers say of the hour before `to`.
fn read(asked: &Asked, answers: Answers, to: &Timestamp) -> Judged {
    let end = at(to);
    let start = end - i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
    let routers = pages(answers.routers)?;
    let door = pages(answers.door)?;
    let door: Vec<&Page> = door.iter().map(|(_, page)| page).collect();
    let whole_door = pages(answers.whole_door)?;
    let whole_door: Vec<&Page> = whole_door.iter().map(|(_, page)| page).collect();
    let servers = pages(answers.servers)?;
    let from = |version: &Serves| version.since.as_ref().map_or(start, |s| at(s).max(start));

    let door_reads = reads(&door);
    let mut hole: Option<Hole> = None;
    // The last time in which something was counted that nobody read.
    let mut lost: Option<Hole> = None;
    // Where the routers' numbers begin.
    let mut begin = end;
    for version in &asked.versions {
        let of_it = pods_of(&routers, &version.name);
        let from = from(version);
        for gap in seen(&version.name, &of_it, &door_reads, from, end)? {
            hole = later(hole, Some(gap));
            // Nobody read this version before that, so nobody knows what came
            // and went then.
            lost = later(lost, Some(gap).filter(|gap| at(&gap.from) <= from));
        }
        begin = begin.min(from);
        for page in of_it {
            let unread = page.unread(from, end).map(|(from, to)| Hole {
                from: time(from),
                to: time(to),
            });
            lost = later(lost, unread);
            begin = begin.min(page.begins(from).unwrap_or(end));
        }
    }
    hole = later(hole, lost);

    // The four were not read at one moment. What the door and the servers
    // count bounds what a router counted, so the routers' numbers end where
    // the others' do, or before, and begin where they do, or after.
    let mut until = read_until(&door, end).unwrap_or(end);
    until = until.min(read_until(&whole_door, end).unwrap_or(end));
    for version in &asked.versions {
        let of_it = pods_of(&servers, &version.name);
        until = until.min(read_until(&of_it, end).unwrap_or(end));
    }

    // Without it the rest would make no sense.
    if has(&routers, queries::EACH) && !has(&routers, queries::FIRST) {
        return Err(Why::NotKept(queries::FIRST).into());
    }
    let mut counted: BTreeMap<i32, Counted> = BTreeMap::new();
    for version in &asked.versions {
        for page in pods_of(&routers, &version.name) {
            count(page, from(version), until, end, &mut counted)?;
        }
    }
    let latest = asked.versions.iter().map(from).max().unwrap_or(start);
    let named = answered(&door, true, |page| page.rises(latest, end));
    let well = named.well;

    // How many of all the ended calls of the model's classes the door and the
    // servers know. A pod of theirs that Prometheus does not even look for shows
    // by the calls that are missing there.
    let of_classes = || {
        let of_it = asked.classes.iter();
        of_it.filter_map(|(_, _, priority)| counted.get(priority))
    };
    let ended: u64 = of_classes().map(|c| c.first.all() + c.not_streamed).sum();
    let the_door = all_there(&whole_door, begin, end) && all_there(&door, begin, end);
    let named = the_door
        .then(|| answered(&door, true, |page| page.at_most(begin, end)))
        .filter(|named| named.all() >= ended);
    let mut lengths = Some(Lengths::default());
    for version in &asked.versions {
        let of_it = pods_of(&servers, &version.name);
        let of_it = all_there(&of_it, begin, end)
            .then(|| lengths_of(&of_it, begin, end))
            .flatten();
        lengths = lengths.zip(of_it).map(|(all, more)| Lengths {
            single: all.single + more.single,
            all: all.all + more.all,
        });
    }
    // Those that a server refused or failed at have no length.
    let without = named.map_or(0, |named| named.callers + named.failed);
    let single = lengths
        .filter(|lengths| lengths.all + without >= ended)
        .map(|lengths| lengths.single);
    all_kept(&routers, &counted, well, single, latest)?;
    let elsewhere = Elsewhere {
        single,
        callers: named.map(|named| named.callers),
        failed: named.map(|named| named.failed),
        cut: the_door.then(|| sum(&whole_door, queries::CUT, |page| page.at_most(begin, end))),
    };

    // The calls that nobody read: of those that a pod answered, what the door
    // has more than the routers began, and of the others, what callers read
    // from the door that no server said and no router counted. The door has to
    // have been read all the while for that, unless the same routers were there
    // before the hole and after it: then so was the door, and both count on.
    let begun: u64 = of_classes().map(|c| c.begun).sum();
    let refused: u64 = of_classes().map(|c| c.refused).sum();
    let unread = hole.map(|hole| {
        let of_door = || {
            let read = lost.is_none() || all_the_while(&door, begin, end);
            let named = named.filter(|_| read)?;
            let itself = of_itself(&whole_door, |page| page.at_most(begin, end))?;
            Some(
                named.all().saturating_sub(begun)
                    + (itself.callers + itself.failed).saturating_sub(refused),
            )
        };
        Unread {
            hole,
            calls: of_door(),
        }
    });

    let none = Counted::default();
    let classes = asked.classes.iter().map(|(class, promise, priority)| {
        let counted = counted.get(priority).unwrap_or(&none);
        let (gets, verdict) = verdict::judged(promise.as_ref(), counted, elsewhere, unread);
        OfClass {
            class: class.clone(),
            gets,
            verdict,
        }
    });
    let of_hour = |page: &Page| page.rises(start, end);
    Ok(Seen {
        from: time(start),
        to: *to,
        classes: classes.collect(),
        hole,
        door: all_there(&door, start, end).then(|| answered(&door, false, of_hour)),
        door_itself: all_there(&whole_door, start, end)
            .then(|| of_itself(&whole_door, of_hour))
            .flatten(),
    })
}

fn has(routers: &[(String, Page)], name: &str) -> bool {
    let mut series = routers.iter().flat_map(|(_, page)| &page.series);
    series.any(|series| series.name() == name)
}

/// Whether Prometheus keeps all of a router's numbers that a judgment needs.
/// One of the cluster may drop some, and what is not there would read as
/// nothing that happened. `well` is how many calls of the model's classes the
/// door says were answered with 2xx, after `since`. `single` is how many can have
/// had one token, and so no time for each.
fn all_kept(
    routers: &[(String, Page)],
    counted: &BTreeMap<i32, Counted>,
    well: u64,
    single: Option<u64>,
    since: i64,
) -> Result<(), Blind> {
    let sum = |of: fn(&Counted) -> u64| counted.values().map(of).sum::<u64>();
    let begun = sum(|c| c.begun);
    let streamed = sum(|c| c.first.all());
    let ended = streamed + sum(|c| c.not_streamed);
    let has = |name| has(routers, name);
    let missing = if begun + ended + sum(|c| c.refused) == 0 && well >= ENOUGH {
        Some(Why::NotCounted(well))
    } else if ended > 0 && !has(queries::BEGUN) {
        Some(Why::NotKept(queries::BEGUN))
    } else if begun >= ENOUGH && !has(queries::IN_FLIGHT) {
        Some(Why::NotKept(queries::IN_FLIGHT))
    } else if begun >= ENOUGH && well >= ENOUGH && !has(queries::FIRST) {
        Some(Why::NotKept(queries::FIRST))
    } else if streamed > single.unwrap_or(0) && well >= ENOUGH && !has(queries::EACH) {
        Some(Why::NotKept(queries::EACH))
    } else {
        None
    };
    missing.map_or(Ok(()), |why| {
        Err(Blind {
            since: Some(time(since)),
            why,
        })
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

/// Adds what the router of `page` counted of each class after `from` and until
/// `to`, by its priority. A router that is gone at `end` has no call left.
fn count(
    page: &Page,
    from: i64,
    to: i64,
    end: i64,
    into: &mut BTreeMap<i32, Counted>,
) -> Result<(), Why> {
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
            queries::IN_FLIGHT => class.unended -= page.change(series, from, to, end),
            queries::REFUSED if is_ours(series.label("error_code")) => class.refused += rose,
            _ => {}
        }
    }
    for (priority, class) in here {
        let fits = class.first.makes_sense()
            && class.each.makes_sense()
            && class.each.all() <= class.first.all() + APART;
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
        // What began, and has neither ended nor is still there.
        let over = signed(class.first.all() + class.not_streamed);
        all.unended += class.unended + signed(class.begun) - over;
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

fn signed(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// How many answers the servers of a version gave.
#[derive(Debug, Clone, Copy, Default)]
struct Lengths {
    /// Those of one token or none.
    single: u64,
    all: u64,
}

/// The most answers that `servers` can have given after `from`, or nothing when
/// one of them has no such count.
fn lengths_of(servers: &[&Page], from: i64, to: i64) -> Option<Lengths> {
    let mut all = Lengths::default();
    for page in servers {
        let mut single = None;
        for (series, rose) in page.series.iter().zip(page.at_most(from, to)) {
            if series.name() != queries::LENGTHS {
                continue;
            }
            // The edge is a number of tokens here.
            match edge(series.label("le")) {
                Some(1_000_000) => *single.get_or_insert(0) += rose,
                Some(NO_END) => all.all += rose,
                _ => {}
            }
        }
        all.single += single?;
    }
    Some(all)
}

impl Answered {
    fn all(&self) -> u64 {
        self.well + self.callers + self.failed
    }
}

/// What the door answered to all callers, or only to those that named a class
/// of the model, when each series of a page rose by what `risen` says.
fn answered(door: &[&Page], named_only: bool, risen: impl Fn(&Page) -> Vec<u64>) -> Answered {
    by_status(door, risen, |series| {
        series.name() == queries::ANSWERS
            && (!named_only || series.label("envoy_route").ends_with("/named"))
    })
}

fn by_status(
    door: &[&Page],
    risen: impl Fn(&Page) -> Vec<u64>,
    is: impl Fn(&Series) -> bool,
) -> Answered {
    let mut all = Answered::default();
    for page in door {
        for (series, rose) in page.series.iter().zip(risen(page)) {
            if !is(series) {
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

/// What callers read from the door and no server said: all its answers without
/// those that a route counts. Nothing when Prometheus does not keep the former.
fn of_itself(door: &[&Page], risen: impl Fn(&Page) -> Vec<u64>) -> Option<OfDoor> {
    let is_all = |series: &Series| series.name() == queries::ALL_ANSWERS;
    let all = by_status(door, &risen, is_all);
    let of_routes = answered(door, false, &risen);
    let kept = door.iter().flat_map(|page| &page.series).any(is_all);
    // A door that nobody called yet has neither.
    (kept || of_routes.all() == 0).then(|| OfDoor {
        callers: all.callers.saturating_sub(of_routes.callers),
        failed: all.failed.saturating_sub(of_routes.failed),
    })
}

/// How much the series called `name` rose by on all of `pages`.
fn sum(pages: &[&Page], name: &str, risen: impl Fn(&Page) -> Vec<u64>) -> u64 {
    let of_page = |page: &&Page| -> u64 {
        let all = page.series.iter().zip(risen(page));
        let of_it = all.filter(|(series, _)| series.name() == name);
        of_it.map(|(_, rose)| rose).sum()
    };
    pages.iter().map(of_page).sum()
}
