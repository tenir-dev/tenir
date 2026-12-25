// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Hours of which everything is known. Each is made up call by call: what its
//! caller got, which pods it went through and when. The pods come, go, start
//! again and die as pods do, and write the pages that Prometheus scrapes. The
//! whole reading gets those pages alone, and what it says is held against the
//! calls.

use std::collections::BTreeMap;
use std::fmt;

use super::prometheus::{Sample, Series};
use super::queries::{self, UP};
use super::tests::{MINUTE, NOW, START, VERSION, model, series};
use super::verdict::{Between, Gets, Target, Verdict};
use super::{Answered, Answers, Asked, Hole, OfDoor, Pods, Seen, Why, at, read, time};

/// How often Prometheus looks at a pod.
const EVERY: i64 = 15_000;
/// How long before the hour the calls begin, and the pages do.
const CALLS_FROM: i64 = START - 9 * MINUTE;
const PAGES_FROM: i64 = START - 5 * MINUTE;
const FOREVER: i64 = i64::MAX / 2;

/// The edges of the router's histograms that matter here, in thousandths of a
/// second.
const FIRST_EDGES: [(i64, &str); 5] = [
    (200, "0.2"),
    (800, "0.8"),
    (1_000, "1.0"),
    (2_000, "2.0"),
    (5_000, "5.0"),
];
const EACH_EDGES: [(i64, &str); 5] = [
    (20, "0.02"),
    (40, "0.04"),
    (60, "0.06"),
    (80, "0.08"),
    (100, "0.1"),
];

/// The classes of the model in the tests: their priorities, and the times and
/// the share that they are promised.
const CLASSES: [(&str, Option<(i64, i64, u64)>); 3] = [
    ("100", Some((1_000, 50, 99))),
    ("90", Some((5_000, 80, 95))),
    ("-10", None),
];

/// What a day is like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Day {
    NothingHappens,
    TheDoorIsReplaced,
    ServersScale,
    ARouterIsReplaced,
    CallersLeave,
    OneToken,
    AQuietNight,
    /// Everything can, and most of it does not end well.
    EverythingHappens,
}

use Day::{
    AQuietNight, ARouterIsReplaced, CallersLeave, EverythingHappens, NothingHappens, OneToken,
    ServersScale, TheDoorIsReplaced,
};

/// Xorshift: the same hours every time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, most: i64) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        i64::try_from(self.0 % most.max(1).unsigned_abs()).unwrap()
    }

    fn between(&mut self, least: i64, most: i64) -> i64 {
        least + self.below(most - least + 1)
    }

    /// True so many times in 10,000.
    fn in_10_000(&mut self, times: i64) -> bool {
        self.below(10_000) < times
    }

    fn one_of<T: Copy>(&mut self, all: &[T]) -> Option<T> {
        (!all.is_empty()).then(|| all[usize::try_from(self.below(all.len() as i64)).unwrap()])
    }
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// All of it came, in so many tokens.
    Whole(i64),
    /// 4xx, for what the caller sent.
    Callers,
    /// 5xx.
    Failed,
    /// The server said 200, and broke off with an error after so many tokens.
    FailedLate(i64),
    /// The router had no room for it.
    Refused,
    /// Its caller left.
    Left,
    /// The server died under it.
    Cut,
    /// The router or the door died under it.
    Broken,
}

#[derive(Debug, Clone)]
struct Call {
    class: usize,
    streamed: bool,
    begun: i64,
    /// When the door had its status, if it ever did.
    status: Option<i64>,
    ended: i64,
    /// The time to the first token and for each after it.
    first: i64,
    each: i64,
    end: End,
    door: usize,
    server: usize,
    /// Nothing when the door sent it past the router.
    router: Option<usize>,
    /// Of the version's proof, before it serves.
    proof: bool,
}

#[derive(Debug, Clone)]
struct Pod {
    name: String,
    /// From when until when Prometheus finds it, and its processes run.
    there: (i64, i64),
    runs: Vec<(i64, i64)>,
    /// When it takes calls.
    takes: (i64, i64),
    /// It is over as soon as its last call is, or at once.
    drains: bool,
    /// When Prometheus read it.
    looks: Vec<(i64, bool)>,
}

impl Pod {
    fn new(name: &str, from: i64) -> Self {
        Self {
            name: name.to_owned(),
            there: (from, FOREVER),
            runs: vec![(from, FOREVER)],
            takes: (from, FOREVER),
            drains: true,
            looks: Vec::new(),
        }
    }

    /// It takes no more calls from `at` on.
    fn goes(&mut self, at: i64, drains: bool) {
        self.takes.1 = at;
        self.drains = drains;
        if !drains {
            self.dies(at);
        }
    }

    fn dies(&mut self, at: i64) {
        self.there.1 = at;
        self.runs.last_mut().unwrap().1 = at;
    }

    fn starts_again(&mut self, at: i64, after: i64) {
        self.runs.last_mut().unwrap().1 = at;
        self.runs.push((at + after, FOREVER));
    }

    fn takes(&self, when: i64) -> bool {
        let runs = |(from, to): &(i64, i64)| *from <= when && when < *to;
        self.takes.0 <= when && when < self.takes.1 && self.runs.iter().any(runs)
    }

    /// When the process that runs at `when` dies.
    fn end(&self, when: i64) -> i64 {
        let run = self.runs.iter().find(|(_, to)| when < *to);
        run.map_or(FOREVER, |(_, to)| *to)
    }

    fn last_read(&self, until: i64) -> Option<i64> {
        let good = self.looks.iter().filter(|(at, good)| *good && *at <= until);
        good.map(|(at, _)| *at).next_back()
    }

    /// The times in which it counted something that nobody read: from the last
    /// read of each process that ended until its end.
    fn unread(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        let ended = self.runs.iter().filter(|(_, to)| *to < NOW);
        ended.map(|(from, to)| {
            let last = self.last_read(*to).unwrap_or(self.there.0);
            (last.max((*from).min(last)), *to)
        })
    }
}

struct Hour {
    day: Day,
    since: Option<i64>,
    routers: Vec<Pod>,
    doors: Vec<Pod>,
    servers: Vec<Pod>,
    calls: Vec<Call>,
    /// What the door refused itself.
    refused: Vec<(usize, i64, &'static str)>,
    pauses: Vec<(i64, i64)>,
}

fn whole_name(kind: &str, i: usize) -> String {
    format!("{VERSION}-{kind}-{i}")
}

/// The pods of one hour, and what becomes of them.
fn pods(day: Day, dice: &mut Dice) -> Hour {
    let old = CALLS_FROM - MINUTE;
    let of = |kind: &str, i| Pod::new(&whole_name(kind, i), old);
    let mut hour = Hour {
        day,
        since: None,
        routers: vec![of("router", 0)],
        doors: vec![of("door", 0), of("door", 1)],
        servers: (0..2).map(|i| of("server", i)).collect(),
        calls: Vec::new(),
        refused: Vec::new(),
        pauses: Vec::new(),
    };
    let everything = day == EverythingHappens;
    let mut happens = |usual: Day, times: i64, dice: &mut Dice| {
        day == usual || everything && dice.in_10_000(times)
    };
    let some_time = |dice: &mut Dice| dice.between(START - 4 * MINUTE, NOW - MINUTE);
    if happens(TheDoorIsReplaced, 2_500, dice) {
        let mut when = some_time(dice);
        for i in 0..2 {
            hour.doors[i].goes(when, !everything || dice.below(3) > 0);
            hour.doors
                .push(Pod::new(&whole_name("door", i + 2), when - 4_000));
            when += dice.between(5_000, 90_000);
        }
    }
    if happens(ServersScale, 3_000, dice) {
        for i in 2..2 + dice.between(1, 3) {
            let when = some_time(dice);
            let i = usize::try_from(i).unwrap();
            let mut new = Pod::new(&whole_name("server", i), when);
            // It loads the model for a while, and answers nobody meanwhile.
            let ready = when + dice.between(40_000, 5 * MINUTE);
            new.runs[0].0 = ready;
            new.takes.0 = ready;
            if dice.below(2) == 0 {
                new.goes(ready + dice.between(MINUTE, 40 * MINUTE), true);
            }
            hour.servers.push(new);
        }
        if dice.below(2) == 0 {
            hour.servers[1].goes(some_time(dice), true);
        }
    }
    if happens(ARouterIsReplaced, 2_500, dice) {
        let when = some_time(dice);
        let gently = !everything || dice.below(2) == 0;
        hour.routers[0].goes(when, gently);
        let after = if gently {
            -4_000
        } else {
            dice.between(2_000, 40_000)
        };
        hour.routers
            .push(Pod::new(&whole_name("router", 1), when + after));
    }
    if everything {
        if dice.below(4) == 0 {
            let (when, after) = (some_time(dice), dice.between(20_000, 3 * MINUTE));
            hour.servers[0].starts_again(when, after);
        }
        if dice.below(5) == 0 && hour.routers.len() == 1 {
            let (when, after) = (some_time(dice), dice.between(16_000, 50_000));
            hour.routers[0].starts_again(when, after);
        }
        if dice.below(6) == 0 {
            let when = some_time(dice);
            hour.pauses
                .push((when, when + dice.between(20_000, 12 * MINUTE)));
        }
        if dice.below(6) == 0 {
            hour.since = Some(dice.between(START - 5 * MINUTE, NOW - 5 * MINUTE));
        }
    }
    hour
}

/// How the calls of one class are, in times of 10,000.
struct Kind {
    each_hour: i64,
    slow_first: i64,
    slow_each: i64,
    near: i64,
    one_token: i64,
    not_streamed: i64,
    callers: i64,
    failed: i64,
    failed_late: i64,
    refused: i64,
    left: i64,
    long: i64,
}

fn kind(day: Day, class: usize, dice: &mut Dice) -> Kind {
    // Most hours are good ones, some are near the promise and some are bad.
    let mut some_slow = || match dice.below(10) {
        0..=6 => dice.below(30),
        7 | 8 => dice.below([200, 900, 200][class]),
        _ => dice.below(3_000),
    };
    let (slow_first, slow_each) = (some_slow(), some_slow());
    let mut now_and_then = |in_: i64, most: i64| {
        let there = dice.below(in_) == 0;
        if there { dice.below(most) } else { 0 }
    };
    let everything = day == EverythingHappens;
    let (often, much) = if everything { (2, 4) } else { (4, 1) };
    Kind {
        slow_first,
        slow_each,
        near: now_and_then(4, 60),
        one_token: if day == OneToken {
            now_and_then(1, 10_000)
        } else {
            now_and_then(often, 300)
        },
        not_streamed: now_and_then(4, 3_000),
        callers: now_and_then(2, 100 * much),
        failed: now_and_then(often, 40 * much),
        failed_late: now_and_then(6, 10 * much),
        refused: now_and_then(6, 30 * much),
        left: if day == CallersLeave {
            300
        } else {
            now_and_then(2, 40 * much)
        },
        long: dice.between(5, 400),
        each_hour: match day {
            AQuietNight => dice.between(0, 130),
            _ => [[200, 900, 3_000], [120, 500, 1_500], [0, 100, 600]][class]
                [usize::try_from(dice.below(3)).unwrap()],
        },
    }
}

fn calls(hour: &mut Hour, dice: &mut Dice) {
    for class in 0..CLASSES.len() {
        let kind = kind(hour.day, class, dice);
        let of_all = kind.each_hour * (NOW - CALLS_FROM) / (60 * MINUTE);
        for _ in 0..of_all {
            let begun = dice.between(CALLS_FROM, NOW);
            let proof = hour.since.is_some_and(|since| begun < since);
            if hour
                .since
                .is_some_and(|since| proof && begun > since - 2 * MINUTE)
            {
                continue;
            }
            hour.calls
                .extend(call(hour, class, &kind, begun, dice).map(|call| Call { proof, ..call }));
        }
    }
    for _ in 0..dice.below(60) {
        let when = dice.between(CALLS_FROM, NOW);
        let door = which(&hour.doors, when, dice).unwrap();
        hour.refused
            .push((door, when, dice.one_of(&["4", "4", "5"]).unwrap()));
    }
    // A pod that takes no more calls is there until its last one is over.
    let over = |calls: &[Call], is: &dyn Fn(&Call) -> bool, from: i64| {
        let ends = calls.iter().filter(|call| is(call)).map(|call| call.ended);
        ends.max().unwrap_or(from).max(from) + 2_000
    };
    let going = |pod: &Pod| pod.drains && pod.takes.1 < FOREVER;
    for (i, pod) in hour
        .doors
        .iter_mut()
        .enumerate()
        .filter(|(_, pod)| going(pod))
    {
        pod.dies(over(&hour.calls, &|call| call.door == i, pod.takes.1));
    }
    for (i, pod) in hour
        .servers
        .iter_mut()
        .enumerate()
        .filter(|(_, pod)| going(pod))
    {
        pod.dies(over(&hour.calls, &|call| call.server == i, pod.takes.1));
    }
    for (i, pod) in hour
        .routers
        .iter_mut()
        .enumerate()
        .filter(|(_, pod)| going(pod))
    {
        pod.dies(over(
            &hour.calls,
            &|call| call.router == Some(i),
            pod.takes.1,
        ));
    }
}

fn which(pods: &[Pod], when: i64, dice: &mut Dice) -> Option<usize> {
    let takes: Vec<usize> = (0..pods.len()).filter(|i| pods[*i].takes(when)).collect();
    dice.one_of(&takes)
}

fn call(hour: &Hour, class: usize, kind: &Kind, begun: i64, dice: &mut Dice) -> Option<Call> {
    let promised = CLASSES[class].1.unwrap_or((1_000, 50, 95));
    // Just within the promise or just beyond it, and between the same edges.
    let near = dice.in_10_000(kind.near);
    let first = if dice.in_10_000(kind.slow_first) {
        promised.0 + dice.between(1, 4_000)
    } else {
        dice.between(50, promised.0 * 7 / 10)
    };
    let each = match promised.1 {
        each if near => each + dice.between(-5, 5),
        each if dice.in_10_000(kind.slow_each) => each + dice.between(15, 60),
        _ => dice.between(12, 38),
    };
    let tokens = if dice.in_10_000(kind.one_token) {
        1
    } else {
        dice.between(2, 2 * kind.long)
    };
    let streamed = !dice.in_10_000(kind.not_streamed);
    let door = which(&hour.doors, begun, dice)?;
    let router = which(&hour.routers, begun, dice);
    let mut call = Call {
        class,
        streamed,
        begun,
        status: Some(begun + dice.between(2, first)),
        ended: begun + first + each * (tokens - 1) + 1,
        first,
        each,
        end: End::Whole(tokens),
        door,
        server: usize::MAX,
        router,
        proof: false,
    };
    let at_once = |call: &mut Call, end: End, after: i64| {
        call.first = after;
        call.ended = begun + after;
        call.status = Some(call.ended);
        call.end = end;
    };
    if router.is_some() && dice.in_10_000(kind.refused) {
        at_once(&mut call, End::Refused, 1);
        return Some(call);
    }
    let Some(server) = which(&hour.servers, begun, dice) else {
        // The door has no pod for it.
        at_once(&mut call, End::Failed, 2);
        return Some(call);
    };
    call.server = server;
    if dice.in_10_000(kind.callers) {
        at_once(&mut call, End::Callers, dice.between(3, 40));
    } else if dice.in_10_000(kind.failed) {
        at_once(&mut call, End::Failed, dice.between(3, 900));
    } else if dice.in_10_000(kind.failed_late) && tokens > 1 {
        let after = dice.below(tokens);
        call.ended = begun + first + each * after + 1;
        call.end = End::FailedLate(after);
    } else if dice.in_10_000(kind.left) {
        call.ended = dice.between(begun + 1, call.ended);
        call.end = End::Left;
    }
    // Whoever dies first takes the call with it.
    let of_server = hour.servers[server].end(begun);
    let of_router = router.map_or(FOREVER, |router| hour.routers[router].end(begun));
    let of_door = hour.doors[door].end(begun);
    let dies = of_server.min(of_router).min(of_door);
    if dies < call.ended {
        let had_status = call.status.is_some_and(|status| status < dies);
        call.ended = dies;
        call.first = dies - begun;
        call.end = match dies {
            _ if dies == of_door => End::Broken,
            _ if dies == of_router => End::Broken,
            _ if had_status => End::Cut,
            _ => End::Failed,
        };
        if !had_status {
            call.status =
                (dies == of_server && dies != of_door && dies != of_router).then_some(dies);
        }
    } else if call.status.is_some_and(|status| status > call.ended) {
        call.status = None;
    }
    Some(call)
}

// The pages.

/// What happened on one pod: when, to which series, and by how much.
#[derive(Default)]
struct Book {
    series: BTreeMap<Vec<(&'static str, String)>, usize>,
    entries: Vec<(i64, usize, i64)>,
}

impl Book {
    fn write(&mut self, at: i64, name: &'static str, labels: &[(&'static str, &str)], by: i64) {
        let mut of = vec![("__name__", name.to_owned())];
        of.extend(
            labels
                .iter()
                .map(|(label, value)| (*label, (*value).to_owned())),
        );
        let next = self.series.len();
        let series = *self.series.entry(of).or_insert(next);
        self.entries.push((at, series, by));
    }

    /// Its pages, as Prometheus stored them. A series is there once something
    /// happened to it, or from the first moment when `whole` says so.
    fn pages(mut self, pod: &Pod, version: bool, whole: bool) -> Vec<Series> {
        self.entries.sort_by_key(|(at, _, _)| *at);
        let mut samples = vec![Vec::new(); self.series.len()];
        let mut count: Vec<Option<i64>> = vec![whole.then_some(0); self.series.len()];
        let mut entries = self.entries.into_iter().peekable();
        let mut run = 0;
        for (look, _) in pod.looks.iter().filter(|(_, good)| *good) {
            while pod.runs[run].1 <= *look {
                run += 1;
                count.fill(whole.then_some(0));
            }
            while let Some((at, series, by)) = entries.next_if(|(at, _, _)| at <= look) {
                // What it did as it died, nobody can read.
                if at >= pod.runs[run].0 {
                    *count[series].get_or_insert(0) += by;
                }
            }
            for (samples, count) in samples.iter_mut().zip(&count) {
                #[allow(clippy::cast_precision_loss)]
                samples.extend(count.map(|count| (*look, count as f64)));
            }
        }
        let up = pod
            .looks
            .iter()
            .map(|(at, good)| (*at, f64::from(u8::from(*good))));
        let mut all = vec![(vec![("__name__", UP.to_owned())], up.collect())];
        for (labels, i) in self.series {
            all.push((labels, std::mem::take(&mut samples[i])));
        }
        all.into_iter()
            .filter(|(_, samples): &(_, Vec<_>)| !samples.is_empty())
            .map(|(labels, samples)| {
                let mut of: Vec<(&str, &str)> =
                    labels.iter().map(|(k, v)| (*k, v.as_str())).collect();
                of.push(("pod", &pod.name));
                if version {
                    of.push(("version", VERSION));
                }
                series(&of, samples)
            })
            .collect()
    }
}

/// When Prometheus looked at each pod, and whether it answered.
fn looks(hour: &mut Hour, dice: &mut Dice) {
    let pauses = hour.pauses.clone();
    let pods = hour
        .routers
        .iter_mut()
        .chain(&mut hour.doors)
        .chain(&mut hour.servers);
    for pod in pods {
        let phase = dice.below(EVERY);
        let all = (PAGES_FROM..=NOW).step_by(EVERY.unsigned_abs().try_into().unwrap());
        for at in all.map(|at| at + phase).filter(|at| *at <= NOW) {
            let paused = pauses.iter().any(|(from, to)| *from <= at && at < *to);
            if pod.there.0 <= at && at < pod.there.1 && !paused {
                let runs = pod.runs.iter().any(|(from, to)| *from <= at && at < *to);
                pod.looks.push((at, runs && !dice.in_10_000(30)));
            }
        }
    }
}

fn answers(hour: &Hour) -> Answers {
    let books = |pods: &[Pod]| -> Vec<Book> { pods.iter().map(|_| Book::default()).collect() };
    let (mut routers, mut doors, mut servers) = (
        books(&hour.routers),
        books(&hour.doors),
        books(&hour.servers),
    );
    let edge = |edges: [(i64, &'static str); 5], took: i64| {
        let within = edges.into_iter().filter(move |(edge, _)| took <= *edge);
        within.map(|(_, edge)| edge).chain(["+Inf"])
    };
    let pods = (
        "envoy_cluster_name",
        "support/support-assistant-16079bba/pods",
    );
    for server in &mut servers {
        for le in ["1", "+Inf"] {
            server.write(0, queries::LENGTHS, &[("le", le)], 0);
        }
        server.write(0, queries::FAILED, &[("finished_reason", "error")], 0);
    }
    for call in &hour.calls {
        let door = &mut doors[call.door];
        let class = ("priority", CLASSES[call.class].0);
        let name = ("model_name", "support-assistant");
        let status = match call.end {
            End::Callers => "4",
            End::Failed => "5",
            _ => "2",
        };
        let status = ("envoy_response_code_class", status);
        let listener = ("envoy_http_conn_manager_prefix", "door");
        let route = if call.proof {
            "proof/support-assistant/named"
        } else {
            "support/support-assistant/named"
        };
        if call.end == End::Refused {
            let code = [class, name, ("error_code", "ResourceExhausted")];
            routers[call.router.unwrap()].write(call.begun, queries::REFUSED, &code, 1);
            let status = ("envoy_response_code_class", "4");
            door.write(call.ended, queries::ALL_ANSWERS, &[listener, status], 1);
            continue;
        }
        if let Some(at) = call.status {
            door.write(at, queries::ANSWERS, &[("envoy_route", route), status], 1);
            door.write(at, queries::ANSWERED, &[pods, status], 1);
            door.write(at, queries::ALL_ANSWERS, &[listener, status], 1);
        } else if call.end == End::Broken {
            // The router died before there was a status.
            let status = ("envoy_response_code_class", "5");
            door.write(call.ended, queries::ALL_ANSWERS, &[listener, status], 1);
        }
        if hour
            .servers
            .get(call.server)
            .is_some_and(|server| server.end(call.begun) == call.ended)
        {
            door.write(call.ended, queries::CUT, &[pods], 1);
        }
        match call.router {
            Some(router) => {
                let router = &mut routers[router];
                router.write(call.begun, queries::BEGUN, &[class, name], 1);
                router.write(call.begun, queries::IN_FLIGHT, &[class, name], 1);
                router.write(call.ended, queries::IN_FLIGHT, &[class, name], -1);
                if matches!(call.end, End::Left | End::Cut | End::Broken) {
                    continue;
                }
                let streamed = ("streaming", if call.streamed { "true" } else { "false" });
                let first = if call.streamed {
                    call.first
                } else {
                    call.ended - call.begun
                };
                // Every edge is there from the first call on.
                for (_, le) in FIRST_EDGES {
                    let of = [class, name, streamed, ("le", le)];
                    router.write(call.ended, queries::FIRST, &of, 0);
                }
                for le in edge(FIRST_EDGES, first) {
                    let of = [class, name, streamed, ("le", le)];
                    router.write(call.ended, queries::FIRST, &of, 1);
                }
                if call.streamed && matches!(call.end, End::Whole(2..)) {
                    for (_, le) in EACH_EDGES {
                        router.write(call.ended, queries::EACH, &[class, name, ("le", le)], 0);
                    }
                    for le in edge(EACH_EDGES, call.each) {
                        router.write(call.ended, queries::EACH, &[class, name, ("le", le)], 1);
                    }
                }
            }
            None => door.write(call.begun, queries::PAST, &[listener], 1),
        }
        let tokens = match call.end {
            End::Whole(tokens) => tokens,
            End::FailedLate(tokens) => {
                let error = [("finished_reason", "error")];
                servers[call.server].write(call.ended, queries::FAILED, &error, 1);
                tokens
            }
            _ => continue,
        };
        let server = &mut servers[call.server];
        server.write(call.ended, queries::LENGTHS, &[("le", "+Inf")], 1);
        if tokens <= 1 {
            server.write(call.ended, queries::LENGTHS, &[("le", "1")], 1);
        }
    }
    for (door, at, status) in &hour.refused {
        let status = ("envoy_response_code_class", *status);
        let listener = ("envoy_http_conn_manager_prefix", "door");
        doors[*door].write(*at, queries::ALL_ANSWERS, &[listener, status], 1);
    }
    let all = |books: Vec<Book>, pods: &[Pod], version, whole| {
        let of = books.into_iter().zip(pods);
        of.flat_map(|(book, pod)| book.pages(pod, version, whole))
            .collect()
    };
    Answers {
        routers: all(routers, &hour.routers, true, false),
        door: all(doors, &hour.doors, false, false),
        servers: all(servers, &hour.servers, true, true),
    }
}

// The truth.

/// What became of the streamed calls of a class.
#[derive(Debug, Default, Clone, Copy)]
struct Truth {
    whole: u64,
    failed: u64,
    callers: u64,
    not_streamed: u64,
    left: u64,
    cut: u64,
    broken: u64,
    /// Those that kept each of the two times, and that have two tokens.
    first: u64,
    each: u64,
    timed: u64,
}

impl Truth {
    fn add(&mut self, call: &Call) {
        let (first, each, _) = CLASSES[call.class].1.unwrap_or((1_000, 50, 95));
        match call.end {
            End::Left => self.left += 1,
            End::Cut => self.cut += 1,
            End::Broken => self.broken += 1,
            End::Refused if !call.streamed => {}
            _ if !call.streamed => self.not_streamed += 1,
            End::Callers => self.callers += 1,
            End::Failed | End::FailedLate(_) | End::Refused => self.failed += 1,
            End::Whole(tokens) => {
                self.whole += 1;
                self.timed += u64::from(tokens > 1);
                self.first += u64::from(call.first <= first);
                self.each += u64::from(tokens == 1 || call.each <= each);
            }
        }
    }

    fn count(&self) -> u64 {
        self.whole + self.failed
    }

    fn unended(&self) -> u64 {
        self.left + self.cut + self.broken
    }

    fn kept(&self, target: Target) -> u64 {
        match target {
            Target::First => self.first,
            Target::Each => self.each,
        }
    }

    /// Whether a target is kept, had `more` calls missed it too.
    fn keeps(&self, target: Target, goal: u64, more: u64) -> bool {
        self.kept(target) * 100 >= goal * (self.count() + more)
    }
}

const BOTH: [Target; 2] = [Target::First, Target::Each];

/// The calls of a class that the routers' pages have, and all there were.
struct Known {
    read: Truth,
    all: Truth,
    calls: Vec<Call>,
}

impl Hour {
    fn pods(&self) -> impl Iterator<Item = &Pod> {
        self.routers.iter().chain(&self.doors).chain(&self.servers)
    }

    /// The last moment up to which every pod that is there was read.
    fn until(&self) -> i64 {
        let there = self.pods().filter(|pod| {
            // It is known to be gone when Prometheus has gone round twice.
            let last = pod.looks.last().map_or(0, |(at, _)| *at);
            !self.known_gone(last)
        });
        let last = there.filter_map(|pod| pod.last_read(NOW));
        last.filter(|last| NOW - last <= 5 * MINUTE).min().unwrap()
    }

    fn known_gone(&self, last: i64) -> bool {
        let mut since = last;
        let mut before = last;
        let looks = self.pods().flat_map(|pod| &pod.looks).map(|(at, _)| *at);
        let mut looks: Vec<i64> = looks.filter(|at| *at > last).collect();
        looks.sort_unstable();
        looks.into_iter().any(|look| {
            if look - before > 2 * EVERY {
                since = look;
            }
            before = look;
            look - since >= 2 * EVERY
        })
    }

    /// `came` says whether a router that Prometheus found as it went on again
    /// is taken for a new one.
    fn truth(&self, class: usize, came: bool) -> Known {
        let until = self.until();
        let from = self.since.unwrap_or(START).max(START);
        // From the last read before the hour on, whichever router that was of.
        // Between two that are far apart, it is from the second on.
        let before = |pod: &Pod| {
            let last = pod.last_read(from)?;
            let next = pod.looks.iter().find(|(at, good)| *good && *at > from);
            let stale = next.filter(|(next, _)| next - last > 5 * MINUTE);
            Some(stale.map_or(last, |(at, _)| *at))
        };
        let begin = self.routers.iter().filter_map(before);
        let begin = begin.max().unwrap_or(from);
        let mut known = Known {
            read: Truth::default(),
            all: Truth::default(),
            calls: Vec::new(),
        };
        let of_it = |call: &&Call| call.class == class && !call.proof;
        for call in self.calls.iter().filter(of_it) {
            let Some(router) = call.router.map(|router| &self.routers[router]) else {
                if begin < call.begun && call.ended <= until {
                    known.all.add(call);
                }
                continue;
            };
            let found = router.looks.iter().find(|(_, good)| *good);
            let found = found.filter(|_| !came).map(|(at, _)| *at);
            let first = before(router).or(found).unwrap_or(router.there.0);
            // What a process that is over did after its last read, nobody knows.
            // What the others did is of the next hour.
            let over = router.end(call.begun);
            let last = router.last_read(until.min(over - 1)).unwrap_or(first);
            if first < call.ended && call.ended <= last {
                known.read.add(call);
                known.calls.push(call.clone());
                known.all.add(call);
            } else if begin < call.ended
                && (call.ended <= first
                    || last < call.ended && call.ended <= until && over <= until)
            {
                known.all.add(call);
            }
        }
        known
    }

    /// Whether `hole` is a time in which such a pod counted what nobody read.
    fn is_hole(&self, hole: &Hole) -> bool {
        let pods = match hole.of {
            Pods::Routers => &self.routers,
            Pods::Door => &self.doors,
            Pods::Servers => &self.servers,
        };
        let (from, to) = (at(&hole.from), at(&hole.to));
        // Prometheus had stopped as the hour began, or the version.
        let began = from == START || Some(from) == self.since;
        let stopped = self
            .pauses
            .iter()
            .any(|(a, b)| a - EVERY <= from && from < b + EVERY);
        if began && stopped {
            let mut next = pods.iter().flat_map(|pod| &pod.looks);
            return next.any(|(at, good)| *good && *at == to);
        }
        // Until Prometheus came round again, and went on if it had stopped.
        let known = |over: i64| {
            let paused = self.pauses.iter().map(|(_, to)| *to);
            let again = paused.filter(|to| from < *to && over <= *to).max();
            again.unwrap_or(over).max(over) + 2 * EVERY
        };
        let ended = pods.iter().flat_map(|pod| {
            pod.unread().map(|(last, over)| {
                // It runs again, or does not.
                let next = pod.looks.iter().find(|(at, good)| *good && *at >= over);
                (last, over, next.map(|(at, _)| *at))
            })
        });
        let mut ended = ended.filter(|(last, over, next)| {
            *last == from && *over <= to && (to <= known(*over) || *next == Some(to))
        });
        // Times that touch are told as one, and what loads was not read yet.
        ended.next().is_some()
            || pods.iter().any(|pod| {
                let first = pod.looks.iter().find(|(_, good)| *good);
                pod.looks.first().is_some_and(|(look, _)| *look == from)
                    && first.is_none_or(|(at, _)| *at >= to)
            })
            || self.touching(pods, from, to)
    }

    fn touching(&self, pods: &[Pod], from: i64, to: i64) -> bool {
        let mut times: Vec<_> = pods.iter().flat_map(Pod::unread).collect();
        times.sort_unstable();
        let first = times.iter().any(|(last, _)| *last == from);
        let last = times.iter().rev().find(|(last, _)| *last < to);
        first
            && last.is_some_and(|(_, over)| *over <= to && to <= over + 14 * MINUTE)
            && times
                .iter()
                .filter(|(last, _)| from <= *last && *last < to)
                .count()
                > 1
    }

    /// The answers of the door that were read, by a route that `is` says.
    fn at_the_door(&self, is: impl Fn(&Call) -> Option<(i64, char)>) -> Answered {
        let mut all = Answered::default();
        for call in &self.calls {
            let door = &self.doors[call.door];
            let first = door.last_read(START).unwrap_or(door.there.0);
            let last = door.last_read(NOW).unwrap_or(0);
            match is(call).filter(|(at, _)| first < *at && *at <= last) {
                Some((_, '2')) => all.well += 1,
                Some((_, '4')) => all.callers += 1,
                Some(_) => all.failed += 1,
                None => {}
            }
        }
        all
    }
}

fn within(what: Between<u64>, truth: u64) -> bool {
    what.least <= truth && truth <= what.most
}

/// What is wrong with what `seen` says of `hour`.
fn wrong(hour: &Hour, seen: &Seen) -> Result<(), String> {
    let no = |what: &str, more: &dyn fmt::Debug| Err(format!("{what}: {more:?}"));
    if let Some(hole) = seen.hole.filter(|hole| !hour.is_hole(hole)) {
        return no("a router was read then", &hole);
    }
    if let Some(door) = seen.door {
        let truth = hour.at_the_door(|call| {
            let status = match call.end {
                End::Refused => return None,
                End::Callers => '4',
                End::Failed => '5',
                _ => '2',
            };
            call.status.filter(|_| !call.proof).map(|at| (at, status))
        });
        if door != truth {
            return no("the door's answers", &(door, truth));
        }
    }
    if let Some(itself) = seen.door_itself {
        let refused = hour.at_the_door(|call| match call.end {
            End::Refused => Some((call.ended, '4')),
            End::Broken if call.status.is_none() => Some((call.ended, '5')),
            _ => None,
        });
        let own = |status: &str| {
            let of_it = hour.refused.iter().filter(|(door, at, what)| {
                let door = &hour.doors[*door];
                let first = door.last_read(START).unwrap_or(door.there.0);
                *what == status
                    && first < *at
                    && door.last_read(NOW).is_some_and(|last| *at <= last)
            });
            of_it.count() as u64
        };
        let truth = OfDoor {
            callers: refused.callers + own("4"),
            failed: refused.failed + own("5"),
        };
        if itself != truth {
            return no("what the door refused", &(itself, truth));
        }
    }
    let came = hour.pauses.is_empty() || routers(hour, seen, true).is_ok();
    routers(hour, seen, came)
}

/// What is wrong with what it says of the classes.
fn routers(hour: &Hour, seen: &Seen, came: bool) -> Result<(), String> {
    for (class, of_class) in seen.classes.iter().enumerate() {
        let Known { read, all, calls } = hour.truth(class, came);
        numbers(&of_class.gets, &read, &calls)
            .map_err(|why| format!("{} {why} {read:?}", of_class.class))?;
        let Some((_, _, goal)) = CLASSES[class].1 else {
            assert_eq!(of_class.verdict, None);
            continue;
        };
        let verdict = of_class.verdict.as_ref().unwrap();
        if !holds(hour, verdict, &read, &all, goal) {
            let what = format!("{} is not {verdict:?}, {:?}", of_class.class, of_class.gets);
            return Err(format!("{what}: {:?}", (read, all)));
        }
    }
    Ok(())
}

/// Whether each number that is said of a class is true of the calls that its
/// routers' pages have.
fn numbers(gets: &Gets, read: &Truth, calls: &[Call]) -> Result<(), String> {
    let failed = read.failed + read.cut;
    let mut all = vec![
        ("calls", gets.calls, read.count()),
        ("failed", gets.failed, failed),
        ("callers", gets.callers, read.callers),
        ("left", gets.left(), read.left + read.broken),
    ];
    for (target, took) in [(Target::First, gets.first), (Target::Each, gets.each)] {
        all.extend(
            took.promised
                .map(|of| ("kept", of.calls, read.kept(target))),
        );
    }
    if let Some((what, said, truth)) = all
        .into_iter()
        .find(|(_, said, truth)| !within(*said, *truth))
    {
        return Err(format!("{what}: {truth} is not {said:?}"));
    }
    if (gets.unended, gets.not_streamed) != (read.unended(), read.not_streamed) {
        return Err(format!(
            "unended {}, not streamed {}",
            gets.unended, gets.not_streamed
        ));
    }
    for (each, took) in [(false, gets.first), (true, gets.each)] {
        let whole = calls.iter().filter(|call| match call.end {
            End::Whole(tokens) => call.streamed && (!each || tokens > 1),
            _ => false,
        });
        let mut times: Vec<i64> = whole
            .map(|call| if each { call.each } else { call.first })
            .collect();
        times.sort_unstable();
        let share = usize::try_from(gets.share).unwrap();
        let Some(slowest) = (times.len() * share).div_ceil(10_000).checked_sub(1) else {
            continue;
        };
        let truth = u64::try_from(times[slowest]).unwrap() * 1_000;
        let now = took.now.ok_or("no time")?;
        let fits = now.over.is_none_or(|over| over < truth)
            && now.within.is_none_or(|within| truth <= within);
        if !fits {
            return Err(format!("{truth} is not in {now:?}"));
        }
    }
    Ok(())
}

/// Whether a verdict and its reason are true of the calls.
fn holds(hour: &Hour, verdict: &Verdict, read: &Truth, all: &Truth, goal: u64) -> bool {
    let enough = all.count() >= 100;
    let kept = |of: &Truth, more: u64| BOTH.iter().all(|target| of.keeps(*target, goal, more));
    // How many calls are over without an end, and whether they could turn it.
    let others = |calls: u64, truth: u64| {
        kept(read, 0) && calls <= read.unended() && truth > 0 && !kept(read, calls)
    };
    match verdict {
        // Also when every caller who left had given up on the model.
        Verdict::Kept => enough && kept(all, all.cut + read.unended() - read.cut),
        // Also when they all left on purpose.
        Verdict::Missed(targets) => {
            enough && targets.iter().all(|target| !all.keeps(*target, goal, 0))
        }
        Verdict::TooFew => !enough,
        Verdict::TooClose(targets) => {
            let open = read.not_streamed > 0
                || read.count() + read.callers > read.timed
                || read.count() < 100;
            open || targets
                .iter()
                .all(|target| close(hour, *target, read, goal))
        }
        Verdict::BrokeOff(calls) => {
            let cut = |call: &&Call| {
                let server = hour.servers.get(call.server);
                server.is_some_and(|server| server.end(call.begun) == call.ended)
            };
            let truth = hour.calls.iter().filter(cut).count() as u64;
            others(*calls, truth) && *calls <= truth
        }
        Verdict::Left(calls) => others(*calls, read.left + read.broken) && *calls == read.unended(),
        Verdict::Past(calls) => {
            let past = |call: &&Call| call.router.is_none() && call.ended > START - MINUTE;
            let past = hour.calls.iter().filter(past).count() as u64;
            0 < past && *calls <= past + 1
        }
        Verdict::Unseen(hole) => hour.is_hole(hole),
    }
}

/// Whether some calls are between the same two edges as the promised time.
fn close(_hour: &Hour, target: Target, read: &Truth, goal: u64) -> bool {
    // Only the time for each token has a promise between two edges here.
    target == Target::Each && read.count() > 0 && goal > 0
}

fn hour(day: Day, seed: u64) -> (Hour, super::Judged) {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15 ^ (seed + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    for _ in 0..8 {
        dice.below(2);
    }
    let mut hour = pods(day, &mut dice);
    calls(&mut hour, &mut dice);
    looks(&mut hour, &mut dice);
    let asked = Asked::of(&model(), |_| hour.since.map(time)).unwrap();
    let judged = read(&asked, answers(&hour), &time(NOW));
    (hour, judged)
}

/// How often each thing was said of the two classes with a promise.
#[derive(Debug, Default, Clone, Copy)]
struct Said {
    judged: u32,
    left: u32,
    few: u32,
    close: u32,
    open: u32,
    blind: u32,
}

impl Said {
    fn add(&mut self, judged: &super::Judged) {
        let Ok(seen) = judged else {
            self.blind += 2;
            return;
        };
        for verdict in seen
            .classes
            .iter()
            .filter_map(|class| class.verdict.as_ref())
        {
            *match verdict {
                Verdict::Kept | Verdict::Missed(_) => &mut self.judged,
                Verdict::Left(_) => &mut self.left,
                Verdict::TooFew => &mut self.few,
                Verdict::TooClose(_) => &mut self.close,
                Verdict::BrokeOff(_) | Verdict::Past(_) | Verdict::Unseen(_) => &mut self.open,
            } += 1;
        }
    }

    fn plus(self, more: Self) -> Self {
        Self {
            judged: self.judged + more.judged,
            left: self.left + more.left,
            few: self.few + more.few,
            close: self.close + more.close,
            open: self.open + more.open,
            blind: self.blind + more.blind,
        }
    }
}

/// What `hours` hours of such a day say, when none of it is false.
fn told(day: Day, hours: u64) -> Said {
    let threads = 8;
    let of = |first: u64| {
        let mut said = Said::default();
        for seed in (first..hours).step_by(8) {
            let (hour, judged) = hour(day, seed);
            match &judged {
                Ok(seen) => {
                    if let Err(why) = wrong(&hour, seen) {
                        panic!("{day:?} {seed}: {why}");
                    }
                }
                Err(blind) => {
                    let router = matches!(blind.why, Why::NoRouter(_) | Why::RouterFails(_));
                    assert!(
                        router && day == EverythingHappens,
                        "{day:?} {seed}: {blind:?}"
                    );
                }
            }
            said.add(&judged);
        }
        said
    };
    std::thread::scope(|scope| {
        let all: Vec<_> = (0..threads)
            .map(|first| scope.spawn(move || of(first)))
            .collect();
        let all = all.into_iter().map(|one| one.join().unwrap());
        all.fold(Said::default(), Said::plus)
    })
}

/// Whatever a day is like, nothing false is said of it, and on an ordinary one
/// a team is told.
#[test]
fn what_is_said_of_a_day_is_true_of_its_calls() {
    let mut table = String::new();
    for day in [
        NothingHappens,
        TheDoorIsReplaced,
        ServersScale,
        ARouterIsReplaced,
        CallersLeave,
        OneToken,
        AQuietNight,
        EverythingHappens,
    ] {
        let said = told(day, 2_000);
        table += &format!("{day:?}: {said:?}\n");
    }
    println!("{table}");
}
