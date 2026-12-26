// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a model's callers get, class by class, from the last hour's numbers
//! in Prometheus, and whether that is what the model promises.
//!
//! [`Asked`] says of a model what to ask, [`judge`] asks it (`queries`) of
//! the [`Prometheus`] that the charter names or of Tenir's own, counts
//! (`counted`) and judges ([`mod@verdict`]). [`Watch`] does so beside the
//! keeper's ticks, so that none waits for an answer.
//!
//! When Tenir cannot see, that is an answer of its own, [`Blind`], and never a
//! verdict or too little traffic.
//!
//! "Kept" and "missed" are said only when nothing that Tenir did not see could
//! turn them. How many of a class's calls failed comes from the door and the
//! servers ([`verdict::Most`]). A pod of theirs that was not read for a while
//! can have counted no more than the calls that the routers saw end meanwhile
//! ([`verdict::Lost`]). A call that no router counted is counted at the door
//! ([`verdict::Unread`]). An answer that broke off, or that its caller left, has
//! no time: when those could turn "kept", it says how many there are
//! ([`Verdict::BrokeOff`], [`Verdict::Left`]).
//!
//! What the door refuses before it asks a router is in no class's numbers. How
//! many calls that were is said for the whole door ([`Seen::door_itself`]).
//!
//! A server that went away makes calls fail and wait, and that is no matter of
//! the promise. Whether one did is read from the same numbers ([`Stood`]), so
//! it is known of an hour for as long as Prometheus has it.

use std::time::Duration;

use tenir_packs::render::{model, model_door};
use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::Slo;
use tenir_record::values::Timestamp;

mod counted;
pub mod day;
#[cfg(test)]
mod days;
pub mod hold;
mod hour;
pub mod lengths;
mod prometheus;
mod queries;
#[cfg(test)]
mod tests;
pub mod verdict;
mod watch;

use counted::{Looks, Page, pages};
use hour::Hour;
pub use prometheus::Prometheus;
use prometheus::Series;
pub use verdict::{Against, Between, Gets, Span, Target, Took, Verdict};
pub use watch::{IN_A_ROW, Looked, Trouble, Watch};

/// The time that a class is judged over.
pub const WINDOW: Duration = Duration::from_secs(3_600);
/// The fewest calls of a class that say anything of it.
pub const ENOUGH: u64 = 100;
/// By how many percent the lengths of the prompts are other than the file says
/// before Tenir proposes others to the team. So much moves the load at which a
/// version no longer keeps its promise.
pub const OFF_BY: u32 = 30;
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
    NoAnswer {
        address: String,
        why: String,
        /// What the keeper's log has of it besides, which no person has to
        /// read: the words of a library. Often nothing.
        detail: String,
    },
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

impl Why {
    /// The same for the keeper's log.
    pub fn in_full(&self) -> String {
        match self {
            Self::NoAnswer { detail, .. } if !detail.is_empty() => format!("{self} ({detail})"),
            _ => self.to_string(),
        }
    }

    /// Whether Prometheus answers, and what it has tells nothing: to ask again
    /// for the same time changes that no more.
    fn is_of_the_numbers(&self) -> bool {
        matches!(
            self,
            Self::NoRouter(_)
                | Self::RouterFails(_)
                | Self::NotCounted(_)
                | Self::NotKept(_)
                | Self::NoSense(_)
        )
    }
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

/// The pods whose numbers a judgment reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pods {
    Routers,
    Door,
    Servers,
}

/// A time in which some pod counted what Prometheus never read. It begins with
/// the last read of a pod that is gone, or whose process started again, and
/// ends when that was over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hole {
    pub of: Pods,
    pub from: Timestamp,
    pub to: Timestamp,
}

impl Hole {
    fn new(of: Pods, (from, to): (i64, i64)) -> Self {
        Self {
            of,
            from: time(from),
            to: time(to),
        }
    }
}

/// A version that answers callers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Serves {
    /// Its name on the cluster.
    name: String,
    since: Option<Timestamp>,
    /// How many servers it has, at least where their number follows its callers.
    copies: usize,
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
                copies: usize::try_from(model.least_copies(version)).unwrap_or(usize::MAX),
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

impl Asked {
    /// The classes with a promise.
    fn promised(&self) -> impl Iterator<Item = &Name> {
        let promised = self.classes.iter().filter(|(_, slo, _)| slo.is_some());
        promised.map(|(name, ..)| name)
    }

    /// Since when a version of it answers callers, or `start` when that is
    /// later.
    fn open_from(&self, start: i64) -> i64 {
        let versions = self.versions.iter();
        let since = versions.map(|v| v.since.as_ref().map_or(start, at));
        since.min().map_or(start, |since| since.max(start))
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

impl Answered {
    fn all(&self) -> u64 {
        self.well + self.callers + self.failed
    }
}

/// What callers read from the door and no server said: the door's own refusals,
/// such as when it cannot check tokens or is short of memory, and those by
/// which a router refused a call ([`verdict::Counted::refused`]). It is of the whole
/// door, all models together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfDoor {
    /// Refused for what the caller sent, such as no valid token, or for lack
    /// of room, HTTP 429: 4xx.
    pub callers: u64,
    /// Refused through no fault of the caller's, 5xx.
    pub failed: u64,
}

/// Whether the servers and the router of a model were the same ones all of a
/// time, by what Prometheus read of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stood {
    Yes,
    /// The process of one started again, or its pod went or came.
    No,
    /// One was not read, or too few were seen, so nobody knows.
    Unknown,
}

/// What the callers of a model got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The time that the numbers are of. It begins no earlier than the model
    /// was open, and a version that serves for less has its own from then on.
    pub from: Timestamp,
    pub to: Timestamp,
    /// The last part of it in which a router of a version was not read.
    pub hole: Option<Hole>,
    pub stood: Stood,
    /// A copy was added or taken, as where they follow the callers. None was lost.
    pub moved: bool,
    /// In the order of the model's classes.
    pub classes: Vec<OfClass>,
    /// For the model as a whole. Nothing when Prometheus did not read every
    /// pod of the door.
    pub door: Option<Answered>,
    /// For the door as a whole. Nothing then either, or when Prometheus does
    /// not keep the number.
    pub door_itself: Option<OfDoor>,
}

impl Seen {
    /// What the callers of `class` got.
    pub fn of(&self, class: &Name) -> Option<&OfClass> {
        self.classes.iter().find(|of| of.class == *class)
    }

    /// Whether the promise of `class` was kept, or nothing when this hour does
    /// not tell. A miss counts only when the servers and the router surely
    /// stood: else they can be why.
    pub fn says(&self, class: &Name) -> Option<bool> {
        let kept = self.of(class)?.verdict.as_ref()?.says()?;
        (kept || self.stood == Stood::Yes).then_some(kept)
    }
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
        let door = queries::of_the_door(&asked.team, &versions, back);
        let ended = [queries::LENGTHS, queries::FAILED];
        let servers = queries::of_servers(&asked.namespace, &versions, &ended, back);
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
    let from = |version: &str| {
        let of_it = asked.versions.iter().find(|of| of.name == version);
        let since = of_it.and_then(|of| of.since.as_ref());
        since.map_or(start, |since| at(since).max(start))
    };
    let mut routers = pages(answers.routers)?;
    let mut door = pages(answers.door)?;
    let mut servers = pages(answers.servers)?;
    let all = [&routers, &door, &servers].into_iter().flatten();
    let looks = Looks::of(all.map(|(_, page)| page));
    for (version, page) in [&mut routers, &mut door, &mut servers]
        .into_iter()
        .flatten()
    {
        page.born = looks.came_after(page, from(version));
    }
    let all = [&routers, &door, &servers].into_iter().flatten();
    let until = until(all.map(|(_, page)| page), &looks, end);
    let mut holes = Vec::new();
    for version in &asked.versions {
        let of_it = routers.iter().filter(|(of, _)| *of == version.name);
        let of_it: Vec<&Page> = of_it.map(|(_, page)| page).collect();
        holes.extend(seen(
            &version.name,
            &of_it,
            &looks,
            from(&version.name),
            (until, end),
        )?);
    }
    let (stood, moved) = stood(asked, &routers, &servers, &looks, from, end);
    let hour = Hour {
        model: &asked.model,
        classes: &asked.classes,
        routers: (routers.iter().map(|(version, page)| (page, from(version)))).collect(),
        door: door.iter().map(|(_, page)| page).collect(),
        servers: servers.iter().map(|(_, page)| page).collect(),
        looks: &looks,
        holes,
        start,
        end,
        until,
    };
    Ok(Seen {
        from: time(asked.open_from(start)),
        to: *to,
        stood,
        moved,
        hole: hour.holes.iter().max_by_key(|hole| at(&hole.to)).copied(),
        classes: hour.classes()?,
        door: hour.door(),
        door_itself: hour.door_itself(),
    })
}

/// How long before the pod of a server is gone another one comes that takes its
/// place: that one is made at once, and the other has as long to end its answers
/// ([`model_door::STOP_MOST_SECONDS`]).
const REPLACED_BEFORE: i64 = 600_000;
/// How long after it, where that one waits for the GPUs or the files.
const REPLACED_AFTER: i64 = 300_000;

/// Whether all servers and routers stood from when each version counts to
/// `end`, and whether a copy of a server came or went meanwhile.
fn stood(
    asked: &Asked,
    routers: &[(String, Page)],
    servers: &[(String, Page)],
    looks: &Looks,
    from: impl Fn(&str) -> i64,
    end: i64,
) -> (Stood, bool) {
    fn of<'a>(pods: &'a [(String, Page)], version: &str) -> Vec<&'a Page> {
        let of_it = pods.iter().filter(|(of, _)| of == version);
        of_it.map(|(_, page)| page).collect()
    }
    let (mut all, mut moved) = (Stood::Yes, false);
    for version in &asked.versions {
        let from = from(&version.name);
        let of_it = of(routers, &version.name).into_iter();
        let of_it: Vec<Stood> = of_it.filter_map(|p| p.stood(from, end, looks)).collect();
        let router = if of_it.contains(&Stood::No) {
            Stood::No
        } else if of_it.contains(&Stood::Unknown) || of_it.is_empty() {
            Stood::Unknown
        } else {
            Stood::Yes
        };
        let of_it = of(servers, &version.name);
        let (copies, came_or_went) = copies_stood(&of_it, version.copies, looks, (from, end));
        moved |= came_or_went;
        for stood in [router, copies] {
            match stood {
                Stood::No => return (Stood::No, moved),
                Stood::Unknown => all = Stood::Unknown,
                Stood::Yes => {}
            }
        }
    }
    (all, moved)
}

/// Whether the servers of a version, which has `copies` at least, stood between
/// `from` and `to`, and whether one came or went.
///
/// One that comes and takes no other's place was added, as while the callers
/// move or follow. One that goes was taken, where no other comes for it and as
/// many are left as there are to be. Neither is one that was lost.
fn copies_stood(
    pages: &[&Page],
    copies: usize,
    looks: &Looks,
    (from, to): (i64, i64),
) -> (Stood, bool) {
    let gone = |page: &Page| looks.gone_by(page);
    let there = pages
        .iter()
        .filter(|page| gone(page).is_none_or(|by| by > from));
    let there: Vec<&Page> = there.copied().collect();
    let came = there.iter().filter(|page| page.born);
    let came: Vec<i64> = came
        .filter_map(|page| page.up.first().map(|up| up.at))
        .collect();
    let went: Vec<i64> = there.iter().filter_map(|page| gone(page)).collect();
    let moved = !came.is_empty() || !went.is_empty();
    let for_another = |came: &i64| {
        let by = |went: &i64| went - came <= REPLACED_BEFORE && came - went <= REPLACED_AFTER;
        went.iter().any(by)
    };
    let left = there.len() - went.len();
    if there.iter().any(|page| page.restarted(from, to))
        || came.iter().any(for_another)
        || (!went.is_empty() && left < copies)
    {
        return (Stood::No, false);
    }
    let was_read = |page: &&&Page| {
        let since = if page.born {
            page.reads.first().map_or(from, |read| *read)
        } else {
            from
        };
        page.was_read(since, to, looks) == Stood::Yes
    };
    let stay = there.iter().filter(|page| gone(page).is_none());
    let stood = if left >= copies && stay.clone().all(|page| was_read(&page)) {
        Stood::Yes
    } else {
        Stood::Unknown
    };
    (stood, moved)
}

/// The last moment up to which each of the pods that are still there was read.
/// What the door and the servers count bounds what a router counted, so all
/// numbers end there. A pod that could not be read of late is left out.
fn until<'a>(pages: impl Iterator<Item = &'a Page>, looks: &Looks, end: i64) -> i64 {
    pages
        .filter(|page| looks.gone_by(page).is_none())
        .filter_map(|page| page.reads.last().copied())
        .filter(|last| end - last <= BLIND_AFTER)
        .min()
        .unwrap_or(end)
}

/// Whether Prometheus sees the router of `version` at `to`, and the times since
/// `from` in which it did not read all that one counted.
///
/// A scrape that fails now and then loses nothing, since the next one has all
/// that the pod counted. So Tenir is blind only after [`BLIND_AFTER`] without
/// one.
fn seen(
    version: &str,
    pages: &[&Page],
    looks: &Looks,
    from: i64,
    (until, to): (i64, i64),
) -> Result<Vec<Hole>, Blind> {
    let last = pages.iter().filter_map(|page| page.reads.last()).max();
    let fails = |page: &&&Page| {
        let tried = page.up.last().map(|sample| sample.at);
        tried.is_some_and(|tried| last.is_none_or(|last| tried > *last))
    };
    if last.is_none_or(|last| to - last > BLIND_AFTER) {
        return Err(Blind {
            since: last.map(|last| time(*last)),
            why: if pages.iter().any(|page| fails(&page)) {
                Why::RouterFails(version.to_owned())
            } else {
                Why::NoRouter(version.to_owned())
            },
        });
    }
    let mut holes = Vec::new();
    for page in pages {
        let first = page.up.first().map_or(to, |first| first.at);
        let good = page.reads.last().copied();
        if looks.gone_by(page).is_none() && to - good.unwrap_or(first) > BLIND_AFTER {
            // Another pod of it that is still tried, and has not answered for
            // long.
            return Err(Blind {
                since: Some(time(good.unwrap_or(first))),
                why: Why::RouterFails(version.to_owned()),
            });
        }
        holes.extend(page.lapses(from, until, looks));
        holes.extend(page.stale(from));
        // It was there before, and nobody knows what it counted by then.
        let first = page.reads.first().filter(|first| **first > from);
        holes.extend(first.filter(|_| !page.born).map(|first| (from, *first)));
    }
    Ok(holes
        .into_iter()
        .map(|hole| Hole::new(Pods::Routers, hole))
        .collect())
}
