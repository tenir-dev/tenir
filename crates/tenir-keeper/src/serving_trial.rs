// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An accepted agent is tried before it serves its callers.
//!
//! Every first placement of an agent carries the mark `trying` in its entry
//! ([`tenir_record::platform::PlacedAgent::trying`]): the entry is the
//! accepted file, at its accepted size, with its accepted reach and model,
//! but its file lists the team's trial account alone as its caller, so the
//! session driver refuses every other caller on every route. The change
//! that places it is the change that places an agent, of the same class and
//! with the same approval, and the gate refuses a first placement without
//! the mark.
//!
//! Once the door serves the entry and the team's driver has had time to read
//! its file, the keeper tries it with the trial's own Job and table
//! ([`crate::agent_trial`]), through the candidate route, under the team's
//! trial account and the guard on the keeper's right. Its Job is labelled
//! with the number of the change that placed the entry, as a declaration's
//! trial is with its pull request's. What the trial comes to:
//!
//! - **The agent's own 200**, with or without a measured start: Tenir lets
//!   the callers in by a change of its own, which takes the mark off the
//!   entry and nothing else, and which it merges alone, never behind main:
//!   the gate checks that only the mark went and that the entry is the
//!   accepted file. One that the accepted file no longer matches is closed,
//!   and the new file is placed over the marked entry and tried.
//! - **A session that never came up**, the first time: no refusal, since the
//!   image's first pull on a worker can take longer than the wakeup probe
//!   allows. The trial runs again, after the pause a trial that tells
//!   nothing has; only a second such trial in a row refuses.
//! - **One of the trial's two refusals**: the agent stays placed and serves
//!   nobody, holding its share of the worker pool. Its status says why, in
//!   the refusal's own words, and so does one comment on the pull request
//!   that brought its file, and ops are told once. No decision is opened:
//!   no answer of ops' mends an image. A refusal is never for good: the
//!   agent is tried again by itself once a day ([`TRIED_AGAIN_AFTER`]),
//!   counted from the refusal that its comment records, and at once when
//!   an accepted change of it is placed over its entry. Its file taken away,
//!   Tenir takes it off at once.
//! - **A trial that tells nothing**, or one that could not run: no pass.
//!   The keeper tries again at times counted from the merge of the change
//!   that placed the entry, after pauses that double from [`FIRST_PAUSE`]
//!   up to [`PAUSE_CAP`], says in the status what the last trial saw and
//!   when the next runs, and tells ops once [`TOLD_AFTER`] after that merge.
//!   A keeper that restarts counts from the same merge.
//!
//! An entry placed before this release carries no mark, and serves as it
//! did: nothing of this touches it.
//!
//! A new version of an agent that serves is placed beside it, as its next
//! version, and tried the same way. Once its trial passes, an agent with
//! scenarios proves it before new sessions get it: one proof's Job, as for
//! the version that serves, runs each scenario in fresh sessions of the new
//! version through its candidate route, and its verdict is written under
//! the new version's own stem by a change Tenir merges alone, before the
//! switch. Only a verdict that keeps it, of its placement and of the
//! template it would serve with, opens the switch; a failed one leaves it
//! beside, serving nobody, said in the status and once on the pull request
//! that brought the change, and it is proven again by itself a day later;
//! a proof that decides nothing writes no verdict and runs again after the
//! proof's own pauses. An agent with no scenario is switched once its trial
//! passes.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_githost::{ChangeRef, GitHost, NewChange, Revision, State};
use tenir_record::Snapshot;
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;

use crate::agent_trial::{self, Size, Verdict};
use crate::branch::Branch;
use crate::declare::Declaration;
use crate::execute::Checker;
use crate::trial::{AgentRun, Trials};
use crate::{Error, Keeper, RecordSource, Status, execute, materialise};

/// The first pause before an agent tried before it serves is tried again,
/// after a trial that told nothing. Each pause after it is twice as long,
/// up to [`PAUSE_CAP`].
pub const FIRST_PAUSE: Duration = Duration::from_secs(60);

/// The longest pause between two trials of an agent tried before it serves:
/// 1, 2, 4, 8 and 16 minutes, then every 30.
pub const PAUSE_CAP: Duration = Duration::from_secs(30 * 60);

/// How long after the merge of the change that placed an agent its trials
/// may tell nothing before ops are told, once.
pub const TOLD_AFTER: Duration = Duration::from_secs(60 * 60);

/// How long after a refusal before it serves an agent is tried again by
/// itself: a day.
pub const TRIED_AGAIN_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// What a placement change says of an agent placed to be tried before it
/// serves.
pub const PLACED_WORDS: &str = "It is tried before it serves: its file lists only the team's trial account as its caller, so the team's session driver refuses every other caller on every route, until the keeper's trial of it through the door's candidate route passes, and Tenir lets its callers in by a change of its own.";

/// The first words of the status of an agent tried before it serves.
pub const NOT_SERVING: &str = "it is placed, and serves no caller yet";

/// What the keeper says of an agent tried before it serves while the door
/// does not serve it yet, or its driver has not had time to read its file.
pub const TRIED_ONCE_SERVED: &str = "it waits for the door to serve it and its team's session driver to have had time to read its file, and its trial before it serves runs then";

/// The first words of the status of an agent whose trial before it serves
/// runs, after [`NOT_SERVING`]: what a reader such as the suite waits for,
/// and no other status says.
pub const BEING_TRIED: &str = "it is tried before it serves, at its accepted size";

/// The first words of the status of an agent whose trial refused its image.
pub const REFUSED: &str =
    "it is placed, and serves no caller: its trial before it serves refused the image";

/// What a refusal before serving says of a session that never came up, in
/// the place of what a refusal before the card says: it was the second
/// trial in a row, which may have landed on another worker of the pool that
/// pulled the image again, so the image's pull is not ruled out, and the
/// agent is tried again a day later.
pub const PULL_RULED_OUT: &str = "That time may include the image's pull on that worker, which Tenir cannot tell apart from its start: this was the second trial in a row whose session never came up, which may have run on another worker that pulled the image again, so Tenir tries it again by itself a day later.";

/// What the status says of a first trial whose session never came up,
/// which tells nothing.
pub const FIRST_NEVER_CAME_UP: &str = "a first trial whose session never came up refuses nothing, since the image's first pull on a worker can take longer than the wakeup probe allows: a second trial decides, on the same worker with the image there or on another one";

/// What a refused agent's owner can do, and what stays meanwhile, said
/// under a refusal before serving: `next` is when Tenir tries it again by
/// itself.
pub fn what_next(next: &Timestamp) -> String {
    format!(
        "Meanwhile the agent stays placed and serves nobody: the team's session driver refuses every caller but the trial's, and the agent holds its share of the worker pool. Tenir tries it again by itself once a day, next at {next}, and at once when an accepted change of it is placed over its entry. To mend it, change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, and answers 200 on its ready path within the wakeup probe's 30 seconds of starting, and have the change of the workload's file accepted: Tenir places it over the entry and tries it before it serves. Or take the workload's file away, and Tenir takes the agent off at once. No decision is opened: no answer of ops' mends an image."
    )
}

/// What the keeper says of an agent tried before it serves whose placing
/// change it cannot find, `looked` being what it looked for.
pub fn unplaced_words(looked: &str) -> String {
    format!(
        "Tenir cannot find the change that placed it, {looked}, whose number its trial's Job would carry, so it is not tried and lets no caller in: its entry came onto main some other way, such as a merge round the gate. Take its workload file away, and Tenir takes it off; or accept a change of it, and Tenir places it again and tries it"
    )
}

/// What the status of an agent says while its new version, `next`, placed
/// beside its version `serving`, serves nobody: the first words of every
/// status of a next version's trial, which a reader such as the suite
/// waits on.
pub fn next_not_serving(serving: &str, next: &str) -> String {
    format!("it serves on its version {serving}, and its new version {next}, {BESIDE_NOT_SERVING}")
}

/// What [`next_not_serving`] says of the next version itself.
pub const BESIDE_NOT_SERVING: &str = "placed beside it, serves no caller yet";

/// How the title of every change that gives new sessions an agent's next
/// version starts.
const SWITCH_TITLE_START: &str = "Give new sessions of ";

/// The title of the change that gives new sessions an agent's next
/// version, which passed its trial.
pub fn switch_title(workload: &WorkloadRef, version: &str, cluster: &tenir_record::Name) -> String {
    format!("Give new sessions of {workload} its new version {version} on {cluster}")
}

/// What the change that gives new sessions an agent's next version says:
/// `proven` is what its proof's entry says, when the agent has scenarios.
pub fn switch_body(
    workload: &WorkloadRef,
    version: &str,
    serving: &str,
    proven: Option<&str>,
) -> String {
    let proven = proven
        .map(|words| format!(" Its scenarios then proved it, each run in a fresh session of {version} through the same route, in the entry that main holds: {words}."))
        .unwrap_or_default();
    format!(
        "The trial of `{workload}`'s new version {version}, placed beside its version {serving}, passed: through the door's candidate route, at its accepted size, its ready path answered 200.{proven} Tenir makes {version} the version new sessions get, and nothing else changes: {serving} joins the earlier versions, and every session on it stays on it, until it ends or expires, or moves at its next suspend if {version} is marked to move everyone. Once Agent Substrate holds no actor on {serving}'s template, Tenir drops it. The gate checks that only this moves and that the entry is the accepted file, whose new version was placed beside with the charter's approval: this change is Tenir's own."
    )
}

/// What the status of an agent says after [`next_not_serving`] while its
/// next version, whose trial passed, is proven by the agent's scenarios,
/// each run in a fresh session of it through its candidate route, before
/// new sessions get it: the first words of every such status, which a
/// reader such as the suite waits on.
pub const PROVEN_FIRST: &str =
    "its trial passed, and its scenarios prove it before new sessions get it";

/// What the status of an agent says after [`next_not_serving`] once the
/// agent's scenarios failed its next version: what follows is the verdict,
/// in the words of [`crate::agent_proof::FAILED`].
pub const PROOF_FAILED_BESIDE: &str = "its trial passed, and new sessions do not get it";

/// What a next version's owner can do once the agent's scenarios failed it,
/// and what stays meanwhile: `next` is when Tenir proves it again by itself.
/// `sessions` is how many sessions each try opens at most.
pub fn proof_what_next(serving: &str, next: &Timestamp, sessions: u32) -> String {
    format!(
        "Meanwhile the agent's version {serving} serves every caller as before, with its own verdict, and the new version stays beside it, serving nobody. Tenir proves it again by itself once a day, next at {next}, and tries and proves at once an accepted change of the agent placed over it; {}. The team is told of this failure once, not at each try. To mend it, change the agent so that its scenarios pass, and have the change accepted. Or accept the agent's form of {serving} again, and Tenir takes the new version off. No decision is opened: no answer of ops' mends an agent.",
        try_costs(sessions, "the new version")
    )
}

/// What each try of a proof costs, `sessions` being how many sessions it
/// opens at most, of the version `of`: said when a new version's proof
/// failed and when a proof keeps telling nothing.
pub fn try_costs(sessions: u32, of: &str) -> String {
    format!(
        "each try opens up to {sessions} sessions of {of}, one at a time, which take room from the agent's `atOnce` beside its callers' sessions, so the session driver may suspend a caller's quietest session or refuse a caller's new one for room, and an agent that calls a model spends its tokens in each"
    )
}

/// What a refused next version's owner can do, and what stays meanwhile:
/// `next` is when Tenir tries it again by itself.
pub fn next_what_next(serving: &str, next: &Timestamp) -> String {
    format!(
        "Meanwhile the agent's version {serving} serves every caller as before, and the new version stays beside it, serving nobody. Tenir tries it again by itself once a day, next at {next}, and at once when an accepted change of the agent is placed over it. To mend it, change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, and answers 200 on its ready path within the wakeup probe's 30 seconds of starting, and have the change of the workload's file accepted. Or accept the agent's form of {serving} again, and Tenir takes the new version off. No decision is opened: no answer of ops' mends an image."
    )
}

/// The title of the change that lets an agent's callers in.
pub fn let_in_title(workload: &WorkloadRef, cluster: &tenir_record::Name) -> String {
    format!("Let the callers of {workload} in on {cluster}")
}

/// The title of the change that takes off an agent that never served.
pub fn take_off_title(workload: &WorkloadRef, cluster: &tenir_record::Name) -> String {
    format!("Take {workload} off {cluster}")
}

/// What the change that lets an agent's callers in says.
pub fn let_in_body(workload: &WorkloadRef) -> String {
    format!(
        "The trial of `{workload}`, placed to be tried before it serves, passed: through the door's candidate route, at its accepted size, its ready path answered 200. Tenir takes the mark `trying` off its entry, and nothing else, so its file lists its callers again and the team's session driver admits them. The gate checks that only the mark goes and that the entry is the accepted file, which was placed with the charter's approval: this change is Tenir's own, whatever the charter asks for a placement."
    )
}

/// What the status says of an agent whose trial passed, while the change
/// that lets its callers in is open.
pub fn passed_words(number: u64) -> String {
    format!(
        "{NOT_SERVING}: its trial passed, and Tenir lets its callers in in #{number}, a change of its own that it merges alone"
    )
}

/// The status of an agent whose trial refused its image, with the
/// refusal's own words and when it is tried again.
pub fn refused_words(why: &str, next: &Timestamp) -> String {
    format!(
        "{REFUSED}: {}; it holds its share of the worker pool, and Tenir tries it again by itself at {next}, and at once when an accepted change of it is placed over its entry",
        why.trim_end_matches('.')
    )
}

/// What the comment says when Tenir could not find with certainty the pull
/// request that brought the agent's file.
pub const NO_DECLARATION_FOUND: &str = "Tenir could not find with certainty the pull request that brought this agent's file to main, so it says this on the change that placed it.";

/// The pause before trial `tries + 1`, after `tries` trials that told
/// nothing: [`FIRST_PAUSE`] doubled for each, at most [`PAUSE_CAP`], with
/// `first` and `cap` in the place of those.
pub fn pause(tries: u32, first: Duration, cap: Duration) -> Duration {
    let doubled = first.saturating_mul(1u32 << tries.saturating_sub(1).min(16));
    doubled.min(cap)
}

/// The time of the next trial after `now` of an entry whose placing change
/// merged at `placed`: the trials run at `placed`, then after each pause of
/// [`pause`] in turn, so the times do not hang on what a keeper remembers.
/// The count of the trials that time is after, and the time.
pub fn next_trial(
    placed: &Timestamp,
    now: &Timestamp,
    first: Duration,
    cap: Duration,
) -> (u32, Timestamp) {
    let first = first.max(Duration::from_secs(1));
    let mut at = placed.as_jiff().as_second();
    let now = now.as_jiff().as_second();
    let mut tries = 0u32;
    while at <= now {
        tries += 1;
        let step = i64::try_from(pause(tries, first, cap).as_secs()).unwrap_or(i64::MAX);
        if pause(tries, first, cap) >= cap && at.saturating_add(step) <= now {
            // The rest at the cap, at once.
            let left = (now - at) / step.max(1) + 1;
            at = at.saturating_add(left.saturating_mul(step));
            tries = tries.saturating_add(u32::try_from(left).unwrap_or(u32::MAX) - 1);
            break;
        }
        at = at.saturating_add(step);
    }
    (tries, seconds_at(at))
}

/// The timestamp `seconds` after the epoch.
fn seconds_at(seconds: i64) -> Timestamp {
    jiff::Timestamp::from_second(seconds)
        .ok()
        .and_then(|t| Timestamp::parse(&t.to_string()).ok())
        .unwrap_or_else(crate::now)
}

/// `at` moved on by `by`.
fn later(at: &Timestamp, by: Duration) -> Timestamp {
    seconds_at(
        at.as_jiff()
            .as_second()
            .saturating_add(i64::try_from(by.as_secs()).unwrap_or(i64::MAX)),
    )
}

/// Whether `at`, moved on by `by`, is past `now`.
fn past(at: &Timestamp, by: Duration, now: &Timestamp) -> bool {
    later(at, by).as_jiff() <= now.as_jiff()
}

/// The mark of the comment that records a refusal of an entry, by its hash,
/// with when it was refused.
fn refused_mark(hash: &str, at: &Timestamp) -> String {
    format!("<!-- tenir:serving-trial refused {hash} {at} -->")
}

/// The start of every refusal mark of an entry.
fn refused_mark_of(hash: &str) -> String {
    format!("<!-- tenir:serving-trial refused {hash} ")
}

/// When the refusal that `body` records of the entry `hash` was made, and
/// what it said, if it records one.
fn refused_in(body: &str, hash: &str) -> Option<(String, Timestamp)> {
    let mark = refused_mark_of(hash);
    let rest = body.lines().find_map(|l| l.trim().strip_prefix(&mark))?;
    let at = Timestamp::parse(rest.strip_suffix(" -->")?.trim()).ok()?;
    let said = body.split("\n\n").nth(1)?.to_owned();
    Some((said, at))
}

/// The latest refusal of the entry `hash` that the comments of Tenir's,
/// those whose author `by_bot` takes, record, and that is not dated after
/// `now`: a mark dated later would hold the daily trial off, and no
/// refusal of Tenir's is made in the future.
fn standing_refusal(
    comments: &[tenir_githost::Comment],
    by_bot: &dyn Fn(&str) -> bool,
    hash: &str,
    now: &Timestamp,
) -> Option<(String, Timestamp)> {
    comments
        .iter()
        .rev()
        .filter(|c| by_bot(&c.author))
        .filter_map(|c| refused_in(&c.body, hash))
        .find(|(_, at)| at.as_jiff() <= now.as_jiff())
}

/// The branch of the change that lets an entry's callers in.
fn let_in_branch(prefix: &str, entry: &PlacedAgent, hash: &str) -> String {
    format!(
        "{prefix}serve/{}/{}-{hash}",
        entry.workload.team, entry.workload.name
    )
}

/// Whether `branch` is one of the changes that let an agent's callers in.
pub(crate) fn is_let_in(prefix: &str, branch: &str) -> bool {
    branch
        .strip_prefix(prefix)
        .is_some_and(|b| b.starts_with("serve/"))
        || crate::versions::is_drop(prefix, branch)
}

/// The branch of the change that takes off an agent that never served.
fn take_off_branch(prefix: &str, entry: &PlacedAgent, hash: &str) -> String {
    format!(
        "{prefix}take-off/{}/{}-{hash}",
        entry.workload.team, entry.workload.name
    )
}

/// The change that placed `entry`, whose file is `file`: the change that
/// placed it again over an entry tried before it serves, or its first
/// placement; for a version that serves new sessions since its switch, the
/// change that placed it beside the version that served then, whose number
/// its proof before the switch names. Its number, which the trial's Job is
/// labelled with, and when it merged, which the trials' times count from.
pub(crate) async fn placement<H: GitHost + Sync>(
    host: &H,
    prefix: &str,
    entry: &PlacedAgent,
    file: &Workload,
) -> Option<(u64, Option<Timestamp>)> {
    // A switch changes nothing of the version but the earlier ones beside
    // it: as it was placed beside, it had none, and no next version.
    let beside = (!entry.earlier.is_empty()).then(|| PlacedAgent {
        earlier: Vec::new(),
        next: None,
        ..entry.clone()
    });
    for branch in std::iter::once(materialise::again_branch(prefix, entry))
        .chain(beside.map(|b| materialise::again_branch(prefix, &b)))
        .chain(std::iter::once(materialise::branch(
            prefix,
            &entry.workload,
            file,
        )))
    {
        if let Ok(Some(found)) = host.find_change(&branch).await
            && found.state == State::Merged
        {
            return Some((found.change.number, found.merged_at));
        }
    }
    None
}

/// What a declaration is to the trial's Jobs: the team, and the number they
/// are labelled with.
fn as_declaration(entry: &PlacedAgent, number: u64) -> Declaration {
    Declaration {
        change: ChangeRef {
            number,
            branch: String::new(),
        },
        workload: entry.workload.clone(),
        author: String::new(),
        head: Revision(String::new()),
        image: entry.image.to_string(),
        declared: entry.form(),
    }
}

/// Ends the trial's Job of `placed`, an agent tried before it serves, before
/// anything is placed over it: its sessions are the trial's alone.
pub(crate) async fn end_trial<H: GitHost + Sync>(
    host: &H,
    trials: &dyn Trials,
    prefix: &str,
    placed: &PlacedAgent,
    file: &Workload,
) {
    let form = placed.form();
    let file = if Some(&placed.image) == file.image.as_ref() {
        file
    } else {
        &form
    };
    if let Some((number, _)) = placement(host, prefix, placed, file).await {
        trials.end_agent_trial(&placed.workload.team, number).await;
    }
}

/// The trials that told nothing, as this keeper saw them.
#[derive(Debug, Clone)]
struct Nothing {
    /// How many trials since the placement's merge, by the times of
    /// [`next_trial`].
    tries: u32,
    next: Timestamp,
    last: String,
}

/// What this keeper knows of one entry tried before it serves.
#[derive(Debug, Clone, Default)]
struct Entry {
    hash: String,
    /// The change that placed it, and when that merged.
    placed: Option<(u64, Timestamp)>,
    /// Whether the comments that may record its refusal were read.
    read_back: bool,
    started: Option<Timestamp>,
    nothing: Option<Nothing>,
    /// How many trials in a row found that its session never came up.
    never_came_up: u32,
    /// Its last refusal: what it said, and when.
    refused: Option<(String, Timestamp)>,
    /// Whether its refusal is said on a pull request, and to ops.
    told_refused: bool,
    /// What ops were told of trials that tell nothing, or why not.
    told_nothing: Option<String>,
    /// What ops were told, or why not, of a placing change not found.
    told_unplaced: Option<String>,
    passed: bool,
    /// The template the trial ran on, as the agent's file named it when
    /// its Job started: a pass counts for that template alone.
    tried_template: Option<String>,
    /// Whether its trial's Job was ended, before a change over it.
    ended: bool,
}

/// What is tried before it serves: an accepted agent's entry placed with
/// the mark `trying`, or the next version placed beside an agent that
/// serves.
#[derive(Clone, Copy)]
struct Tried<'a> {
    /// The agent's entry on the platform.
    agent: &'a PlacedAgent,
    /// What is tried: the agent's entry itself, or its next version's.
    entry: &'a PlacedAgent,
}

impl Tried<'_> {
    fn beside(&self) -> bool {
        !std::ptr::eq(self.agent, self.entry)
    }

    fn name(e: &PlacedAgent) -> String {
        e.version_name().map(|n| n.to_string()).unwrap_or_default()
    }

    /// The first words of what its status says while it serves nobody.
    fn not_serving(&self) -> String {
        if self.beside() {
            next_not_serving(&Self::name(self.agent), &Self::name(self.entry))
        } else {
            NOT_SERVING.to_owned()
        }
    }

    /// What its status says once its trial refused it.
    fn refused_words(&self, why: &str, next: &Timestamp) -> String {
        if self.beside() {
            format!(
                "{}: its trial before it serves refused the image: {}; Tenir tries it again by itself at {next}, and at once when an accepted change of the agent is placed over it",
                self.not_serving(),
                why.trim_end_matches('.')
            )
        } else {
            refused_words(why, next)
        }
    }

    /// What its status says once its trial passed, while the change it
    /// leads to is open.
    fn passed_words(&self, number: u64) -> String {
        if self.beside() {
            format!(
                "{}: its trial passed, and Tenir gives it to new sessions in #{number}, a change of its own that it merges alone",
                self.not_serving()
            )
        } else {
            passed_words(number)
        }
    }

    /// What the change it leads to once it passed does.
    fn leads_to(&self) -> &'static str {
        if self.beside() {
            "gives it to new sessions"
        } else {
            "lets its callers in"
        }
    }
}

/// What the proof of a next version, between its trial's pass and its
/// switch, leaves.
enum Beside {
    /// The switch follows: the agent's scenarios kept the version, with what
    /// their entry says; or the agent has none, or this keeper runs no
    /// proof, and the switch follows the trial.
    Proven(Option<String>),
    /// The switch waits; the change this step opened or merged, if any.
    Holds(Option<Status>),
}

/// What this keeper knows of the agents tried before they serve, in
/// memory: a restart empties it, reads a refusal back from its comment and
/// counts the times of the trials from the record.
#[derive(Debug, Default)]
pub struct Serving {
    by: BTreeMap<WorkloadRef, Entry>,
    /// The holds of a version said on their pull request, or found said
    /// there, by their mark's key: none is read or said again.
    pub(crate) held_said: std::collections::BTreeSet<String>,
}

/// What the step found, besides a change it opened: the status of each
/// agent tried before it serves, and whether one waits on the door.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub said: BTreeMap<WorkloadRef, String>,
    /// A status that keeps the keeper from idling while a trial is under
    /// way or waits to run again.
    pub waits: Option<Status>,
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Moves each agent tried before it serves one step: its trial, the
    /// change that lets its callers in, or the change that takes it off.
    /// One change at a time.
    pub(crate) async fn serving_trials(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        found: &mut Found,
    ) -> Result<Option<Status>, Error> {
        let trying: Vec<Tried<'_>> = platform
            .agents
            .iter()
            .filter_map(|a| {
                if a.trying {
                    Some(Tried { agent: a, entry: a })
                } else {
                    a.next.as_deref().map(|next| Tried {
                        agent: a,
                        entry: next,
                    })
                }
            })
            .collect();
        if let Ok(mut serving) = self.serving_trial.lock() {
            serving
                .by
                .retain(|w, _| trying.iter().any(|t| &t.agent.workload == w));
        }
        for tried in trying {
            if let Some(status) = self
                .serving_trial(record, platform, trials, tried, found)
                .await?
            {
                return Ok(Some(status));
            }
        }
        Ok(None)
    }

    fn known(&self, w: &WorkloadRef, hash: &str) -> Entry {
        self.serving_trial
            .lock()
            .ok()
            .and_then(|s| s.by.get(w).filter(|e| e.hash == hash).cloned())
            .unwrap_or_else(|| Entry {
                hash: hash.to_owned(),
                ..Entry::default()
            })
    }

    fn keep(&self, w: &WorkloadRef, entry: Entry) {
        if let Ok(mut serving) = self.serving_trial.lock() {
            serving.by.insert(w.clone(), entry);
        }
    }

    /// Closes `open`, a change of Tenir's that lets an agent's callers in,
    /// with Tenir's own mark, saying why.
    async fn close_let_in(
        &self,
        open: &tenir_githost::ChangeStatus,
        why: &str,
    ) -> Result<(), Error> {
        self.host
            .comment(
                &open.change,
                &format!("{}: {why}", crate::branch::CLOSED_BY_TENIR),
            )
            .await?;
        self.host.close_change(&open.change).await?;
        self.forget_open();
        Ok(())
    }

    /// A change of Tenir's that lets an agent's callers in, about to merge:
    /// whether it must not, since main moved past it. Tenir closes it, with
    /// its own mark, and the next tick opens it again from main, if the
    /// record still leads to it.
    pub(crate) async fn let_in_behind(
        &self,
        change: &tenir_githost::ChangeStatus,
    ) -> Result<bool, Error> {
        if !is_let_in(&self.branch_prefix, &change.change.branch)
            || !self.host.behind(&change.head).await?
        {
            return Ok(false);
        }
        let why = if crate::versions::is_drop(&self.branch_prefix, &change.change.branch) {
            "main moved past it, and a change that drops an agent's earlier version merges only on main as it is: Tenir opens it again from main if no session is still on that version"
        } else if change.title.starts_with(SWITCH_TITLE_START) {
            "main moved past it, and a change that gives an agent's new version to new sessions merges only on main as it is: Tenir opens it again from main if the new version is still the accepted file"
        } else {
            "main moved past it, and a change that lets an agent's callers in merges only on main as it is: Tenir opens it again from main if the agent's entry is still the accepted file"
        };
        self.close_let_in(change, why).await?;
        Ok(true)
    }

    /// Whether `tried`'s next version may be given to new sessions as far
    /// as its proof goes: the agent has no scenario, or this keeper runs no
    /// proof, or main holds a verdict of its scenarios that keeps the
    /// version, of the change that placed it beside and of the template the
    /// charter renders it as now.
    fn proven_now(
        &self,
        record: &Snapshot,
        trials: &dyn Trials,
        tried: Tried<'_>,
        placed: Option<u64>,
    ) -> bool {
        let w = &tried.entry.workload;
        if !trials.runs_proofs()
            || record
                .workloads
                .get(w)
                .is_none_or(|dir| dir.scenarios.is_empty())
        {
            return true;
        }
        let (Some(number), Some(template)) = (placed, self.template_now(record, tried)) else {
            return false;
        };
        crate::agent_proof::proof_beside(record, &self.cluster, tried.entry, number, &template)
            .is_some_and(|p| p.outcome == Some(tenir_record::changelog::Outcome::Done))
    }

    /// A change of Tenir's that gives an agent's next version to new
    /// sessions, open: whether it must not merge, since the agent has
    /// scenarios and main holds no verdict of them that keeps the version.
    /// Tenir closes it, with its own mark and why, and proves the version
    /// first; its switch opens again once a verdict keeps it.
    pub(crate) async fn switch_unproven(
        &self,
        record: &Snapshot,
        change: &tenir_githost::ChangeStatus,
    ) -> Result<bool, Error> {
        if !change.title.starts_with(SWITCH_TITLE_START)
            || !is_let_in(&self.branch_prefix, &change.change.branch)
        {
            return Ok(false);
        }
        let (Some(trials), Some(platform)) = (&self.trials, record.platforms.get(&self.cluster))
        else {
            return Ok(false);
        };
        let Some(tried) = platform.agents.iter().find_map(|agent| {
            let next = agent.next.as_deref()?;
            let hash = crate::trying::entry_hash(next);
            (let_in_branch(&self.branch_prefix, next, &hash) == change.change.branch)
                .then_some(Tried { agent, entry: next })
        }) else {
            return Ok(false);
        };
        let file = record
            .workloads
            .get(&tried.entry.workload)
            .map(|d| &d.workload);
        let placed = match file {
            Some(file) => placement(&self.host, &self.branch_prefix, tried.entry, file)
                .await
                .map(|(number, _)| number),
            None => None,
        };
        if self.proven_now(record, trials.as_ref(), tried, placed) {
            return Ok(false);
        }
        let version = Tried::name(tried.entry);
        eprintln!(
            "tenir keeper: {}: the switch to its new version {version}, #{}, has no verdict of the agent's scenarios that keeps it: closed, and the version is proven first",
            tried.entry.workload, change.change.number
        );
        self.close_let_in(
            change,
            &format!("the agent has scenarios, and main holds no verdict of them that keeps its new version {version}, of the change that placed it beside and of the template it would serve with: new sessions get a version only once its scenarios kept it. Tenir proves {version} while it is beside, and opens this change again once a verdict keeps it"),
        )
        .await?;
        Ok(true)
    }

    async fn serving_trial(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        tried: Tried<'_>,
        found: &mut Found,
    ) -> Result<Option<Status>, Error> {
        let entry = tried.entry;
        let w = &entry.workload;
        let not_serving = tried.not_serving();
        let cluster = &self.cluster;
        let hash = crate::trying::entry_hash(entry);
        let mut known = self.known(w, &hash);
        let now = self.serving_now();
        let file = record
            .workloads
            .get(w)
            .filter(|dir| materialise::accepts_agent(dir))
            .map(|dir| &dir.workload);
        let let_in = let_in_branch(&self.branch_prefix, entry, &hash);
        // Its file taken away: it never served, so it comes off at once,
        // its entry and everything of it.
        let Some(file) = file else {
            // A next version beside an agent that serves: the agent stays
            // placed until retiring is built, and says so
            // (`crate::materialise`); its next version's trial ends.
            if tried.beside() {
                if let Branch::Open(open) = self.closed.branch(&self.host, &let_in).await? {
                    self.close_let_in(
                        &open,
                        "the record no longer accepts the agent: its new version does not serve",
                    )
                    .await?;
                }
                if !known.ended {
                    let form = entry.form();
                    end_trial(&self.host, trials, &self.branch_prefix, entry, &form).await;
                    self.end_proof(trials, entry).await;
                    known.ended = true;
                    self.keep(w, known);
                }
                return Ok(None);
            }
            if let Branch::Open(open) = self.closed.branch(&self.host, &let_in).await? {
                self.close_let_in(&open, "the record no longer accepts the agent, which never served: Tenir takes it off instead").await?;
            }
            if !known.ended {
                let form = entry.form();
                end_trial(&self.host, trials, &self.branch_prefix, entry, &form).await;
                known.ended = true;
                self.keep(w, known);
            }
            let branch = take_off_branch(&self.branch_prefix, entry, &hash);
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(open) => {
                    found.said.insert(
                        w.clone(),
                        format!(
                            "{NOT_SERVING}, and the record no longer accepts it: Tenir takes it off in #{}",
                            open.change.number
                        ),
                    );
                    return Ok(None);
                }
                Branch::Closed(closed) => {
                    found.said.insert(
                        w.clone(),
                        format!(
                            "{NOT_SERVING}, and the record no longer accepts it: #{}, which takes it off, was closed without a merge; reopen it to take the agent off",
                            closed.change.number
                        ),
                    );
                    return Ok(None);
                }
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            next.agents.retain(|a| a != entry);
            let files = execute::platform_files(record, cluster, &self.packs, &next)
                .map_err(Error::Change)?;
            let title = take_off_title(w, cluster);
            let change = crate::branch::open(
                &self.host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "The record no longer accepts `{w}` as an agent, and it never served a caller: it was still tried before it serves. So Tenir takes its entry off at once, with its file under `apps/` and the door's routes; the team's session driver deletes its template, which no session but its trial's ever used."
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        };
        // A change of its file is placed over it, and tried again: a change
        // that would let the callers in to the entry as it is closes, its
        // trial waits for that placement, and its Job ends now.
        if !materialise::agent_placed_as_accepted(entry, file) {
            if let Branch::Open(open) = self.closed.branch(&self.host, &let_in).await? {
                let why = if tried.beside() {
                    "the agent's accepted file changed since its new version's trial passed, so the version it would give to new sessions is no longer the accepted one: Tenir places the file as it is now, and tries a new version before it serves"
                } else {
                    "the agent's accepted file changed since its trial passed, so the change it would let the callers in to is no longer the accepted one: Tenir places the file as it is now over the entry, which keeps the mark, and tries it before it serves"
                };
                self.close_let_in(&open, why).await?;
            }
            if !known.ended {
                end_trial(&self.host, trials, &self.branch_prefix, entry, file).await;
                // A next version's proof ends with it: its Job would hold
                // the platform's one place for proofs and room from
                // `atOnce`, and could reach the candidate route of what is
                // placed over it, under the same name.
                if tried.beside() {
                    self.end_proof(trials, entry).await;
                }
                self.keep(
                    w,
                    Entry {
                        hash,
                        ended: true,
                        ..Entry::default()
                    },
                );
            }
            return Ok(None);
        }
        match self.closed.branch(&self.host, &let_in).await? {
            Branch::Open(open) => {
                found
                    .said
                    .insert(w.clone(), tried.passed_words(open.change.number));
                return Ok(None);
            }
            Branch::Closed(closed) => {
                found.said.insert(
                    w.clone(),
                    format!(
                        "{not_serving}: its trial passed, and #{0}, which {1}, was closed without a merge; reopen #{0} for it",
                        closed.change.number,
                        tried.leads_to()
                    ),
                );
                return Ok(None);
            }
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        // A pass counts for the template it ran on: a charter change since,
        // such as the variable of the model's credential, can render the
        // next version as another template, which was never tried.
        if known.passed && tried.beside() {
            let now_template = self.template_now(record, tried);
            if known.tried_template.is_some() && now_template != known.tried_template {
                eprintln!(
                    "tenir keeper: {w}: its new version's trial passed on {}, and the charter now renders it as {}: tried again",
                    known.tried_template.as_deref().unwrap_or_default(),
                    now_template.as_deref().unwrap_or("no template")
                );
                known.passed = false;
                known.tried_template = None;
                known.nothing = None;
            }
        }
        if known.passed {
            let placed = known.placed.map(|(number, _)| number);
            return self
                .let_in(record, platform, trials, tried, placed, let_in, found)
                .await;
        }
        if known.placed.is_none() {
            // A placing change the host gives no merge time for counts the
            // hour before ops are told, and the trials' times, from this
            // keeper's first read of it: a keeper that restarts counts again.
            known.placed = placement(&self.host, &self.branch_prefix, entry, file)
                .await
                .map(|(number, at)| (number, at.unwrap_or(now)));
        }
        let Some((number, placed_at)) = known.placed else {
            // Its entry came onto main by no change of this keeper's, such
            // as a merge round the gate or a keeper with another branch
            // prefix: no trial's Job can be labelled, so it is not tried and
            // serves nobody. Said, never idle, and told to ops.
            let looked = format!(
                "a merged pull request from {} or {}",
                materialise::branch(&self.branch_prefix, w, file),
                materialise::again_branch(&self.branch_prefix, entry)
            );
            let mut words = format!("{not_serving}: {}", unplaced_words(&looked));
            if known.told_unplaced.is_none() {
                let line = format!(
                    "{w} is placed on {cluster} with the mark that it is tried before it serves, and serves no caller: {}",
                    unplaced_words(&looked)
                );
                let link = self
                    .notifier
                    .as_ref()
                    .map(|n| n.workload(w))
                    .unwrap_or_default();
                known.told_unplaced = Some(match self.tell_ops(record, &line, link).await {
                    Ok(()) => "ops are told".to_owned(),
                    Err(crate::served::Untold::Not(why)) => format!("ops are not told ({why})"),
                    Err(crate::served::Untold::Failed(why)) => {
                        format!("ops are not told: the post failed ({why})")
                    }
                });
            }
            if let Some(ops) = &known.told_unplaced {
                words.push_str(&format!("; {ops}"));
            }
            found.said.insert(w.clone(), words.clone());
            found.waits.get_or_insert(Status::Materialising {
                workload: w.to_string(),
                why: words,
            });
            self.keep(w, known);
            return Ok(None);
        };
        // A refusal is recorded by its comment, with when it was made: read
        // back once by a keeper that does not know of it.
        if !known.read_back {
            known.read_back = true;
            let bot = record.charters.get(cluster).map(|c| &c.bot);
            let (targets, _) = self.refusal_targets(w, number).await;
            for change in targets {
                let comments = self.host.comments(&change).await.unwrap_or_default();
                let by_bot = |author: &str| bot.is_some_and(|b| b.matches(author));
                if let Some(refused) = standing_refusal(&comments, &by_bot, &hash, &now) {
                    known.refused = Some(refused);
                    known.told_refused = true;
                    break;
                }
            }
        }
        // Refused: tried again by itself once a day.
        if let Some((why, at)) = known.refused.clone() {
            let next = later(&at, self.serving_tried_again_after);
            if !past(&at, self.serving_tried_again_after, &now) {
                found.said.insert(
                    w.clone(),
                    tried.refused_words(&crate::draft::hold_line(&why), &next),
                );
                self.keep(w, known);
                return Ok(None);
            }
            known.refused = None;
            known.nothing = None;
        }
        // Waits for the door to serve it, and for its driver to read it:
        // what [`Self::served`] says of it stands until then. The keeper is
        // not idle meanwhile: [`Self::served`] runs after this step in a
        // tick, so on the tick it first sees the agent served, the trial
        // starts only at the next, and this tick must not read as idle.
        if !self.seen_served(record, w) {
            found.waits.get_or_insert(Status::Materialising {
                workload: w.to_string(),
                why: format!("{not_serving}: {TRIED_ONCE_SERVED}"),
            });
            self.keep(w, known);
            return Ok(None);
        }
        if let Some(nothing) = known
            .nothing
            .as_ref()
            .filter(|n| now.as_jiff() < n.next.as_jiff() && known.started.is_none())
        {
            let words = self.nothing_words(&not_serving, nothing, &known);
            found.said.insert(w.clone(), words.clone());
            found.waits.get_or_insert(Status::Materialising {
                workload: w.to_string(),
                why: words,
            });
            self.keep(w, known);
            return Ok(None);
        }
        let declaration = as_declaration(entry, number);
        let Some(ready) = entry.serve.ready.clone() else {
            return Ok(None);
        };
        let size = Size {
            cpu: entry.allocation.cpu.clone(),
            memory: entry.allocation.memory.clone(),
        };
        let Some(run) = trials.agent_trial(&declaration, &hash).await else {
            found.said.insert(
                w.clone(),
                format!("{not_serving}: this keeper runs no agent's trial"),
            );
            self.keep(w, known);
            return Ok(None);
        };
        let running = |known: &Entry| {
            format!(
                "{not_serving}: {BEING_TRIED} of {} CPU and {}, through the door's candidate route{}",
                size.cpu,
                size.memory,
                known
                    .nothing
                    .as_ref()
                    .map(|n| format!(", for the {} time", nth(n.tries + 1)))
                    .unwrap_or_default()
            )
        };
        let overdue = |known: &Entry| {
            known
                .started
                .as_ref()
                .is_some_and(|at| past(at, self.trial_read_within, &now))
        };
        let verdict = match run {
            AgentRun::NotStarted => {
                if let Err(why) = trials.agent_trial_guard(&w.team).await {
                    Verdict::TellsNothing {
                        why: format!("the trial did not run: {why}."),
                        tried: false,
                    }
                } else {
                    let version = entry.version_name().map_err(Error::Change)?;
                    let image = tenir_packs::render::door::tenir_image(platform, &self.packs);
                    let job = agent_trial::job(&agent_trial::TrialJob {
                        workload: w,
                        number,
                        tenir_image: &image,
                        version: &version,
                        ready: ready.as_str(),
                        // A first placement is tried per session; a new
                        // version beside an agent keeps the agent's `per`.
                        per_tenant: tried.beside()
                            && tried.agent.serve.per == tenir_record::agent::Per::Tenant,
                    });
                    match trials.start_agent_trial(&job, &hash).await {
                        Ok(()) => {
                            eprintln!(
                                "tenir keeper: {w}: tried before it serves, its Job runs the version {version} once, through the door's candidate route"
                            );
                            known.started = Some(now);
                            known.tried_template = self.template_now(record, tried);
                            found.said.insert(w.clone(), running(&known));
                            found.waits.get_or_insert(Status::Materialising {
                                workload: w.to_string(),
                                why: running(&known),
                            });
                            self.keep(w, known);
                            return Ok(None);
                        }
                        Err(e) => Verdict::TellsNothing {
                            why: format!(
                                "the cluster refused the trial's Job in {}: {}.",
                                tenir_record::agent::runs_namespace(&w.team),
                                crate::draft::shown_within(&e, 300)
                            ),
                            tried: false,
                        },
                    }
                }
            }
            AgentRun::Pending | AgentRun::Running if !overdue(&known) => {
                known.started.get_or_insert(now);
                found.said.insert(w.clone(), running(&known));
                found.waits.get_or_insert(Status::Materialising {
                    workload: w.to_string(),
                    why: running(&known),
                });
                self.keep(w, known);
                return Ok(None);
            }
            AgentRun::Pending | AgentRun::Running => {
                trials.clean_agent_trial(&declaration).await;
                Verdict::TellsNothing {
                    why: format!(
                        "Tenir could not read its result within {} minutes, and ended it.",
                        self.trial_read_within.as_secs() / 60
                    ),
                    tried: true,
                }
            }
            AgentRun::Ended(result) => {
                trials.clean_agent_trial(&declaration).await;
                match result {
                    Ok(seen) => {
                        if let Ok(mut trying) = self.trying.lock() {
                            trying.keep_read(number, seen.clone());
                        }
                        let verdict = agent_trial::judge(&seen, ready.as_str(), &size, &size, &[]);
                        eprintln!(
                            "tenir keeper: {w}: its trial before it serves saw {} answers and ended its session with {:?}: {verdict:?}",
                            seen.answers.len(),
                            seen.ended
                        );
                        verdict
                    }
                    Err(why) => Verdict::TellsNothing { why, tried: true },
                }
            }
        };
        known.started = None;
        // A first session that never came up tells nothing: the image's
        // first pull on a worker can take longer than the wakeup probe
        // allows. A second in a row refuses.
        let verdict = match verdict {
            Verdict::Refused(why) if why.starts_with(agent_trial::NEVER_CAME_UP) => {
                known.never_came_up += 1;
                if known.never_came_up >= 2 {
                    Verdict::Refused(why.replace(agent_trial::NEVER_CAME_UP_PULL, PULL_RULED_OUT))
                } else {
                    Verdict::TellsNothing {
                        why: format!("{}: {FIRST_NEVER_CAME_UP}.", agent_trial::NEVER_CAME_UP),
                        tried: true,
                    }
                }
            }
            other => {
                known.never_came_up = 0;
                other
            }
        };
        match verdict {
            Verdict::Answered(_) => {
                known.passed = true;
                if known.tried_template.is_none() {
                    known.tried_template = self.template_now(record, tried);
                }
                known.nothing = None;
                let placed = known.placed.map(|(number, _)| number);
                self.keep(w, known);
                self.let_in(record, platform, trials, tried, placed, let_in, found)
                    .await
            }
            Verdict::Refused(why) => {
                let why = tenir_secrets::filter(&why).text;
                let next = later(&now, self.serving_tried_again_after);
                if !known.told_refused {
                    self.refuse_serving(record, tried, number, &hash, &why, &now, &next)
                        .await?;
                    known.told_refused = true;
                }
                found.said.insert(
                    w.clone(),
                    tried.refused_words(&crate::draft::hold_line(&why), &next),
                );
                known.refused = Some((why, now));
                known.nothing = None;
                known.never_came_up = 0;
                self.keep(w, known);
                Ok(None)
            }
            Verdict::TellsNothing { why, .. } => {
                let (tries, next) = next_trial(
                    &placed_at,
                    &now,
                    self.serving_first_pause,
                    self.serving_pause_cap,
                );
                let nothing = Nothing {
                    tries,
                    next,
                    last: format!("at {now}, it told nothing of the image: {why}"),
                };
                if known.told_nothing.is_none() && past(&placed_at, self.serving_told_after, &now) {
                    let line = format!(
                        "{w} is placed on {cluster} and serves no caller: its trials before it serves have told nothing of its image since its placement merged at {placed_at}, over {} minutes ago. The last, {}",
                        self.serving_told_after.as_secs() / 60,
                        nothing.last
                    );
                    let link = self
                        .notifier
                        .as_ref()
                        .map(|n| n.workload(w))
                        .unwrap_or_default();
                    known.told_nothing = Some(match self.tell_ops(record, &line, link).await {
                        Ok(()) => "ops are told".to_owned(),
                        Err(crate::served::Untold::Not(why)) => {
                            format!("ops are not told ({why})")
                        }
                        Err(crate::served::Untold::Failed(why)) => {
                            format!("ops are not told: the post failed ({why})")
                        }
                    });
                }
                let words = self.nothing_words(&not_serving, &nothing, &known);
                eprintln!("tenir keeper: {w}: {words}");
                found.said.insert(w.clone(), words.clone());
                found.waits.get_or_insert(Status::Materialising {
                    workload: w.to_string(),
                    why: words,
                });
                known.nothing = Some(nothing);
                self.keep(w, known);
                Ok(None)
            }
        }
    }

    /// What the status says of an agent whose trials told nothing.
    fn nothing_words(&self, not_serving: &str, nothing: &Nothing, known: &Entry) -> String {
        let mut words = format!(
            "{not_serving}: its {} trial before it serves, {}; the next runs at {}",
            nth(nothing.tries),
            nothing.last.trim_end_matches('.'),
            nothing.next
        );
        if let (Some(ops), Some((_, placed))) = (&known.told_nothing, &known.placed) {
            words.push_str(&format!(
                "; its trials have told nothing since its placement merged at {placed}, and {ops}"
            ));
        }
        words
    }

    /// The pull requests a refusal of `w` is said on, the first being where
    /// it is said: the pull request that brought the agent's file to main,
    /// as the host says of the commit of main's own history that last
    /// changed it, and the change that placed it, `placed`; and whether the
    /// first was found with certainty.
    pub(crate) async fn refusal_targets(
        &self,
        w: &WorkloadRef,
        placed: u64,
    ) -> (Vec<ChangeRef>, bool) {
        let placing = ChangeRef {
            number: placed,
            branch: String::new(),
        };
        let path = format!("workloads/{}/{}/workload.yaml", w.team, w.name);
        let brought = async {
            let repo = self.source.history().await.ok()?;
            let head = self.host.head().await.ok()?;
            let commit = tenir_githost::repo::run(
                &repo,
                &[
                    "log",
                    "-1",
                    "--first-parent",
                    "--format=%H",
                    &head.0,
                    "--",
                    &path,
                ],
            )
            .ok()?;
            let commit = commit.trim();
            if commit.is_empty() {
                return None;
            }
            self.host
                .brought(&Revision(commit.to_owned()))
                .await
                .ok()
                .flatten()?
                .change
        }
        .await;
        match brought.filter(|n| *n != placed) {
            Some(number) => (
                vec![
                    ChangeRef {
                        number,
                        branch: String::new(),
                    },
                    placing,
                ],
                true,
            ),
            None => (vec![placing], false),
        }
    }

    /// Says once on the pull request that brought `entry`'s file why its
    /// trial refused its image, and tells ops once.
    #[allow(clippy::too_many_arguments)]
    async fn refuse_serving(
        &self,
        record: &Snapshot,
        tried: Tried<'_>,
        number: u64,
        hash: &str,
        why: &str,
        at: &Timestamp,
        next: &Timestamp,
    ) -> Result<(), Error> {
        let w = &tried.entry.workload;
        self.say_once(format!(
            "{w}: {}: its trial refused the image: {}",
            tried.not_serving(),
            crate::draft::hold_line(why)
        ));
        let why = crate::draft::held_reason(why);
        let (targets, certain) = self.refusal_targets(w, number).await;
        let target = targets.into_iter().next().unwrap_or(ChangeRef {
            number,
            branch: String::new(),
        });
        let found = if certain {
            String::new()
        } else {
            format!("{NO_DECLARATION_FOUND}\n\n")
        };
        let (opening, then) = if tried.beside() {
            let serving = Tried::name(tried.agent);
            (
                format!(
                    "`{w}`'s new version {}, placed beside its version {serving} on {}, does not serve: Tenir tried it before it serves, at its accepted size, through the door's candidate route, and the trial refused the image:",
                    Tried::name(tried.entry),
                    self.cluster
                ),
                next_what_next(&serving, next),
            )
        } else {
            (
                format!(
                    "`{w}` is placed on {}, and does not serve its callers: Tenir tried it before it serves, at its accepted size, through the door's candidate route, and the trial refused the image:",
                    self.cluster
                ),
                what_next(next),
            )
        };
        self.host
            .comment(
                &target,
                &format!(
                    "{opening}\n\n{why}\n\n{then}\n\n{found}{}",
                    refused_mark(hash, at)
                ),
            )
            .await?;
        let line = format!(
            "{w} on {}: {}: its trial before it serves refused its image: {} Tenir tries it again by itself at {next}, and at once when an accepted change of it is placed over its entry.",
            self.cluster,
            tried.not_serving(),
            crate::draft::hold_line(&why)
        );
        let link = self
            .notifier
            .as_ref()
            .map(|n| n.workload(w))
            .unwrap_or_default();
        let _ = self.tell_ops(record, &line, link).await;
        Ok(())
    }

    /// Opens the change that lets the callers of `entry`, whose trial
    /// passed, in: the mark goes, and nothing else. For a next version, the
    /// change that gives it to new sessions, once the agent's scenarios
    /// proved it: `placed` is the change that placed it beside.
    #[allow(clippy::too_many_arguments)]
    async fn let_in(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        tried: Tried<'_>,
        placed: Option<u64>,
        branch: String,
        found: &mut Found,
    ) -> Result<Option<Status>, Error> {
        let w = &tried.agent.workload;
        let cluster = &self.cluster;
        // A next version is proven by the agent's scenarios between its
        // trial's pass and the switch: the switch waits for a verdict that
        // keeps it, on the template that would serve.
        let mut proven = None;
        if tried.beside() {
            match self
                .proven_beside(record, platform, trials, tried, placed, found)
                .await?
            {
                Beside::Proven(words) => proven = words,
                Beside::Holds(status) => return Ok(status),
            }
        }
        let mut next = platform.clone();
        for placed in &mut next.agents {
            if placed == tried.agent {
                if tried.beside() {
                    let switched = match tried.agent.switched() {
                        Some(Ok(switched)) => switched,
                        Some(Err(why)) => {
                            self.not_switched(tried, &why, found);
                            return Ok(None);
                        }
                        None => tried.agent.clone(),
                    };
                    if !switched.kept_apart().is_empty() {
                        self.held_switch(record, tried, &switched, found).await;
                        return Ok(None);
                    }
                    // The version that served records its template, which
                    // its sessions stay on whatever a later charter renders.
                    *placed = switched.recording(
                        record
                            .charters
                            .get(cluster)
                            .and_then(|c| materialise::serving_template(tried.agent, c)),
                    );
                } else {
                    placed.trying = false;
                }
            }
        }
        // A change that cannot be rendered is this agent's alone: said for
        // it, and every other agent and task goes on.
        let files = match execute::platform_files(record, cluster, &self.packs, &next) {
            Ok(files) => files,
            Err(why) => {
                self.not_switched(tried, &why, found);
                return Ok(None);
            }
        };
        let (title, body) = if tried.beside() {
            let version = Tried::name(tried.entry);
            (
                switch_title(w, &version, cluster),
                switch_body(w, &version, &Tried::name(tried.agent), proven.as_deref()),
            )
        } else {
            (let_in_title(w, cluster), let_in_body(w))
        };
        let change = crate::branch::open(
            &self.host,
            NewChange {
                branch,
                title: title.clone(),
                body,
                files,
            },
        )
        .await?;
        Ok(Some(Status::Opened {
            change: change.number,
            title,
        }))
    }

    /// The proof of `tried`'s next version, whose trial passed and which
    /// the change `placed` placed beside the version that serves, one step:
    /// its Job run through [`Self::prove_agent_version`], its entry written
    /// under the version's own stem by a change Tenir merges alone, or that
    /// entry read from main. Only a verdict that keeps the version, of this
    /// placement and of the template the charter renders it as now, lets
    /// the switch follow. A failed verdict leaves the version beside,
    /// serving nobody, and is said in the agent's status and once on the
    /// pull request that brought the change; it is proven again by itself
    /// a day after, as a refused trial is tried again. A proof that decides
    /// nothing writes no verdict, and runs again after the proof's own
    /// pauses. The version that serves keeps its own verdict throughout.
    async fn proven_beside(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        tried: Tried<'_>,
        placed: Option<u64>,
        found: &mut Found,
    ) -> Result<Beside, Error> {
        use crate::agent_proof;
        use crate::proving::ProofStep;
        let entry = tried.entry;
        let w = &entry.workload;
        let cluster = &self.cluster;
        let Some(charter) = record.charters.get(cluster) else {
            return Ok(Beside::Proven(None));
        };
        if !trials.runs_proofs() {
            return Ok(Beside::Proven(None));
        }
        // An agent with no scenario has nothing to prove: its new version
        // is switched once its trial passes. Its last scenario taken away
        // while the version is beside ends a proof that runs, whose Job
        // would hold the platform's one place for proofs; waiting for a
        // scenario that may never come would leave the version beside for
        // good.
        if record
            .workloads
            .get(w)
            .is_none_or(|dir| dir.scenarios.is_empty())
        {
            // Whatever this keeper remembers: one that restarted knows
            // nothing of a Job that runs. This is between the trial's pass
            // and the switch, a tick or two.
            self.end_proof(trials, entry).await;
            return Ok(Beside::Proven(None));
        }
        let not_serving = tried.not_serving();
        let say = |found: &mut Found, words: String| {
            found
                .said
                .insert(w.clone(), format!("{not_serving}: {PROVEN_FIRST}: {words}"));
        };
        let Some(number) = placed else {
            say(found, "Tenir cannot find the change that placed it beside, whose number its proof names, so its proof does not run".to_owned());
            return Ok(Beside::Holds(None));
        };
        let Some(template) = self.template_now(record, tried) else {
            say(
                found,
                "the charter renders no template of it now, so its proof cannot run".to_owned(),
            );
            return Ok(Beside::Holds(None));
        };
        let version = entry.version_name().map_err(Error::Change)?;
        let now = self.serving_now();
        // The same placement, on the same template, is the same proof; one
        // run again a day after a failed one is a proof of its own.
        let mut placement = format!("#{number} on {template}");
        let sessions = record
            .workloads
            .get(w)
            .and_then(|dir| agent_proof::plan(entry, dir, "").ok())
            .map_or(0, |plan| plan.sessions());
        let failed_before =
            agent_proof::proof_beside(record, cluster, entry, number, &template).is_some();
        if let Some(proof) = agent_proof::proof_beside(record, cluster, entry, number, &template) {
            let words = agent_proof::proof_words(proof);
            if proof.outcome == Some(tenir_record::changelog::Outcome::Done) {
                return Ok(Beside::Proven(Some(words)));
            }
            let again = later(
                &agent_proof::finished_at(proof),
                self.serving_tried_again_after,
            );
            if now.as_jiff() < again.as_jiff() {
                self.say_failed_beside(record, tried, number, &words, &again, sessions)
                    .await;
                found.said.insert(
                    w.clone(),
                    format!(
                        "{not_serving}: {PROOF_FAILED_BESIDE}: {} {}, of its new version {version}: {words}; Tenir proves it again by itself at {again}, and at once when an accepted change of the agent is placed over it; {}",
                        agent_proof::FAILED,
                        crate::checks::scenario::short(&entry.image),
                        try_costs(sessions, "the new version")
                    ),
                );
                return Ok(Beside::Holds(None));
            }
            placement.push_str(&format!(" after {}", proof.opened_at));
        }
        // The change that brings its verdict, merged by Tenir alone.
        let branch = crate::proving::branch(&self.branch_prefix, entry, Some(number));
        match self.closed.branch(&self.host, &branch).await? {
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            Branch::Open(open) => {
                if open.gate == tenir_githost::Gate::Passed && charter.bot.matches(&open.author) {
                    let revision = self.host.merge(&open.change).await?;
                    return Ok(Beside::Holds(Some(Status::Merged {
                        change: open.change.number,
                        revision: revision.0,
                    })));
                }
                say(
                    found,
                    match &open.gate {
                        tenir_githost::Gate::Failed { summary } => format!(
                            "#{}, which brings its proof, failed its gate: {}",
                            open.change.number,
                            crate::draft::shown_within(summary, 300)
                        ),
                        _ => format!("its proof waits in #{} for the gate", open.change.number),
                    },
                );
                return Ok(Beside::Holds(None));
            }
            Branch::Closed(closed) => {
                say(
                    found,
                    format!(
                        "#{}, which brings its proof, was closed without a merge; reopen it to keep the proof",
                        closed.change.number
                    ),
                );
                return Ok(Beside::Holds(None));
            }
        }
        match self
            .prove_agent_version(record, platform, trials, entry, &version, &placement)
            .await?
        {
            ProofStep::NotRun(why) => {
                say(found, format!("its proof cannot run: {why}"));
                Ok(Beside::Holds(None))
            }
            // Its Job runs, or waits for the place or its next run: the
            // switch waits, and the proof's Job keeps the keeper from
            // idling while it runs ([`Self::agent_proofs`]).
            ProofStep::Going(words) | ProofStep::Waits(words) => {
                say(found, words);
                Ok(Beside::Holds(None))
            }
            ProofStep::Ended {
                plan,
                seen,
                opened,
                finished,
                ..
            } => {
                let mut proof = agent_proof::evidence(
                    entry,
                    Some(number),
                    charter,
                    &plan,
                    &seen,
                    opened,
                    finished,
                );
                proof.reason = agent_proof::beside_reason(entry, &template, number);
                proof.summary = format!("Prove {w}'s new version {version} with its scenarios");
                let serving = Tried::name(tried.agent);
                let status = self
                    .open_proof(
                        record,
                        entry,
                        branch,
                        &proof,
                        Some((&serving, !failed_before)),
                    )
                    .await?;
                Ok(Beside::Holds(Some(status)))
            }
        }
    }

    /// Says once, on the pull request that brought the agent's change, that
    /// the agent's scenarios failed `tried`'s next version, placed beside by
    /// the change `placed`, with what the verdict says (`words`), the first
    /// failure among it: as a refused trial is said. A keeper that restarts
    /// reads its mark back and says it no more.
    async fn say_failed_beside(
        &self,
        record: &Snapshot,
        tried: Tried<'_>,
        placed: u64,
        words: &str,
        again: &Timestamp,
        sessions: u32,
    ) {
        let w = &tried.entry.workload;
        let mark = format!(
            "<!-- tenir:proof-beside failed {} {placed} -->",
            crate::trying::entry_hash(tried.entry)
        );
        let said = |mark: &str| {
            if let Ok(mut serving) = self.serving_trial.lock() {
                serving.held_said.insert(mark.to_owned());
            }
        };
        if self
            .serving_trial
            .lock()
            .is_ok_and(|s| s.held_said.contains(&mark))
        {
            return;
        }
        let (targets, certain) = self.refusal_targets(w, placed).await;
        let target = targets.into_iter().next().unwrap_or(ChangeRef {
            number: placed,
            branch: String::new(),
        });
        let bot = record.charters.get(&self.cluster).map(|c| &c.bot);
        // Comments that cannot be read say nothing of whether it was said:
        // nothing is posted, and the next tick reads them again.
        let Ok(comments) = self.host.comments(&target).await else {
            return;
        };
        if comments
            .iter()
            .any(|c| bot.is_some_and(|b| b.matches(&c.author)) && c.body.contains(&mark))
        {
            said(&mark);
            return;
        }
        let serving = Tried::name(tried.agent);
        let found = if certain {
            String::new()
        } else {
            format!("{NO_DECLARATION_FOUND}\n\n")
        };
        let body = format!(
            "`{w}`'s new version {}, placed beside its version {serving} on {}, does not serve: its trial passed, and Tenir then ran the agent's scenarios, each run in a fresh session of the new version through the door's candidate route, before new sessions get it. They failed at {}:\n\n{words}\n\n{}\n\n{found}{mark}",
            Tried::name(tried.entry),
            self.cluster,
            crate::checks::scenario::short(&tried.entry.image),
            proof_what_next(&serving, again, sessions),
        );
        self.say_once(format!(
            "{w}: {}: {PROOF_FAILED_BESIDE}: {words}",
            tried.not_serving()
        ));
        if self.host.comment(&target, &body).await.is_ok() {
            said(&mark);
        }
    }

    /// The template the agent's file names for what `tried` tries, as the
    /// record's charter renders it now.
    fn template_now(&self, record: &Snapshot, tried: Tried<'_>) -> Option<String> {
        let charter = record.charters.get(&self.cluster)?;
        let name = tried.entry.version_name().ok()?;
        let file = tenir_packs::render::agent::placed_agent_file(tried.agent, charter).ok()?;
        file.template_of(&name).map(|t| t.name.clone())
    }

    /// Says for the agent of `tried`, whose trial passed, that the change
    /// it leads to cannot be rendered, and why; the keeper is not idle.
    fn not_switched(&self, tried: Tried<'_>, why: &str, found: &mut Found) {
        let w = &tried.agent.workload;
        let words = format!(
            "{}: its trial passed, and the change that {} cannot be rendered: {why}",
            tried.not_serving(),
            tried.leads_to()
        );
        eprintln!("tenir keeper: {w}: {words}");
        found.said.insert(w.clone(), words.clone());
        found.waits.get_or_insert(Status::Materialising {
            workload: w.to_string(),
            why: words,
        });
    }

    /// Holds the switch to `switched`, a version marked "move everyone",
    /// while a live version keeps other directories: says why in the
    /// agent's status, with the sessions on each such version, and once on
    /// the pull request that brought the change.
    async fn held_switch(
        &self,
        record: &Snapshot,
        tried: Tried<'_>,
        switched: &PlacedAgent,
        found: &mut Found,
    ) {
        let w = &tried.agent.workload;
        let serving = Tried::name(tried.agent);
        let next = Tried::name(tried.entry);
        let apart = switched.kept_apart();
        let sessions = self.sessions_on(record, tried.agent).await;
        let listed: Vec<String> = apart
            .iter()
            .map(|(name, dirs)| {
                let dirs = if dirs.is_empty() {
                    "no directory".to_owned()
                } else {
                    dirs.join(", ")
                };
                let on = match &sessions {
                    Ok(on) => format!(
                        "{} sessions on it",
                        on.get(name.as_str()).copied().unwrap_or(0)
                    ),
                    Err(why) => format!("its sessions cannot be counted: {why}"),
                };
                format!("{name}, which keeps {dirs} ({on})")
            })
            .collect();
        let serving_apart = apart.iter().any(|(n, _)| n.as_str() == serving);
        let wait = if serving_apart {
            format!(
                "Waiting does not help while {serving}, the version that serves, is among them: new sessions still get it"
            )
        } else {
            format!(
                "Or wait until the last session of {} ends: Tenir then drops that version and gives {next} to new sessions",
                apart
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(" and ")
            )
        };
        let words = format!(
            "{}: its trial passed, and Tenir does not give it to new sessions yet: {next} is marked moveEveryone and keeps {}, and the agent's file holds a version marked to move everyone only beside versions that keep the same directories, while {} still live. Accept the change without moveEveryone, and Tenir places it beside again and gives it to new sessions once it is tried. {wait}",
            tried.not_serving(),
            {
                let own = switched.kept_dirs();
                if own.is_empty() {
                    "no directory".to_owned()
                } else {
                    own.join(", ")
                }
            },
            listed.join(" and ")
        );
        found.said.insert(w.clone(), words.clone());
        found.waits.get_or_insert(Status::Materialising {
            workload: w.to_string(),
            why: words.clone(),
        });
        let key = crate::trying::entry_hash(tried.entry);
        self.say_held_once(record, w, &key, &words).await;
    }
}

/// `n` as the status says the order of a trial: second, third, 4th.
fn nth(n: u32) -> String {
    match n {
        1 => "first".to_owned(),
        2 => "second".to_owned(),
        3 => "third".to_owned(),
        n => format!("{n}th"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pauses_double_from_a_minute_to_thirty() {
        let minutes: Vec<u64> = (1..=8)
            .map(|n| pause(n, FIRST_PAUSE, PAUSE_CAP).as_secs() / 60)
            .collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    /// A refusal's mark dated after now is not taken: it would hold the
    /// daily trial off. An earlier one still is, and so is the latest of
    /// those; a mark of another entry, or by another author, is not.
    #[test]
    fn a_refusal_dated_after_now_is_not_taken() {
        let now = Timestamp::parse("2026-12-15T12:00:00Z").unwrap();
        let comment = |author: &str, at: &str, hash: &str| tenir_githost::Comment {
            author: author.into(),
            body: format!(
                "refused\n\nwhy at {at}\n\n{}",
                refused_mark(hash, &Timestamp::parse(at).unwrap())
            ),
        };
        let bot = |author: &str| author == "tenir[bot]";
        let early = comment("tenir[bot]", "2026-12-15T09:00:00Z", "abc");
        let later = comment("tenir[bot]", "2026-12-15T11:00:00Z", "abc");
        let future = comment("tenir[bot]", "2099-01-01T00:00:00Z", "abc");
        let other = comment("tenir[bot]", "2026-12-15T11:30:00Z", "def");
        let person = comment("mallory", "2026-12-15T11:45:00Z", "abc");
        let found = |comments: &[tenir_githost::Comment]| {
            standing_refusal(comments, &bot, "abc", &now).map(|(said, at)| (said, at.to_string()))
        };
        assert_eq!(found(std::slice::from_ref(&future)), None);
        assert_eq!(
            found(&[early.clone(), later.clone(), future, other, person]),
            Some((
                "why at 2026-12-15T11:00:00Z".into(),
                Timestamp::parse("2026-12-15T11:00:00Z")
                    .unwrap()
                    .to_string()
            ))
        );
        assert_eq!(
            found(&[early]).map(|(_, at)| at),
            Some(
                Timestamp::parse("2026-12-15T09:00:00Z")
                    .unwrap()
                    .to_string()
            )
        );
    }

    /// The trials' times count from the merge of the change that placed the
    /// entry, whatever a keeper remembers: 1, 3, 7, 15 and 31 minutes after
    /// it, then every 30.
    #[test]
    fn the_trials_run_at_times_counted_from_the_placement() {
        let placed = Timestamp::parse("2026-12-15T10:00:00Z").unwrap();
        let at = |minutes: i64| seconds_at(placed.as_jiff().as_second() + minutes * 60);
        for (now, tries, next) in [
            (0, 1, 1),
            (2, 2, 3),
            (3, 3, 7),
            (20, 5, 31),
            (31, 6, 61),
            (100, 8, 121),
            (24 * 60, 52, 24 * 60 + 1),
        ] {
            let (n, when) = next_trial(&placed, &at(now), FIRST_PAUSE, PAUSE_CAP);
            assert_eq!((n, when), (tries, at(next)), "at {now} minutes");
        }
    }
}
