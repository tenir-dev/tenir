// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A caller that asks all the time, and what became of each of its requests.
//!
//! The questions are asked by shells that run in the caller's own pod, so none
//! waits for this process, for the keeper's or for a `kubectl exec`. Each
//! shell asks one question after another for as long as the pod is there. It
//! writes a line into a journal when it sends a request and one when that
//! ended: a request that never ends shows too, as one that was sent. This
//! process reads what is new in the journal ([`Asking::look`]) and counts.
//!
//! Which server answered is in the answer: the simulated one puts its pod's
//! name into the header `x-inference-pod`, with the first digits of the hash of
//! the weights that it found in its folder, and the door passes that on. A
//! version's pods begin with the version's name, so the counting asks neither
//! the record nor the keeper who was to answer, and a pod of the right name
//! with the files of another checkpoint is found too.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, ensure};

use super::caller::Caller;
use super::watch::Trace;
use super::{Callers, Served, minutes};
use crate::cluster::{Cluster, wait_until};

/// Who asks at the same time: how many shells, and how many tokens each of
/// their answers has. At 20 ms a token the short ones take 4.2 s and the long
/// ones 17.8 s, so some are always under way. Eight in all, because one copy
/// of the simulated server answers eight at once, and one copy may have to
/// take them all. The shells of a kind start one after another, spread over the
/// time of one answer, so that their answers do not all end at once.
const ASKERS: [(usize, u64); 2] = [(5, 200), (3, 880)];

/// The times of the simulated server, in seconds: to the first token, and
/// from one to the next (`suite/cluster/models-engine/vllm`).
const FIRST: f64 = 0.2;
const EACH: f64 = 0.02;

/// How long a shell rests between an answer and its next question.
const REST: f64 = 0.2;

/// The most seconds between the ends of two whole answers, and that may pass
/// without any request under way. An answer ends about every 0.8 s.
pub const GAP: f64 = 10.0;
/// The most seconds that an answer may take beyond what the server needs for
/// its tokens.
pub const LATE: f64 = 10.0;
/// When a request counts as one that never ended: curl gives up at 60 s.
const NEVER: f64 = 75.0;

/// How often the journal may not be read, one time after another.
const UNREAD: u32 = 5;

/// Asks from several shells at once: `$1` the address, `$2` the header, `$3`
/// the body, `$4` how many tokens that asks for, `$5` after how many seconds
/// each shell starts, `$6` what their names begin with. The files of one shell
/// are its own, and each line of the journal is written at once.
///
/// The braces around `asker` let the `kubectl exec` that starts them end. A
/// small shell that redirects a function keeps the output that it had open
/// beside the new one while the function runs, and the exec waits for that.
const ASK: &str = r#"mkdir -p /tmp/asks && cd /tmp/asks || exit 1
asker() {
  sleep "$6"
  n=0
  while [ ! -e stop ]; do
    n=$((n + 1)); id="$4.$n"
    rm -f "$4.body" "$4.said" "$4.pod"
    read -r now _ < /proc/uptime
    echo "> $id $now $5" >> journal
    curl --silent --show-error --no-buffer --max-time 60 --cacert /run/door/ca.crt -o "$4.body" \
      -w "%output{$4.said}%{http_code}%output{$4.pod}%header{x-inference-pod}" \
      -H "Authorization: Bearer $(cat /run/door/token)" -H 'Content-Type: application/json' \
      -H "$2" --data-binary "$3" "$1" 2> "$4.error"
    code=$?
    read -r now _ < /proc/uptime
    status=$(cat "$4.said" 2>/dev/null); pod=$(cat "$4.pod" 2>/dev/null)
    has=$(grep -o '"completion_tokens":[0-9]*' "$4.body" 2>/dev/null | tail -n 1 | cut -d: -f2)
    done=$(grep -c '^data: \[DONE\]' "$4.body" 2>/dev/null)
    error=$(grep -c '"error":[{"]' "$4.body" 2>/dev/null)
    if [ "$code $status $has $done $error" != "0 200 $5 1 0" ]; then
      why=$( { cat "$4.error"; tail -c 300 "$4.body" 2>/dev/null; } | tr '\n' ' ' | tr -cd '\40-\176' | cut -c 1-500)
      echo "! $id $why" >> journal
    fi
    echo "< $id $now $code ${status:--} ${pod:--} ${has:--} ${done:-0} ${error:-0}" >> journal
    sleep 0.2
  done
}
i=0
for wait in $5; do
  i=$((i + 1))
  { asker "$1" "$2" "$3" "$6$i" "$4" "$wait"; } < /dev/null > /dev/null 2>&1 &
done
"#;

/// The node's uptime, and what the journal has from its byte `$1` on.
const READ: &str = r#"read -r now _ < /proc/uptime; echo "$now"; tail -c "+$1" /tmp/asks/journal"#;
/// No shell asks again. Prints the node's uptime just before that.
const STOP: &str = "read -r now _ < /proc/uptime; touch /tmp/asks/stop; echo $now";

/// After how many seconds each of so many shells starts, whose answers have so
/// many tokens.
fn starts(shells: usize, tokens: u64) -> String {
    let every = (FIRST + EACH * tokens as f64 + REST) / shells as f64;
    let starts = (0..shells).map(|n| format!("{:.2}", every * n as f64));
    starts.collect::<Vec<_>>().join(" ")
}

/// A version that may answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Answers {
    /// What its pods' names begin with.
    pub name: String,
    /// The first digits of the hash of its checkpoint's weights.
    pub weights: String,
}

/// What became of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// It was answered to its last token.
    Whole,
    /// An answer began and did not come to its end.
    Cut,
    /// No model answered: nobody at all, or somebody who refused it.
    Lost,
}

/// A request that ended, and everything that the caller has of its answer.
/// Times are the node's uptime, in seconds.
#[derive(Debug, Clone, PartialEq)]
struct Ended {
    id: String,
    asked: f64,
    ended: f64,
    /// How many tokens it asked for, and how many the server says it gave.
    tokens: u64,
    has: Option<u64>,
    /// Curl's exit code, and the status.
    code: i32,
    status: u16,
    /// Who answered, and the weights that this server found in its folder.
    pod: Option<String>,
    weights: Option<String>,
    /// The stream had its last event, or one that says that it failed.
    done: bool,
    error: bool,
}

impl Ended {
    fn fate(&self) -> Fate {
        if self.status != 200 {
            Fate::Lost
        } else if self.code == 0 && self.done && !self.error && self.has == Some(self.tokens) {
            Fate::Whole
        } else {
            Fate::Cut
        }
    }

    /// Whether a pod of the version with this name answered.
    fn is_of(&self, version: &str) -> bool {
        let rest = self.pod.as_ref().and_then(|p| p.strip_prefix(version));
        rest.is_some_and(|rest| rest.starts_with('-'))
    }

    fn took(&self) -> f64 {
        self.ended - self.asked
    }

    /// How much longer it took than its tokens do.
    fn over(&self) -> f64 {
        self.took() - FIRST - EACH * self.tokens as f64
    }
}

/// The requests of one version, or those that no version answered.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Count {
    pub whole: usize,
    pub cut: usize,
    pub lost: usize,
    /// The seconds of its slowest whole answer, and that one's tokens.
    pub slowest: f64,
    pub tokens: u64,
}

/// A stretch of time, from a moment in seconds since the first request.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stretch {
    pub long: f64,
    pub from: f64,
}

/// What became of all requests.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tally {
    pub sent: usize,
    pub under_way: usize,
    /// By the version whose pod answered.
    pub by: BTreeMap<String, Count>,
    /// The longest time between the ends of two whole answers, the time until
    /// the first and since the last among them.
    pub gap: Stretch,
    /// The longest time with no request under way.
    pub silent: Stretch,
}

/// Under what [`Tally::by`] has the requests that no pod answered, and those
/// of a pod of no version that the scenario knows.
const NOBODY: &str = "nobody";
const STRANGER: &str = "a pod of no version of this model";

impl Tally {
    fn sum(&self, of: impl Fn(&Count) -> usize) -> usize {
        self.by.values().map(of).sum()
    }

    pub fn whole(&self) -> usize {
        self.sum(|count| count.whole)
    }

    pub fn cut(&self) -> usize {
        self.sum(|count| count.cut)
    }

    pub fn lost(&self) -> usize {
        self.sum(|count| count.lost)
    }

    /// All of it, a line each.
    pub fn told(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "REQUESTS: {} sent, {} answered whole, {} cut, {} answered by nobody, {} under way",
            self.sent,
            self.whole(),
            self.cut(),
            self.lost(),
            self.under_way
        )];
        lines.extend(self.by.iter().map(|(version, count)| {
            format!(
                "REQUESTS of {version}: {} answered whole, {} cut, {} lost; the slowest took {:.2} s for {} tokens",
                count.whole, count.cut, count.lost, count.slowest, count.tokens
            )
        }));
        lines.push(format!(
            "REQUESTS: the longest gap between the ends of two answers was {:.2} s, {:.0} s after the first request; the longest time with none under way was {:.2} s, {:.0} s after it",
            self.gap.long, self.gap.from, self.silent.long, self.silent.from
        ));
        lines
    }
}

/// What the caller wrote down, as far as it was read.
#[derive(Debug, Default)]
pub struct Journal {
    /// How many bytes of it were read, all of whole lines.
    read: usize,
    /// The node's uptime at the last look, and at the first request.
    now: f64,
    began: Option<f64>,
    /// When the caller was told to ask no more.
    stopped: Option<f64>,
    /// The requests without an end: when each was sent, and for how many
    /// tokens.
    open: BTreeMap<String, (f64, u64)>,
    ended: Vec<Ended>,
    /// What the caller has of an answer that is not whole.
    why: BTreeMap<String, String>,
    /// The versions that nobody may be answered by for a while, by their names,
    /// each with when that began and when it was over.
    away: Vec<(String, f64, Option<f64>)>,
}

impl Journal {
    /// Takes what [`READ`] printed: the uptime, and every line since the last
    /// look. A line that is still being written is left for the next one.
    fn take(&mut self, printed: &str) -> anyhow::Result<()> {
        let (now, lines) = printed.split_once('\n').context("it printed nothing")?;
        let now: f64 = now.trim().parse().with_context(|| format!("{now:?}"))?;
        let whole = lines.rfind('\n').map_or(0, |end| end + 1);
        for line in lines[..whole].lines() {
            self.line(line)
                .with_context(|| format!("the caller's journal has \"{line}\""))?;
        }
        self.read += whole;
        self.now = now;
        Ok(())
    }

    fn line(&mut self, line: &str) -> anyhow::Result<()> {
        let mut words = line.splitn(3, ' ');
        let (Some(what), Some(id), Some(rest)) = (words.next(), words.next(), words.next()) else {
            anyhow::bail!("it has too few words");
        };
        let words: Vec<&str> = rest.split(' ').collect();
        match (what, &words[..]) {
            (">", [at, tokens]) => {
                let at = at.parse()?;
                self.began.get_or_insert(at);
                self.open.insert(id.to_owned(), (at, tokens.parse()?));
            }
            ("<", [at, code, status, pod, has, done, error]) => {
                let (asked, tokens) = self.open.remove(id).context("nobody asked that")?;
                let (pod, weights) = pod.rsplit_once('.').unwrap_or((pod, ""));
                self.ended.push(Ended {
                    id: id.to_owned(),
                    asked,
                    ended: at.parse()?,
                    tokens,
                    has: has.parse().ok(),
                    code: code.parse()?,
                    status: status.parse().unwrap_or_default(),
                    pod: (pod != "-").then(|| pod.to_owned()),
                    weights: (!weights.is_empty()).then(|| weights.to_owned()),
                    done: *done != "0",
                    error: *error != "0",
                });
            }
            ("!", _) => {
                self.why.insert(id.to_owned(), rest.to_owned());
            }
            _ => anyhow::bail!("it is none of the three kinds"),
        }
        Ok(())
    }

    /// The version may not answer what is asked from now on. The last look is
    /// what counts as now: whatever the record says since was not asked then.
    fn goes_away(&mut self, version: &str) {
        let is_away =
            |(of, _, until): &(String, f64, Option<f64>)| of == version && until.is_none();
        if !self.away.iter().any(is_away) {
            self.away.push((version.to_owned(), self.now, None));
        }
    }

    /// It may again.
    fn comes_back(&mut self, version: &str) {
        let now = self.now;
        for (of, _, until) in &mut self.away {
            if of == version {
                until.get_or_insert(now);
            }
        }
    }

    /// Whether the version may not answer what was asked at `at`.
    fn is_away(&self, version: &str, at: f64) -> bool {
        self.away.iter().any(|(of, from, until)| {
            of == version && at > *from && until.is_none_or(|until| at < until)
        })
    }

    /// Whose answer it was, of the versions with these names.
    fn answered(ended: &Ended, versions: &[Answers]) -> String {
        if ended.pod.is_none() {
            return NOBODY.to_owned();
        }
        let mut versions = versions.iter();
        let version = versions.find(|v| ended.is_of(&v.name));
        version.map_or_else(|| STRANGER.to_owned(), |v| v.name.clone())
    }

    /// Seconds since the first request.
    fn since(&self, at: f64) -> f64 {
        at - self.began.unwrap_or(at)
    }

    /// Everything up to the last look, counted.
    pub fn tally(&self, versions: &[Answers]) -> Tally {
        let never = |(at, _): &&(f64, u64)| self.now - at > NEVER;
        let never = self.open.values().filter(never).count();
        let mut tally = Tally {
            sent: self.open.len() + self.ended.len(),
            under_way: self.open.len() - never,
            ..Tally::default()
        };
        if never > 0 {
            tally.by.entry(NOBODY.to_owned()).or_default().lost = never;
        }
        for ended in &self.ended {
            let of = Self::answered(ended, versions);
            let count = tally.by.entry(of).or_default();
            match ended.fate() {
                Fate::Whole => {
                    count.whole += 1;
                    if ended.took() > count.slowest {
                        (count.slowest, count.tokens) = (ended.took(), ended.tokens);
                    }
                }
                Fate::Cut => count.cut += 1,
                Fate::Lost => count.lost += 1,
            }
        }
        let Some(began) = self.began else {
            return tally;
        };
        // From the stop on nobody asks, and the last answers end further and
        // further apart: that is no outage. Each of them still has to come.
        let until = self.stopped.unwrap_or(f64::INFINITY);
        let whole = self.ended.iter().filter(|e| e.fate() == Fate::Whole);
        let ends = whole.map(|e| e.ended).filter(|end| *end <= until);
        let mut ends: Vec<f64> = ends.collect();
        // While something is asked, the time since the last answer counts too.
        ends.extend(match self.stopped {
            Some(stopped) => Some(stopped),
            None => (!self.open.is_empty()).then_some(self.now),
        });
        tally.gap = longest(began, ends.into_iter().map(|end| (end, end)), began);
        let ended = self.ended.iter().map(|e| (e.asked, e.ended));
        let open = self.open.values().map(|(at, _)| (*at, self.now.max(*at)));
        let stop = self.stopped.map(|at| (at, at));
        let busy = ended.chain(open).filter(|(from, _)| *from <= until);
        tally.silent = longest(began, busy.chain(stop), began);
        tally
    }

    /// What is wrong so far, each thing in a sentence.
    pub fn wrong(&self, versions: &[Answers]) -> Vec<String> {
        let tally = self.tally(versions);
        let mut wrong = Vec::new();
        for ended in &self.ended {
            let of = Self::answered(ended, versions);
            let at = self.since(ended.asked);
            let (id, took) = (&ended.id, ended.took());
            let had = || {
                let why = self.why.get(id).map_or("", String::as_str);
                format!(
                    "curl ended with {}, HTTP {}, {:?} of {} tokens, from {}: {why}",
                    ended.code,
                    ended.status,
                    ended.has.unwrap_or_default(),
                    ended.tokens,
                    ended.pod.as_deref().unwrap_or(NOBODY)
                )
            };
            match ended.fate() {
                Fate::Cut => wrong.push(format!(
                    "the answer to {id}, asked {at:.0} s after the first request, was cut after {took:.2} s; {}",
                    had()
                )),
                Fate::Lost => wrong.push(format!(
                    "nobody answered {id}, asked {at:.0} s after the first request, within {took:.2} s; {}",
                    had()
                )),
                Fate::Whole if self.is_away(&of, ended.asked) => wrong.push(format!(
                    "{id}, asked {at:.0} s after the first request, was answered by {of}, which no caller may reach at that time"
                )),
                Fate::Whole if of == STRANGER || of == NOBODY => wrong.push(format!(
                    "{id} was answered by {of} ({:?}), and only {versions:?} may",
                    ended.pod
                )),
                Fate::Whole
                    if !versions
                        .iter()
                        .any(|v| v.name == of && ended.weights.as_ref() == Some(&v.weights)) =>
                {
                    wrong.push(format!(
                        "{id} was answered by {:?}, which serves the weights {:?}, and the versions are {versions:?}",
                        ended.pod, ended.weights
                    ));
                }
                Fate::Whole if ended.over() > LATE => wrong.push(format!(
                    "the answer to {id}, asked {at:.0} s after the first request, took {took:.2} s for {} tokens, {:.2} s more than the server needs; {LATE} s is the limit",
                    ended.tokens,
                    ended.over()
                )),
                Fate::Whole => {}
            }
        }
        for (id, (at, _)) in &self.open {
            if self.now - at > NEVER {
                wrong.push(format!(
                    "{id}, asked {:.0} s after the first request, never ended",
                    self.since(*at)
                ));
            }
        }
        for (what, stretch) in [
            ("no answer came to its end", tally.gap),
            ("nothing was asked", tally.silent),
        ] {
            if stretch.long > GAP {
                wrong.push(format!(
                    "for {:.2} s {what}, from {:.0} s after the first request on; {GAP} s is the limit",
                    stretch.long, stretch.from
                ));
            }
        }
        wrong
    }

    /// How many whole answers each version gave to what was asked after `at`.
    pub fn answers_since(&self, at: f64, versions: &[Answers]) -> BTreeMap<String, usize> {
        let mut by = BTreeMap::new();
        for ended in &self.ended {
            if ended.asked >= at && ended.fate() == Fate::Whole {
                *by.entry(Self::answered(ended, versions)).or_default() += 1;
            }
        }
        by
    }

    /// When the last request that `version` answered was asked.
    pub fn last_asked_of(&self, version: &str) -> Option<f64> {
        let its = self.ended.iter().filter(|e| e.is_of(version));
        its.map(|e| e.asked).max_by(f64::total_cmp)
    }

    /// The answers of `version` that were under way when it was asked for the
    /// last time, that last one among them, and how many seconds later the last
    /// of them ended.
    pub fn ended_after_the_last(&self, version: &str) -> (usize, f64) {
        let Some(last) = self.last_asked_of(version) else {
            return (0, 0.0);
        };
        let its = self.ended.iter().filter(|e| e.is_of(version));
        let after = its.map(|e| e.ended - last).filter(|after| *after > 0.0);
        after.fold((0, 0.0), |(n, most), after| (n + 1, after.max(most)))
    }
}

/// The longest stretch that none of `busy` covers, from `began` to the end of
/// the last of them, with its start counted from `zero`.
fn longest(began: f64, busy: impl Iterator<Item = (f64, f64)>, zero: f64) -> Stretch {
    let mut busy: Vec<(f64, f64)> = busy.collect();
    busy.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut until, mut longest) = (began, Stretch::default());
    for (from, to) in busy {
        if from - until > longest.long {
            longest = Stretch {
                long: from - until,
                from: until - zero,
            };
        }
        until = until.max(to);
    }
    longest
}

/// Whether `n` of `of` answers is what a weight of `weight` in a hundred gives,
/// where the door throws a die for each request. All or none has to be exact.
/// Otherwise 4.5 times the die's own spread is allowed, which a right door
/// leaves once in a hundred thousand looks.
pub fn is_share(n: usize, of: usize, weight: u32) -> bool {
    let (n, of, p) = (n as f64, of as f64, f64::from(weight) / 100.0);
    if weight == 0 || weight >= 100 {
        return (n - of * p).abs() < 0.5;
    }
    (n - of * p).abs() <= 4.5 * (of * p * (1.0 - p)).sqrt()
}

/// The caller of a model that asks all the time.
pub struct Asking<'a> {
    caller: Caller<'a>,
    trace: &'a Trace,
    journal: Journal,
    /// The versions that may answer.
    versions: Vec<Answers>,
    /// How often the journal could not be read, one time after another.
    unread: u32,
}

impl<'a> Asking<'a> {
    /// Starts the caller that the model's file names, and has it ask from then
    /// on, in the model's first class. The model has one version, `version`.
    pub async fn start(
        cluster: &'a Cluster,
        trace: &'a Trace,
        served: &Served,
        version: Answers,
    ) -> anyhow::Result<Self> {
        let Callers { named, .. } = Callers::start(cluster, trace, served)?;
        let (address, called) = (&served.address, served.called());
        let (class, _) = served.priorities().swap_remove(0);
        let what = "the door answers the model's caller";
        named.until(what, address, &called, &class, 200).await?;
        for (n, (shells, tokens)) in ASKERS.into_iter().enumerate() {
            let [url, class, body] = Caller::request(address, &called, &class, tokens as usize);
            let (starts, tokens) = (starts(shells, tokens), tokens.to_string());
            let names = ["short", "long"][n];
            named.sh(ASK, &[&url, &class, &body, &tokens, &starts, names])?;
        }
        let mut asking = Self {
            caller: named,
            trace,
            journal: Journal::default(),
            versions: vec![version],
            unread: 0,
        };
        // Long enough for a long answer to have come whole.
        let began = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            asking.look()?;
            let answers = &asking.journal.ended;
            if answers.iter().any(|e| e.tokens > 500) {
                break;
            }
            ensure!(
                began.elapsed() < minutes(2),
                "in {} s no long answer came: {:?}",
                began.elapsed().as_secs(),
                asking.tally()
            );
        }
        Ok(asking)
    }

    /// From now on this version may answer too.
    pub fn may_answer(&mut self, version: Answers) {
        self.journal.comes_back(&version.name);
        if !self.versions.contains(&version) {
            self.versions.push(version);
        }
    }

    /// The platform has the versions with these names and no others: the others
    /// may not answer before they are let in again ([`Self::may_answer`]).
    pub fn only_these(&mut self, names: &[String]) {
        for version in &self.versions {
            if !names.contains(&version.name) {
                self.journal.goes_away(&version.name);
            }
        }
    }

    /// Reads what is new, and fails when a request was lost, cut, answered by
    /// somebody else or too late, or when nobody was answered for too long.
    pub fn look(&mut self) -> anyhow::Result<()> {
        let from = (self.journal.read + 1).to_string();
        match self.caller.sh(READ, &[&from]) {
            Ok(printed) => {
                self.unread = 0;
                self.journal.take(&printed)?;
            }
            Err(e) => {
                self.unread += 1;
                self.trace.say(format!(
                    "the caller's journal was not read, and is read again: {e:#}"
                ));
                ensure!(
                    self.unread < UNREAD,
                    "the caller's journal could not be read {UNREAD} times in a row: {e:#}"
                );
            }
        }
        let wrong = self.journal.wrong(&self.versions);
        if let Some(first) = wrong.first() {
            self.tell();
            self.trace.write("wrong.txt", &(wrong.join("\n") + "\n"));
            anyhow::bail!(
                "the model's caller was not served as it was before, {} times; the first: {first}",
                wrong.len()
            );
        }
        Ok(())
    }

    /// The node's uptime by now, which is after everything that was seen.
    pub fn now(&self) -> anyhow::Result<f64> {
        let now = self
            .caller
            .sh("read -r now _ < /proc/uptime; echo $now", &[])?;
        Ok(now.trim().parse()?)
    }

    pub fn tally(&self) -> Tally {
        self.journal.tally(&self.versions)
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// How many answers each version gave to what was asked after `at`.
    pub fn answers_since(&self, at: f64) -> BTreeMap<String, usize> {
        self.journal.answers_since(at, &self.versions)
    }

    /// Prints the numbers up to now.
    pub fn tell(&self) {
        for line in self.tally().told() {
            self.trace.say(line);
        }
    }

    /// Ends the questions once each has its answer, and prints what came of
    /// them all.
    pub async fn end(&mut self) -> anyhow::Result<Tally> {
        let stopped = self.caller.sh(STOP, &[])?;
        self.journal.stopped = Some(stopped.trim().parse()?);
        let began = std::time::Instant::now();
        while !self.journal.open.is_empty() || began.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_secs(2)).await;
            self.look()?;
            ensure!(
                began.elapsed() < minutes(3),
                "requests are still under way {} s after the last was sent: {:?}",
                began.elapsed().as_secs(),
                self.journal.open
            );
        }
        // Whatever a shell sent between the last look and its own end.
        wait_until("the journal ends", minutes(1), || {
            let looked = self.look().map(|()| {
                let open = &self.journal.open;
                open.is_empty().then_some(()).ok_or(format!("{open:?}"))
            });
            async move { looked }
        })
        .await?;
        let whole = self.caller.sh("cat /tmp/asks/journal", &[]);
        if let Ok(whole) = whole {
            self.trace.write("requests.txt", &whole);
        }
        self.tell();
        let tally = self.tally();
        ensure!(
            tally.sent == tally.whole() && tally.sent > 0,
            "{} requests were sent, and {} were answered whole",
            tally.sent,
            tally.whole()
        );
        Ok(tally)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "answers-aaaa1111";
    const NEW: &str = "answers-bbbb2222";

    fn of(name: &str) -> Answers {
        let weights = if name == OLD { "0a0a" } else { "1b1b" };
        Answers {
            name: name.to_owned(),
            weights: weights.to_owned(),
        }
    }

    fn both() -> Vec<Answers> {
        vec![of(OLD), of(NEW)]
    }

    /// The two lines of a request for 200 tokens that `version` answered.
    fn answer(id: &str, asked: f64, ended: f64, version: &str) -> String {
        let weights = of(version).weights;
        format!(
            "> {id} {asked:.2} 200\n< {id} {ended:.2} 0 200 {version}-kserve-7f9-x2x.{weights} 200 1 0\n"
        )
    }

    /// A journal in which one answer of `OLD` ends each second, for `n`
    /// seconds from 100 on.
    fn steady(n: u32) -> String {
        let of = |n| {
            let at = 100.0 + f64::from(n);
            answer(&format!("short1.{n}"), at, at + 4.2, OLD)
        };
        (0..n).map(of).collect()
    }

    fn read(now: f64, lines: &str) -> Journal {
        let mut journal = Journal::default();
        journal
            .take(&format!("{now:.2}\n{lines}"))
            .expect("a journal");
        journal
    }

    fn wrong(now: f64, lines: &str) -> String {
        read(now, lines).wrong(&both()).join("\n")
    }

    #[test]
    fn whole_answers_are_counted_by_the_version_that_gave_them() {
        let lines = steady(5) + &answer("long1.1", 101.0, 106.5, NEW);
        let journal = read(107.0, &lines);
        let tally = journal.tally(&both());
        assert_eq!((tally.sent, tally.whole(), tally.under_way), (6, 6, 0));
        assert_eq!((tally.cut(), tally.lost()), (0, 0));
        assert_eq!((tally.by[OLD].whole, tally.by[NEW].whole), (5, 1));
        assert!((tally.by[OLD].slowest - 4.2).abs() < 0.01);
        assert!((tally.by[NEW].slowest - 5.5).abs() < 0.01);
        assert_eq!(journal.wrong(&both()), Vec::<String>::new());
        assert_eq!(
            tally.told()[..2],
            [
                "REQUESTS: 6 sent, 6 answered whole, 0 cut, 0 answered by nobody, 0 under way",
                "REQUESTS of answers-aaaa1111: 5 answered whole, 0 cut, 0 lost; the slowest took 4.20 s for 200 tokens",
            ]
        );
    }

    /// Each way in which an answer is not whole, and in which nobody answers.
    #[test]
    fn a_request_that_is_not_answered_whole_is_cut_or_lost() {
        let ends = |rest: &str| steady(3) + "> a.1 101.00 200\n! a.1 gone\n< a.1 104.00 " + rest;
        let pod = format!("{OLD}-kserve-7f9-x2x.0a0a");
        for cut in [
            format!("18 200 {pod} 31 0 0\n"),
            format!("0 200 {pod} 199 1 0\n"),
            format!("0 200 {pod} - 0 0\n"),
            format!("0 200 {pod} 200 1 1\n"),
            format!("28 200 {pod} 200 1 0\n"),
        ] {
            let tally = read(105.0, &ends(&cut)).tally(&both());
            assert_eq!((tally.cut(), tally.lost(), tally.whole()), (1, 0, 3));
            assert_eq!(tally.by[OLD].cut, 1, "{cut}");
            let wrong = wrong(105.0, &ends(&cut));
            assert!(wrong.starts_with("the answer to a.1, asked 1 s after"));
            assert!(wrong.contains("was cut") && wrong.ends_with(": gone"));
        }
        for lost in ["7 000 - - 0 0\n", "0 503 - - 0 0\n", "28 - - - 0 0\n"] {
            let tally = read(105.0, &ends(lost)).tally(&both());
            assert_eq!((tally.cut(), tally.lost(), tally.whole()), (0, 1, 3));
            assert_eq!(tally.by[NOBODY].lost, 1, "{lost}");
            assert!(wrong(105.0, &ends(lost)).starts_with("nobody answered a.1"));
        }
    }

    /// One that was sent and never ended is under way, and lost after a time.
    #[test]
    fn a_request_that_never_ends_is_lost() {
        let lines = steady(80) + "> a.1 104.00 200\n";
        let early = read(150.0, &lines).tally(&both());
        assert_eq!((early.sent, early.under_way, early.lost()), (81, 1, 0));
        let late = read(180.0, &lines).tally(&both());
        assert_eq!((late.sent, late.under_way, late.lost()), (81, 0, 1));
        assert!(wrong(180.0, &lines).contains("a.1, asked 4 s after the first request, never"));
    }

    /// A version that nobody let in, a pod without a version, and no pod.
    #[test]
    fn an_answer_of_somebody_else_is_wrong() {
        let lines = steady(3) + &answer("a.1", 101.0, 105.0, NEW);
        let journal = read(106.0, &lines);
        assert!(journal.wrong(&both()).is_empty());
        let alone = journal.wrong(&[of(OLD)]).join("\n");
        assert!(alone.contains("was answered by a pod of no version"));
        // The name of one version may begin with that of another.
        let longer = [of(OLD), of("answers-bbbb")];
        assert_eq!(journal.wrong(&longer).len(), 1);
        let unnamed = steady(3) + "> a.1 101.00 200\n< a.1 105.00 0 200 - 200 1 0\n";
        assert!(wrong(106.0, &unnamed).contains("was answered by nobody"));
    }

    /// A pod of the right name that serves the files of the other version, or
    /// does not say which.
    #[test]
    fn a_version_that_serves_other_files_is_wrong() {
        let lines = steady(3) + &answer("a.1", 101.0, 105.0, NEW);
        for other in [".0a0a", ""] {
            let said = wrong(106.0, &lines.replace(".1b1b", other));
            assert!(said.starts_with("a.1 was answered by"), "{said}");
            assert!(said.contains("which serves the weights"), "{said}");
        }
    }

    /// A version that went away may not answer before it is let in again, also
    /// when it answered callers before.
    #[test]
    fn a_version_that_went_away_may_not_answer() {
        let lines = steady(3) + &answer("a.1", 101.0, 105.0, NEW);
        let mut journal = read(106.0, &lines);
        assert_eq!(journal.wrong(&both()), Vec::<String>::new());
        let mut at = |now: f64, does: fn(&mut Journal, &str)| {
            journal.now = now;
            does(&mut journal, NEW);
            journal.now = 106.0;
            journal.wrong(&both()).join("\n")
        };
        let said = at(100.5, Journal::goes_away);
        assert!(said.starts_with("a.1, asked "), "{said}");
        assert_eq!(at(100.9, Journal::comes_back), "");
    }

    /// Once nobody asks any more, the long answers end long after the short
    /// ones, and nothing is wrong. Until then a gap counts, up to the stop.
    #[test]
    fn the_gap_is_judged_up_to_the_stop() {
        let long = "> long1.1 107.50 880\n";
        let end = format!("< long1.1 125.30 0 200 {OLD}-kserve-7f9-x2x.0a0a 880 1 0\n");
        let stopped = |at: f64, now: f64, lines: &str| {
            let mut journal = read(now, lines);
            journal.stopped = Some(at);
            journal
        };
        let lines = steady(5) + long;
        // The last short one ended at 108.2, and the long one 17.1 s later.
        for (now, lines) in [(124.0, lines.clone()), (127.0, lines.clone() + &end)] {
            assert!(!read(now, &lines).wrong(&both()).is_empty());
            let journal = stopped(109.0, now, &lines);
            assert_eq!(journal.wrong(&both()), Vec::<String>::new());
            let tally = journal.tally(&both());
            assert!((tally.gap.long - 4.2).abs() < 0.01, "{tally:?}");
        }
        // It still has to end.
        let never = stopped(109.0, 190.0, &lines).wrong(&both()).join("\n");
        assert!(never.contains("long1.1") && never.contains("never ended"));
        // An outage right before the stop is one, and so is a pause.
        let late = stopped(119.0, 127.0, &(lines + &end)).wrong(&both());
        assert_eq!(late.len(), 1, "{late:?}");
        assert!(late[0].starts_with("for 10.80 s no answer came"));
        let paused = stopped(119.0, 120.0, &steady(5)).wrong(&both());
        assert_eq!(paused.len(), 2, "{paused:?}");
    }

    /// The script itself, in this machine's shell and with a curl that answers
    /// at once: whoever starts it gets its end while the shells ask on, and
    /// what they write is read as whole answers.
    #[test]
    fn the_shells_ask_on_after_the_script_that_starts_them() {
        const CURL: &str = r#"curl() {
  while [ "$1" != -o ]; do shift; done
  printf 'data: {"usage":{"completion_tokens":200}}\n\ndata: [DONE]\n' > "$2"
  printf 200 > "${2%.body}.said"
  printf answers-aaaa1111-kserve-7f9-x2x.0a0a > "${2%.body}.pod"
}
{ sleep 8; echo > stop; } < /dev/null > /dev/null 2>&1 &
"#;
        let dir = tempfile::tempdir().expect("a folder");
        let of = |name: &str| dir.path().join(name);
        std::fs::write(of("uptime"), "100.00 1.00\n").expect("the uptime");
        let script = ASK
            .replace("/tmp/asks", &dir.path().display().to_string())
            .replace("/proc/uptime", &of("uptime").display().to_string());
        let (start, rest) = script.split_once('\n').expect("a first line");
        let script = format!("{start}\n{CURL}{rest}");
        let began = std::time::Instant::now();
        let out = std::process::Command::new("sh")
            .args(["-c", &script, "caller", "url", "class", "body"])
            .args(["200", "0.00 0.10", "short"])
            .output()
            .expect("a shell");
        assert!(out.status.success(), "{out:?}");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "it was waited for"
        );
        std::thread::sleep(Duration::from_secs(1));
        std::fs::write(of("stop"), "").expect("the stop");
        std::thread::sleep(Duration::from_secs(1));
        let lines = std::fs::read_to_string(of("journal")).expect("a journal");
        let journal = read(101.0, &lines);
        let tally = journal.tally(&both());
        assert!(tally.sent >= 4 && tally.whole() == tally.sent, "{lines}");
        assert!(lines.contains("> short1.1 100.00 200\n") && lines.contains("< short2.1 "));
        assert_eq!(journal.wrong(&both()), Vec::<String>::new());
    }

    #[test]
    fn the_shells_of_a_kind_are_spread_over_one_answer() {
        assert_eq!(starts(3, 880), "0.00 6.00 12.00");
        assert_eq!(starts(5, 200), "0.00 0.88 1.76 2.64 3.52");
        assert!(ASK.contains(&format!("sleep {REST}\n")));
    }

    /// Nobody was answered for a while, though each request had its answer in
    /// time: first since nothing was asked, then while something was.
    #[test]
    fn a_pause_in_asking_hides_no_outage() {
        let after = answer("a.1", 130.0, 134.2, OLD);
        let paused = steady(5) + &after;
        let tally = read(135.0, &paused).tally(&both());
        assert!((tally.silent.long - 21.8).abs() < 0.01, "{tally:?}");
        assert!((tally.gap.long - 26.0).abs() < 0.01, "{tally:?}");
        let said = wrong(135.0, &paused);
        assert!(said.contains("for 26.00 s no answer came to its end, from 8 s"));
        assert!(said.contains("for 21.80 s nothing was asked, from 8 s"));
        // And one that lasts: the last answer ended at 108.2.
        let lasting = steady(5) + "> a.1 108.00 200\n";
        assert!(wrong(118.0, &lasting).is_empty());
        let said = wrong(121.0, &lasting);
        assert!(said.contains("for 12.80 s no answer came to its end"));
        assert!(!said.contains("nothing was asked"), "{said}");
        // Before the first answer too.
        assert!(wrong(120.0, "> a.1 100.00 200\n").contains("for 20.00 s no answer"));
    }

    #[test]
    fn an_answer_that_waited_is_late() {
        let lines = steady(20) + &answer("a.1", 101.0, 115.0, OLD);
        assert!(wrong(121.0, &lines).is_empty(), "9.8 s over");
        let lines = steady(20) + &answer("a.1", 101.0, 115.4, OLD);
        assert!(wrong(121.0, &lines).contains("took 14.40 s for 200 tokens, 10.20 s more"));
    }

    /// A look may end in the middle of a line, and the next goes on there.
    #[test]
    fn a_line_that_is_being_written_is_read_later() {
        let lines = steady(2);
        for at in 0..=lines.len() {
            let mut journal = read(110.0, &lines[..at]);
            let rest = &lines[journal.read..];
            journal.take(&format!("111.00\n{rest}")).expect("the rest");
            assert_eq!(journal.read, lines.len());
            assert_eq!(journal.tally(&both()).whole(), 2);
        }
        assert!(Journal::default().take("").is_err());
        assert!(Journal::default().take("1.0\nnot a line\n").is_err());
        assert!(
            Journal::default()
                .take("1.0\n< a.1 5.0 0 200 p 1 1 0\n")
                .is_err()
        );
    }

    #[test]
    fn answers_are_told_by_when_they_were_asked() {
        let lines = steady(4) + &answer("a.1", 103.5, 107.7, NEW);
        let journal = read(108.0, &lines);
        let since = journal.answers_since(102.0, &both());
        assert_eq!(since, [(OLD.to_owned(), 2), (NEW.to_owned(), 1)].into());
        assert_eq!(journal.last_asked_of(OLD), Some(103.0));
        // All four of the old one were under way at 103, and ended by 107.2.
        let (n, later) = journal.ended_after_the_last(OLD);
        assert_eq!(n, 4);
        assert!((later - 4.2).abs() < 0.01, "{later}");
        assert_eq!(journal.ended_after_the_last(NEW).0, 1);
        assert_eq!(journal.ended_after_the_last("answers-cccc3333").0, 0);
        assert_eq!(journal.last_asked_of("answers-cccc3333"), None);
    }

    /// Of 160 answers, a door that sends a quarter where it is to send half is
    /// told from a right one.
    #[test]
    fn a_share_follows_the_weight() {
        assert!(is_share(80, 160, 50) && is_share(60, 160, 50) && is_share(100, 160, 50));
        assert!(!is_share(40, 160, 50) && !is_share(51, 160, 50) && !is_share(120, 160, 50));
        assert!(!is_share(160, 160, 50) && !is_share(0, 160, 50));
        assert!(is_share(0, 60, 0) && !is_share(1, 60, 0));
        assert!(is_share(60, 60, 100) && !is_share(59, 60, 100));
    }

    /// The times that an answer is held to are those of the simulated server,
    /// and the longest request fits into what the model takes.
    #[test]
    fn the_times_are_the_simulated_servers() {
        let vllm = include_str!("../../../cluster/models-engine/vllm");
        assert!(vllm.contains("--time-to-first-token 200ms --inter-token-latency 20ms "));
        // The servers take 1,024 tokens, and the question has a few of them.
        let most = ASKERS.iter().map(|(_, tokens)| *tokens).max();
        assert!(most.is_some_and(|tokens| tokens < 1_000));
        assert_eq!(ASKERS.iter().map(|(shells, _)| shells).sum::<usize>(), 8);
        assert!(vllm.contains("--max-num-seqs 8 "));
    }
}
