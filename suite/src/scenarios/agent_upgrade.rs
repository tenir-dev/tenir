// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate's upgrade under a serving agent, on a real Agent
//! Substrate: the files an agent keeps survive it. It runs on a two-node
//! cluster of its own, in a job of its own.
//!
//! 0. The Agent Substrate that the cluster's setup left is taken away, as
//!    `substrate-upgrade` takes it away, and the previous release's packs
//!    of Agent Substrate and of its workers (`suite/packs/previous`) are put
//!    in place of this release's.
//! 1. The notes sample is placed by the product's own path, as agent-first
//!    places it: alice's `tenir declare`, Tenir's draft, her acceptance, and
//!    the keeper's build of the platform at the previous release, which ops
//!    approve, with notes taking callers through the door. alice's
//!    declaration keeps an idle session six hours, longer than the build and
//!    the upgrade's limit together, so that no session of the scenario's
//!    expires during it.
//! 2. Three sessions of notes, seen in Agent Substrate's own list:
//!    - A: caller-a keeps a note, and the session reads `SUSPENDED` within
//!      `suspendAfter` and a margin: its snapshot is written before the
//!      upgrade, and must survive the upgrade's rolls;
//!    - B: caller-a keeps a note, and reads it every half `suspendAfter`,
//!      in a loop of its own, so that the roll finds the session running:
//!      Agent Substrate's list is read as the `worker-pools` step reaches
//!      main, and a B not `RUNNING` then fails that judgement;
//!    - C: caller-b keeps a new note every few seconds through the whole
//!      upgrade.
//!
//!    Every answer of B and C is recorded with the runner's time, its status,
//!    curl's time and the lease's holder.
//! 3. The current packs are swapped in, their images copied into the
//!    charter's mirror, and the keeper is driven through the upgrade's steps
//!    as `substrate-upgrade` drives it, ops approving each step.
//! 4. Judged at the end, each on its own, so that one run says every fault:
//!    - the keeper's own words in the upgrade's changelog entry: the steps
//!      before the pause and before the roll of the pools each carry the
//!      passed `session-drivers` check, which says that every team's driver
//!      led as the step that restarts the workers opened, and no step
//!      carries a failed one. Each hold for the drivers the keeper gave as
//!      its status is listed;
//!    - the move itself, as `substrate-upgrade` judges it: the steps in
//!      upstream's order, the entry done, the backup before the API server
//!      and the install's Job, every worker on the new image;
//!    - what B and C saw, try by try, against the step then running (the
//!      changelog's start and finish of each step). What an owner may see
//!      during an upgrade is an extra resume, and a request cut once while
//!      its worker or the router was replaced. So a try is judged as:
//!      answered; a retry asked (the router's 503 that says the session is
//!      still resuming; its 503 "actor … unavailable" or 504 "… request
//!      timed out", which name why it could not resume the actor yet, such
//!      as no worker with room while the workers roll; or the driver's own
//!      "try later" in full while a session opens or makes room), retried,
//!      with no bound but the call's; no leading driver (the door's "try
//!      later" for no replica that serves, or the driver's from a replica
//!      that does not lead), retried, and failed from the start of the pause
//!      to the end of the roll when such answers span more than one change
//!      of leader, [`NO_LEADER_MOST`]; cut (curl's request reset with no
//!      answer, or Envoy's 502 or 503 for a connection reset or refused, the
//!      router's towards the actor or the door's towards the router),
//!      allowed once in a call and only from the start of the step that
//!      rolls the workers or of the one that moves the router until that
//!      step's drain time and a margin after it is done, and retried; a
//!      failed exec of the suite's own into the caller's pod, which is the
//!      suite's and not the door's, retried and failed past
//!      [`SUITE_EXEC_MOST`]; or
//!      refused, any other answer, which fails. A call that is not answered
//!      within [`CALL_WITHIN`] of tries fails. B must read its note at every
//!      answer;
//!    - that the sessions moved: Agent Substrate's worker of A, B and C is
//!      read before the upgrade, with the pool's workers (the pods its
//!      label names); after it, B and C each run on a worker that is new and
//!      their old ones are gone, A, once read, runs on a new one, and the
//!      session driver's log says it suspended B and C for a draining
//!      worker. A resume that the router holds inside the answer's time
//!      reads to the caller as a plain answer, so the longest call of B and
//!      of C that began during the roll is printed beside those lines;
//!    - after the last step: session A, still `SUSPENDED` under the same
//!      actor, reads its note (a snapshot written before the upgrade,
//!      resumed after it on the new workers); B reads its note; C
//!      reads every note that was answered 201, and is then ended; a new
//!      session D keeps a note and reads it back; notes is still placed and
//!      the keeper's platform checks pass, asked every 10 s for at most
//!      `ONE_STATUS` after the keeper went idle, since Argo CD prunes the
//!      Jobs the upgrade's last change took out of the record only after
//!      its merge; only the upgrade's steps waited
//!      for ops.
//!
//! What it does not show: a snapshot read under a new sandbox
//! configuration. v1.0.0 and v1.0.1 of Agent Substrate apply the same one:
//! their installer's `sandboxconfig` step writes the same `SandboxConfig`
//! (`manifests/ate-install/sandboxconfig-gvisor.yaml` and
//! `sandboxconfig-validation.yaml` are the same files at both tags), so
//! session A shows a snapshot that survives the upgrade's rolls. Nor does it
//! show the door's roll. The door pack has no previous
//! release, so the door is installed at this release's Envoy before the
//! upgrade, and Agent Substrate's move does not roll it: a request cut by
//! a roll of the door is not shown here. Nor does Tenir resume a session of
//! its own after the `sandbox-config` step.
//!
//! Its traces go under `agent-upgrade/` in the suite's work directory, as
//! agent-first's do, with `session-b-c.txt`, every try of B and C with the
//! step then running, and `session-b-c-live.txt`, each try written as it is
//! made. Each exec into a caller's pod is stopped after [`EXEC_WITHIN`], so
//! no hung exec holds the scenario up.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_record::agent::AgentFile;
use tenir_record::changelog::{CheckResult, StepResult};
use tenir_substrate::control::{ActorExt, ate};

use super::sessions::{Session, patiently, sessions, try_later_of, wait_for};
use super::{
    AGENT, Answer, CALLERS, Caller, Calls, LEASE, RUNS, STILL_RESUMING, TEAM, Trace, notes_of,
    place_notes,
};
use crate::cluster::Cluster;
use crate::scenarios::common::{self, lab};
use crate::scenarios::substrate_upgrade::{self, PACKS};
use crate::substrate::Api;

/// What alice's declaration says of an idle session's life, in the
/// fixture, and what this scenario's says: longer than the build and the
/// upgrade's limit together.
const EXPIRY: (&str, &str) = ("expireAfter: 1h", "expireAfter: 6h");
/// The longest the keeper may take over the upgrade, as `substrate-upgrade`
/// gives it.
const UPGRADE_WITHIN: Duration = Duration::from_secs(5400);
/// How often session C keeps a new note.
const C_EVERY: Duration = Duration::from_secs(5);
/// How long a call of B or C is tried before it fails: a resume after a
/// drain takes seconds (agent-fault-worker read the note back 2 s after its
/// worker went), and the router waits its park budget for a resume.
const CALL_WITHIN: Duration = Duration::from_secs(120);
/// The steps during which a request may be cut, and for how long after
/// each is done: the roll of the pool's workers, whose sessions' suspend
/// waits for their requests in flight the driver's drain time at most; and
/// the move of the router and the egress gateway, whose old router pods
/// have Agent Substrate's grace of 60 s to drain
/// (`terminationGracePeriodSeconds` in its `atenet-router.yaml`). A step is
/// done once its checks pass, which can be while its old pods still drain.
const CUT_STEPS: [(&str, Duration); 2] = [
    ("worker-pools", tenir_sessions::door::DRAIN_WAIT),
    ("network", Duration::from_secs(60)),
];
/// The margin after a step's drain time during which a cut is still its.
const CUT_MARGIN: Duration = Duration::from_secs(30);
/// How long one exec into a caller's pod may take: curl in it gives up
/// after 70 s, and the exec itself takes a second or two.
const EXEC_WITHIN: Duration = Duration::from_secs(90);
/// Envoy's words for a connection reset or refused before the answer's
/// headers: the router's, for a connection to the actor, and the door's,
/// an Envoy too, for one to the router. The door reaches the router at its
/// Service's one address (a `STRICT_DNS` cluster), so a router pod that
/// goes ends the door's connections to it with these words.
const RESET: &str = "upstream connect error or disconnect/reset before headers";
/// Envoy's words when its cluster has no host to send to, which the door
/// says if the router's address answers with none.
const NO_HOST: &str = "no healthy upstream";

/// The answers of `try_later_of` that say the team's session driver does
/// not lead.
const NO_LEADER: [&str; 2] = [
    "the door's try later",
    "the driver's try later: a replica that does not lead",
];
/// How long, between the pause and the end of the roll, answers may say
/// that no driver leads: one change of leader. A replica that stops hands
/// its lease back and the other takes it at its next look; one that dies
/// leaves the lease to run out, one lease duration, and the other takes it
/// at its next look, within one more. Two durations of the driver's lease.
const NO_LEADER_MOST: Duration =
    Duration::from_secs(2 * tenir_packs::render::session_driver::LEASE_SECONDS);
/// How many of the suite's own execs into a caller's pod may fail before
/// what the sessions saw is not known well enough.
const SUITE_EXEC_MOST: usize = 3;

/// From the start of the pause step, its pull request's opening, which
/// comes before its merge, to the end of the roll of the workers.
fn roll_window(entry: &tenir_record::ChangelogEntry) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    let pause = entry.steps.iter().find(|s| s.id.as_str() == "pause")?;
    let roll = entry
        .steps
        .iter()
        .rfind(|s| s.id.as_str() == "worker-pools")?;
    Some((
        pause.started_at.as_jiff(),
        roll.finished_at
            .as_ref()
            .map_or_else(jiff::Timestamp::now, |t| t.as_jiff()),
    ))
}

const NOTE_A: &str = "a note of session A kept before the upgrade";
const NOTE_B: &str = "a note of session B kept before the upgrade";
const NOTE_D: &str = "a note of session D kept after the upgrade";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::at(cluster.work.join("agent-upgrade"))?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    trace.kubectl(
        cluster,
        "cluster/tenir-workers-pods.yaml",
        &["-n", "tenir-workers", "get", "pods", "-o", "yaml"],
    );
    for namespace in ["tenir-workers", "ate-system"] {
        trace.kubectl(
            cluster,
            &format!("events/{namespace}.yaml"),
            &["-n", namespace, "get", "events", "-o", "yaml"],
        );
    }
    let clean = trace.check_secrets();
    outcome?;
    clean
}

/// How a try of B's or C's was judged.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Answered,
    /// An answer that asks the caller to try again and names why, while a
    /// session resumes or makes room: the router's "still resuming", its
    /// "unavailable" or "timed out" for an actor it could not resume yet,
    /// or the driver's own "try later" in full. Which.
    RetryAsked(String),
    /// A "try later" because the team's session driver does not lead: the
    /// door's for no replica that serves, or the driver's from a replica
    /// that does not lead. Which.
    NoLeader(String),
    /// Cut before its answer, and how.
    Cut(String),
    /// The suite's own exec into the caller's pod failed: no answer of the
    /// door at all. Why.
    SuiteExec(String),
    /// Anything else, and what it was.
    Refused(String),
}

/// One try of B's or C's.
#[derive(Debug, Clone)]
struct Try {
    session: &'static str,
    /// The call it is a try of, counted from 1 for each session.
    call: usize,
    at: jiff::Timestamp,
    rc: i32,
    answer: Answer,
    kind: Kind,
    /// The lease's holder when the try was sent.
    holder: String,
}

/// What an answer is, for an agent that runs `at_once` sessions at once.
fn kind_of(rc: i32, answer: &Answer, at_once: u32) -> Kind {
    // curl's codes for a connection reset or closed with no answer.
    if matches!(rc, 52 | 55 | 56) {
        return Kind::Cut(format!("curl ended with {rc}, no answer"));
    }
    if rc != 0 {
        return Kind::Refused(format!("curl ended with {rc}"));
    }
    if (200..300).contains(&answer.status) {
        return Kind::Answered;
    }
    if answer.status == 503 && answer.body.contains(STILL_RESUMING) {
        return Kind::RetryAsked("the router's still resuming".into());
    }
    if let Some(later) = try_later_of(answer, at_once) {
        return if NO_LEADER.contains(&later) {
            Kind::NoLeader(later.into())
        } else {
            Kind::RetryAsked(later.into())
        };
    }
    // The router's own answers about the actor's resume, each with its
    // reason: unavailable (no worker has room, the router at capacity, a
    // conflict that outlived its tries) or timed out. A retry is right.
    let body = answer.body.trim();
    if body.starts_with("actor ")
        && ((answer.status == 503 && body.contains(" unavailable"))
            || (answer.status == 504 && body.ends_with("request timed out")))
    {
        return Kind::RetryAsked(format!("the router's {}: {body}", answer.status));
    }
    if matches!(answer.status, 502 | 503)
        && (answer.body.starts_with(RESET) || answer.body.trim() == NO_HOST)
    {
        return Kind::Cut(format!(
            "Envoy's {}, the router's or the door's: {}",
            answer.status,
            answer.body.trim()
        ));
    }
    let body: String = answer.body.trim().chars().take(200).collect();
    Kind::Refused(format!("{} {body:?}", answer.status))
}

/// The seconds a try waits before the next one.
fn wait_after(answer: &Answer) -> Duration {
    super::sessions::retry_after(&answer.headers)
        .map_or(Duration::from_secs(1), |s| Duration::from_secs(s.min(5)))
}

/// The calls of B and of C during the upgrade, each in a thread of its own:
/// the keeper's drive runs meanwhile.
#[derive(Clone)]
struct Watch {
    work: PathBuf,
    kubeconfig: PathBuf,
    context: String,
    at_once: u32,
    every_b: Duration,
    /// Where each try is written as it is made, so that what was seen is
    /// kept whatever stops the scenario.
    live: PathBuf,
}

impl Watch {
    /// Appends `line` to the live file of tries.
    fn write_live(&self, line: &str) {
        use std::io::Write as _;
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.live)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = written {
            println!("  could not keep a try in {}: {e}", self.live.display());
        }
    }

    fn cluster(&self) -> Cluster {
        Cluster {
            work: self.work.clone(),
            kubeconfig: self.kubeconfig.clone(),
            context: self.context.clone(),
        }
    }

    /// Session C: caller-b keeps a new note every [`C_EVERY`] until `stop`.
    /// Its tries, and the notes it was answered 201 for.
    fn run_c(self, stop: &AtomicBool) -> (Vec<Try>, Vec<String>) {
        let cluster = self.cluster();
        let b = Caller {
            cluster: &cluster,
            namespace: CALLERS,
            pod: "caller-b",
        };
        let path = format!("/{TEAM}/{AGENT}/notes");
        let mut tries = Vec::new();
        let mut kept = Vec::new();
        let mut calls = 0;
        while !stop.load(Ordering::SeqCst) {
            let began = Instant::now();
            calls += 1;
            let note = format!("note {calls} of session C");
            if self.call(
                &cluster,
                &b,
                "C",
                calls,
                "POST",
                &path,
                Some(&note),
                &mut tries,
            ) {
                kept.push(note);
            }
            if let Some(rest) = C_EVERY.checked_sub(began.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        (tries, kept)
    }

    /// Session B: caller-a reads its notes every `every_b` until `stop`, in
    /// a loop of its own, so that a long call of C's never leaves B idle.
    fn run_b(self, stop: &AtomicBool) -> Vec<Try> {
        let cluster = self.cluster();
        let a = Caller {
            cluster: &cluster,
            namespace: CALLERS,
            pod: "caller-a",
        };
        let path = format!("/{TEAM}/{AGENT}/notes");
        let mut tries = Vec::new();
        let mut calls = 0;
        while !stop.load(Ordering::SeqCst) {
            let began = Instant::now();
            calls += 1;
            self.call(&cluster, &a, "B", calls, "GET", &path, None, &mut tries);
            if let Some(rest) = self.every_b.checked_sub(began.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        tries
    }

    /// One call, tried until it is answered or [`CALL_WITHIN`] has passed:
    /// whether it was answered. Each try is kept.
    #[allow(clippy::too_many_arguments)]
    fn call(
        &self,
        cluster: &Cluster,
        caller: &Caller<'_>,
        session: &'static str,
        call: usize,
        method: &str,
        path: &str,
        body: Option<&str>,
        tries: &mut Vec<Try>,
    ) -> bool {
        let name = format!("upg-{}", session.to_lowercase());
        let began = Instant::now();
        loop {
            let holder = cluster
                .kubectl(&[
                    "--request-timeout=10s",
                    "-n",
                    RUNS,
                    "get",
                    "lease",
                    LEASE,
                    "-o",
                    "jsonpath={.spec.holderIdentity}",
                ])
                .unwrap_or_else(|e| format!("not read: {e:#}"));
            let at = jiff::Timestamp::now();
            let (rc, answer) =
                match caller.exchange_within(&name, method, path, body, true, Some(EXEC_WITHIN)) {
                    Ok(got) => got,
                    Err(e) => (
                        -1,
                        Answer {
                            status: 0,
                            seconds: 0.0,
                            headers: String::new(),
                            body: format!("kubectl exec failed: {e:#}"),
                        },
                    ),
                };
            let kind = if rc == -1 {
                // The suite's own exec into the caller's pod, not the door.
                Kind::SuiteExec(answer.body.chars().take(300).collect())
            } else {
                kind_of(rc, &answer, self.at_once)
            };
            let answered = kind == Kind::Answered;
            if kind != Kind::Answered {
                println!(
                    "  session {session}, call {call}: {} {} ({kind:?})",
                    answer.status,
                    answer.body.trim().chars().take(120).collect::<String>()
                );
            }
            let wait = wait_after(&answer);
            self.write_live(&format!(
                "{at} session {session} call {call}: curl {rc} status {} in {:.3} s, lease held by {holder}; {kind:?}; body {:?}\n",
                answer.status,
                answer.seconds,
                answer.body.trim().chars().take(300).collect::<String>()
            ));
            tries.push(Try {
                session,
                call,
                at,
                rc,
                answer,
                kind,
                holder,
            });
            if answered || began.elapsed() > CALL_WITHIN {
                return answered;
            }
            std::thread::sleep(wait);
        }
    }
}

/// Reads session B's state in Agent Substrate once the upgrade's
/// `worker-pools` step reaches main, which is when the workers begin to
/// roll: the record on main says the step it is at only once the pull
/// request that opens it has merged.
struct RollWatch {
    cluster: Cluster,
    bare: PathBuf,
    /// Session B's actor.
    uid: String,
    handle: tokio::runtime::Handle,
}

impl RollWatch {
    /// When B was read and its state, as Agent Substrate names it; why it
    /// could not be read; or nothing when the step never reached main
    /// before `stop`. Main is looked at every 2 s.
    fn run(self, stop: &AtomicBool) -> Option<Result<(jiff::Timestamp, String), String>> {
        while !stop.load(Ordering::SeqCst) {
            let at_roll = common::head_record(&self.bare).ok().is_some_and(|head| {
                head.platforms
                    .get(&lab())
                    .and_then(|p| p.component("agent-substrate"))
                    .and_then(|c| c.change.as_ref())
                    .is_some_and(|c| c.step.as_str() == "worker-pools")
            });
            if at_roll {
                let api = Api::default();
                let read = self.handle.block_on(async {
                    let control = api.control(&self.cluster).await?;
                    let listed = control.list_actors(TEAM).await?;
                    anyhow::Ok(
                        listed
                            .iter()
                            .find(|a| a.uid() == self.uid)
                            .map(|a| a.state().as_str_name().to_owned()),
                    )
                });
                let at = jiff::Timestamp::now();
                return Some(match read {
                    Ok(Some(state)) => Ok((at, state)),
                    Ok(None) => Err("Agent Substrate lists no actor of B's".to_owned()),
                    Err(e) => Err(format!("{e:#}")),
                });
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        None
    }
}

/// Ends B's and C's calls when dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The step of the upgrade running at `at`, as the changelog's entry has
/// each step's start and finish.
fn step_at(entry: &tenir_record::ChangelogEntry, at: jiff::Timestamp) -> String {
    entry
        .steps
        .iter()
        .rev()
        .find(|s| s.started_at.as_jiff() <= at)
        .map_or_else(
            || "before the upgrade".to_owned(),
            |s| match &s.finished_at {
                Some(end) if end.as_jiff() < at => format!("after {}", s.id),
                _ => s.id.to_string(),
            },
        )
}

/// The step of [`CUT_STEPS`] that may have cut a request sent at `at`: one
/// that had started and had not been done for longer than its drain time
/// and [`CUT_MARGIN`].
fn cut_by(entry: &tenir_record::ChangelogEntry, at: jiff::Timestamp) -> Option<&'static str> {
    CUT_STEPS.iter().find_map(|(id, drain)| {
        let tail = jiff::SignedDuration::try_from(*drain + CUT_MARGIN).ok()?;
        entry
            .steps
            .iter()
            .filter(|s| s.id.as_str() == *id)
            .any(|s| {
                s.started_at.as_jiff() <= at
                    && s.finished_at
                        .as_ref()
                        .is_none_or(|end| end.as_jiff().checked_add(tail).is_ok_and(|e| at <= e))
            })
            .then_some(*id)
    })
}

/// The bounds within which a cut is allowed, in words.
fn cut_bounds() -> String {
    let each: Vec<String> = CUT_STEPS
        .iter()
        .map(|(id, drain)| {
            format!(
                "during {id} and up to {} s after it is done",
                (*drain + CUT_MARGIN).as_secs()
            )
        })
        .collect();
    format!("a cut is allowed {}", each.join(", and "))
}

/// The faults in B's and C's tries, judged against the steps then running,
/// and a line for each kind of answer that was not a plain one.
fn judge_tries(
    tries: &[Try],
    entry: Option<&tenir_record::ChangelogEntry>,
) -> (Vec<String>, Vec<String>) {
    let mut faults = Vec::new();
    let mut said = Vec::new();
    let mut no_leader: Vec<&Try> = Vec::new();
    let mut suite_exec = 0;
    let step = |t: &Try| entry.map_or_else(|| "unknown".to_owned(), |e| step_at(e, t.at));
    for t in tries {
        let line = format!(
            "session {} call {} at {} during {}: {} in {:.3} s, {:?}",
            t.session,
            t.call,
            t.at,
            step(t),
            t.answer.status,
            t.answer.seconds,
            t.kind
        );
        match &t.kind {
            Kind::Answered => {
                if t.session == "B" {
                    match notes_of(&t.answer.body) {
                        Ok(notes) if notes == [NOTE_B] => {}
                        other => faults.push(format!("{line}: B read {other:?}, not its note")),
                    }
                }
            }
            Kind::RetryAsked(_) => said.push(line),
            Kind::NoLeader(_) => {
                said.push(line);
                no_leader.push(t);
            }
            Kind::SuiteExec(_) => {
                said.push(format!("{line}: the suite's own, not the door's"));
                suite_exec += 1;
            }
            Kind::Cut(_) => match entry.and_then(|e| cut_by(e, t.at)) {
                Some(by) => said.push(format!("{line}: cut by the {by} step")),
                None => faults.push(format!(
                    "{line}: a request cut outside the steps that replace the workers or the router, {}",
                    cut_bounds()
                )),
            },
            Kind::Refused(_) => faults.push(format!("{line}: an answer the design does not allow")),
        }
    }
    if suite_exec > SUITE_EXEC_MOST {
        faults.push(format!(
            "the suite's own exec into a caller's pod failed {suite_exec} times, more than {SUITE_EXEC_MOST}: what the sessions saw is not known"
        ));
    }
    // From the pause to the end of the roll every team's driver leads: no
    // leader is allowed then only as long as one change of leader takes.
    if let Some(window) = entry.and_then(roll_window) {
        let within: Vec<&&Try> = no_leader
            .iter()
            .filter(|t| t.at >= window.0 && t.at <= window.1)
            .collect();
        if let (Some(first), Some(last)) = (within.first(), within.last()) {
            let span = last.at.duration_since(first.at).unsigned_abs();
            if span > NO_LEADER_MOST {
                faults.push(format!(
                    "{} answers said no driver leads between the pause and the end of the roll, from {} to {}, {:.0} s: longer than one change of leader, {} s",
                    within.len(),
                    first.at,
                    last.at,
                    span.as_secs_f64(),
                    NO_LEADER_MOST.as_secs()
                ));
            }
        }
    }
    // A call cut more than once, or never answered.
    let calls: std::collections::BTreeSet<(&str, usize)> =
        tries.iter().map(|t| (t.session, t.call)).collect();
    for (session, call) in calls {
        let of: Vec<&Try> = tries
            .iter()
            .filter(|t| t.session == session && t.call == call)
            .collect();
        let cuts = of.iter().filter(|t| matches!(t.kind, Kind::Cut(_))).count();
        if cuts > 1 {
            faults.push(format!(
                "session {session} call {call} was cut {cuts} times; the design allows once"
            ));
        }
        if of.last().is_some_and(|t| t.kind != Kind::Answered) {
            faults.push(format!(
                "session {session} call {call} was not answered within {} s of tries ({} tries)",
                CALL_WITHIN.as_secs(),
                of.len()
            ));
        }
    }
    (faults, said)
}

/// What B's and C's tries were, one line each, for the trace.
fn tries_text(tries: &[Try], entry: Option<&tenir_record::ChangelogEntry>) -> String {
    let mut out = String::new();
    for t in tries {
        let step = entry.map_or_else(|| "unknown".to_owned(), |e| step_at(e, t.at));
        out.push_str(&format!(
            "{} session {} call {} during {step}: curl {} status {} in {:.3} s, lease held by {}; {:?}\n",
            t.at, t.session, t.call, t.rc, t.answer.status, t.answer.seconds, t.holder, t.kind
        ));
        if t.kind != Kind::Answered {
            out.push_str(&format!(
                "  headers:\n{}  body: {:?}\n",
                t.answer.headers, t.answer.body
            ));
        }
    }
    out
}

/// The upgrade's entry in the record.
fn upgrade_entry(record: &tenir_record::Snapshot) -> Option<&tenir_record::ChangelogEntry> {
    record
        .changelog
        .iter()
        .find(|((c, id), _)| c == &lab() && id.as_str().starts_with("upgrade-agent-substrate"))
        .map(|(_, e)| e)
}

/// The keeper's own words that no step that restarts the pool's workers
/// opened while a team's driver did not lead: the steps before the pause and
/// the roll each carry a passed drivers' check naming the team and the step
/// that opened, and no step a failed one.
fn drivers_led(entry: &tenir_record::ChangelogEntry, trace: &Trace) -> anyhow::Result<()> {
    for (before, opens) in [("node-agent", "pause"), ("pause", "worker-pools")] {
        let step = entry
            .steps
            .iter()
            .rfind(|s| s.id.as_str() == before)
            .with_context(|| format!("the {before} step is not in the upgrade's entry"))?;
        let check = step
            .checks
            .iter()
            .find(|c| c.name == tenir_keeper::DRIVERS_CHECK)
            .with_context(|| {
                format!(
                    "the {before} step's evidence has no {} check: the keeper did not say the drivers led as the {opens} step opened",
                    tenir_keeper::DRIVERS_CHECK
                )
            })?;
        ensure!(
            check.result == CheckResult::Passed
                && check.evidence.starts_with(tenir_keeper::DRIVERS_LED)
                && check.evidence.contains(TEAM)
                && check.evidence.contains(&format!("the {opens} step")),
            "the {before} step's {} check: {:?} {}",
            tenir_keeper::DRIVERS_CHECK,
            check.result,
            check.evidence
        );
        trace.say(format!(
            "DRIVERS: the keeper's evidence of the {before} step, at {}: {}",
            check.at, check.evidence
        ));
    }
    let failed: Vec<String> = entry
        .steps
        .iter()
        .flat_map(|s| {
            s.checks
                .iter()
                .filter(|c| {
                    c.name == tenir_keeper::DRIVERS_CHECK && c.result != CheckResult::Passed
                })
                .map(move |c| format!("{}: {}", s.id, c.evidence))
        })
        .collect();
    ensure!(
        failed.is_empty(),
        "a step of the upgrade failed for the drivers: {failed:?}"
    );
    Ok(())
}

/// The session `session` of `caller`, opened by a note kept in it: the one
/// actor that Agent Substrate holds after it and not in `before`.
#[allow(clippy::too_many_arguments)]
async fn opened(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    calls: &mut Calls<'_>,
    caller: &Caller<'_>,
    (session, note): (&str, &str),
    before: &[Session],
) -> anyhow::Result<Session> {
    let (wrote, _) = patiently(
        calls,
        session,
        &format!("{} keeps a note in session {session}", caller.pod),
        caller,
        "POST",
        &format!("/{TEAM}/{AGENT}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "the note in {session}: {} {}",
        wrote.status,
        wrote.body
    );
    let after = sessions(cluster, api, trace, &format!("after {session}'s note")).await?;
    let new: Vec<&Session> = after
        .iter()
        .filter(|s| !before.iter().any(|b| b.uid == s.uid))
        .collect();
    ensure!(
        new.len() == 1,
        "the note in {session} made {} new sessions: {new:?}",
        new.len()
    );
    Ok(new[0].clone())
}

/// The worker pod each of `uids`, actors of notes' sessions, runs on, as
/// Agent Substrate lists them: its state and its worker pod, empty when it
/// has none. Kept in the trace as `substrate/workers-<when>.txt`.
async fn workers_of(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    when: &str,
    uids: &[(&str, &str)],
) -> anyhow::Result<Vec<(String, String, String)>> {
    let control = api.control(cluster).await?;
    let listed = control.list_actors(TEAM).await?;
    let mut out = Vec::new();
    for (session, uid) in uids {
        let (state, worker) = listed
            .iter()
            .find(|a| a.uid() == *uid)
            .map(|a| {
                let worker = a
                    .status
                    .as_ref()
                    .and_then(|s| s.worker_assignment.as_ref())
                    .map(|w| w.worker_pod.clone())
                    .unwrap_or_default();
                (a.state().as_str_name().to_owned(), worker)
            })
            .unwrap_or_else(|| ("not listed".to_owned(), String::new()));
        out.push(((*session).to_owned(), state, worker));
    }
    let text: Vec<String> = out
        .iter()
        .map(|(s, state, w)| format!("{s} {state} on {w:?}"))
        .collect();
    trace.write(
        &format!(
            "substrate/workers-{}.txt",
            when.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ),
        &(text.join("\n") + "\n"),
    );
    Ok(out)
}

/// The names of the pool's workers that stay, as `substrate_upgrade`
/// reads them: those marked for deletion are left out.
fn pool_workers(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    Ok(substrate_upgrade::pool_workers(cluster)?
        .into_iter()
        .map(|(name, _)| name)
        .collect())
}

/// The longest call of `session` that began during the roll of the
/// workers, from its first try to its last answer: the call, when it
/// began, and its seconds.
fn longest_during_roll(
    tries: &[Try],
    entry: &tenir_record::ChangelogEntry,
    session: &str,
) -> Option<(usize, jiff::Timestamp, f64)> {
    let roll = entry
        .steps
        .iter()
        .rfind(|s| s.id.as_str() == "worker-pools")?;
    let (start, end) = (
        roll.started_at.as_jiff(),
        roll.finished_at.as_ref()?.as_jiff(),
    );
    let calls: std::collections::BTreeSet<usize> = tries
        .iter()
        .filter(|t| t.session == session)
        .map(|t| t.call)
        .collect();
    calls
        .into_iter()
        .filter_map(|call| {
            let of: Vec<&Try> = tries
                .iter()
                .filter(|t| t.session == session && t.call == call)
                .collect();
            let first = of.first()?;
            let last = of.last()?;
            if first.at < start || first.at > end {
                return None;
            }
            let seconds = last.at.duration_since(first.at).as_secs_f64() + last.answer.seconds;
            Some((call, first.at, seconds))
        })
        .max_by(|a, b| a.2.total_cmp(&b.2))
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    // 0. No Agent Substrate but the one the previous packs build.
    substrate_upgrade::take_substrate_away(cluster).await?;
    for name in PACKS {
        crate::packs::previous(name)?;
    }
    let older = common::packs()?
        .get("agent-substrate")
        .context("the previous packs")?
        .pin
        .version()
        .to_owned();
    trace.say(format!(
        "the platform is built with the previous packs of {PACKS:?}: Agent Substrate {older}"
    ));

    // 1. notes, placed by the product's own path at the previous release.
    let placed = place_notes(cluster, trace, |declared| {
        let text = String::from_utf8(declared)?;
        ensure!(
            text.contains(EXPIRY.0),
            "the fixture's declaration does not say {:?}",
            EXPIRY.0
        );
        Ok(text.replacen(EXPIRY.0, EXPIRY.1, 1).into_bytes())
    })
    .await?;
    let mut keeper = placed.keeper;
    let bare = placed.bare;
    let built = common::head_record(&bare)?;
    let at = substrate_upgrade::versions(&built)?;
    ensure!(
        at == [older.as_str(), older.as_str()],
        "the platform is built at {older}: {at:?}"
    );
    trace.say(format!(
        "notes is placed and the platform built at Agent Substrate {older}, by the keeper with the previous packs"
    ));
    // place_notes made the callers, and returned once Tenir let them in,
    // after notes' trial.
    let text = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "configmap",
        AGENT,
        "-o",
        "jsonpath={.data.agent\\.yaml}",
    ])?;
    let file = AgentFile::read(&text).map_err(|e| anyhow::anyhow!("the agent's file: {e:?}"))?;
    let settings = &file.settings;
    let suspend_after = Duration::from_secs(settings.suspend_after.seconds());
    let at_once = settings.at_once;
    trace.say(format!(
        "notes, as its file says: suspendAfter {} s, sessions.max {}, atOnce {at_once}, expireAfter {} s",
        suspend_after.as_secs(),
        settings.sessions.max,
        settings.sessions.expire_after.seconds()
    ));
    ensure!(
        settings.sessions.max >= 3 && at_once >= 2,
        "the scenario's three sessions need sessions.max 3 and atOnce 2 at least"
    );

    // 2. Sessions A, B and C.
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let b = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-b",
    };
    let api = Api::default();
    let mut calls = Calls { trace, n: 0 };
    let path = format!("/{TEAM}/{AGENT}/notes");
    let none = sessions(cluster, &api, trace, "before session A").await?;
    ensure!(
        none.is_empty(),
        "no session of notes before the scenario's, and Agent Substrate holds {none:?}"
    );
    let session_a = opened(
        cluster,
        &api,
        trace,
        &mut calls,
        &a,
        ("upg-a", NOTE_A),
        &none,
    )
    .await?;
    let waited = wait_for(
        cluster,
        &api,
        trace,
        "session A is suspended",
        suspend_after + Duration::from_secs(45),
        |now| {
            now.iter()
                .any(|s| s.uid == session_a.uid && s.state == ate::ActorState::Suspended)
        },
    )
    .await?;
    trace.say(format!(
        "A: caller-a's note kept in session upg-a, actor {}; it read SUSPENDED after {:.0} s, a snapshot written before the upgrade",
        session_a.name,
        waited.as_secs_f64()
    ));
    let now = sessions(cluster, &api, trace, "after A's suspend").await?;
    let session_b = opened(
        cluster,
        &api,
        trace,
        &mut calls,
        &a,
        ("upg-b", NOTE_B),
        &now,
    )
    .await?;
    trace.say(format!(
        "B: caller-a's note kept in session upg-b, actor {}, read again every {} s so that it runs when the workers roll",
        session_b.name,
        (suspend_after / 2).as_secs()
    ));
    let now = sessions(cluster, &api, trace, "after B's note").await?;
    let session_c = opened(
        cluster,
        &api,
        trace,
        &mut calls,
        &b,
        ("upg-c", "note 0 of session C"),
        &now,
    )
    .await?;
    trace.say(format!(
        "C: caller-b's first note kept in session upg-c, actor {}; from now on it keeps a note every {} s",
        session_c.name,
        C_EVERY.as_secs()
    ));

    // Where each session runs before the upgrade, and the pool's workers.
    let pool_before = pool_workers(cluster)?;
    let before = workers_of(
        cluster,
        &api,
        trace,
        "before the upgrade",
        &[
            ("A", &session_a.uid),
            ("B", &session_b.uid),
            ("C", &session_c.uid),
        ],
    )
    .await?;
    trace.say(format!(
        "WORKERS before the upgrade: the pool's pods {pool_before:?}; the sessions {before:?}"
    ));

    // B and C call from now on, through the whole upgrade, so that B is
    // still running when the workers roll.
    let stop = Arc::new(AtomicBool::new(false));
    let watch = Watch {
        work: cluster.work.clone(),
        kubeconfig: cluster.kubeconfig.clone(),
        context: cluster.context.clone(),
        at_once,
        every_b: suspend_after / 2,
        live: trace.dir.join("session-b-c-live.txt"),
    };
    let (stopping, watch_b) = (Arc::clone(&stop), watch.clone());
    let watching_c = std::thread::spawn(move || watch.run_c(&stopping));
    let stopping = Arc::clone(&stop);
    let watching_b = std::thread::spawn(move || watch_b.run_b(&stopping));
    let roll = RollWatch {
        cluster: Cluster {
            work: cluster.work.clone(),
            kubeconfig: cluster.kubeconfig.clone(),
            context: cluster.context.clone(),
        },
        bare: bare.clone(),
        uid: session_b.uid.clone(),
        handle: tokio::runtime::Handle::current(),
    };
    let stopping = Arc::clone(&stop);
    let watching_roll = std::thread::spawn(move || roll.run(&stopping));
    // A step below that fails ends the calls too.
    let _stops = StopOnDrop(Arc::clone(&stop));

    // 3. The new release, and the keeper through its steps while B and C
    // call.
    for name in PACKS {
        crate::packs::forget(name);
    }
    keeper.packs = common::packs()?;
    let (newer, images) = substrate_upgrade::release_of(&keeper.packs)?;
    ensure!(newer != older, "the new release moves Agent Substrate");
    substrate_upgrade::copy_release(&keeper.packs, &built)?;
    trace.say(format!(
        "the new release is available: Agent Substrate moves from {older} to {newer}"
    ));
    let installed = cluster.kubectl(substrate_upgrade::INSTALL_JOB)?;
    for (at, said) in crate::keeper::held_for_drivers() {
        trace.say(format!(
            "the keeper held the build for the session drivers at {at}: {said}"
        ));
    }
    let upgrade_began = Instant::now();
    let drive = crate::keeper::drive(&keeper, cluster, "avery", UPGRADE_WITHIN).await;
    // When the keeper went idle: Argo CD still prunes what the upgrade's
    // last change took out of the record.
    let idle_at = Instant::now();
    stop.store(true, Ordering::SeqCst);
    let (mut tries, kept) = watching_c
        .join()
        .map_err(|_| anyhow::anyhow!("the thread of C's calls panicked"))?;
    tries.extend(
        watching_b
            .join()
            .map_err(|_| anyhow::anyhow!("the thread of B's calls panicked"))?,
    );
    tries.sort_by_key(|t| t.at);
    let b_at_roll = watching_roll
        .join()
        .map_err(|_| anyhow::anyhow!("the thread that read B at the roll panicked"))?;
    trace.say(format!(
        "the keeper went idle {:.0} s after the new release was available{}",
        upgrade_began.elapsed().as_secs_f64(),
        match &drive {
            Ok(_) => String::new(),
            Err(e) => format!(", with an error: {e:#}"),
        }
    ));
    let head = common::head_record(&bare)?;
    let entry = upgrade_entry(&head);
    trace.write("session-b-c.txt", &tries_text(&tries, entry));
    // Where B and C run once the calls have stopped, a second later: both
    // were called within the last suspendAfter, so both still run.
    let pool_after = pool_workers(cluster);
    let after = workers_of(
        cluster,
        &api,
        trace,
        "after the upgrade",
        &[("B", &session_b.uid), ("C", &session_c.uid)],
    )
    .await;
    // A drive that failed still has what the sessions saw judged and said
    // below, before its error ends the scenario.
    let (opened_titles, drive_error) = match drive {
        Ok(titles) => (titles, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    for title in &opened_titles {
        trace.say(format!("the keeper opened: {title}"));
    }

    // 4. Each judged on its own.
    let failed = std::cell::RefCell::new(Vec::new());
    let judged = |step: &str, outcome: anyhow::Result<()>| {
        if let Err(e) = outcome {
            trace.say(format!("FAILED, {step}: {e:#}"));
            failed.borrow_mut().push(format!("{step}: {e:#}"));
        }
    };
    let held = crate::keeper::held_for_drivers();
    for (at, said) in &held {
        trace.say(format!("DRIVERS: the keeper held a step at {at}: {said}"));
    }
    if held.is_empty() {
        trace.say("DRIVERS: the keeper gave no hold for the session drivers as its status");
    }
    judged(
        "the keeper's words for the drivers",
        entry
            .context("the upgrade's changelog entry")
            .and_then(|e| drivers_led(e, trace)),
    );
    judged("session B running as the workers rolled", {
        let said = match &b_at_roll {
            Some(Ok((at, state))) => format!(
                "B: Agent Substrate read session B {state} at {at}, as the worker-pools step reached main"
            ),
            Some(Err(why)) => format!("B: its state as the workers rolled was not read: {why}"),
            None => "B: the worker-pools step never reached main while B and C called".to_owned(),
        };
        trace.say(said.clone());
        match &b_at_roll {
            Some(Ok((_, state))) if state == ate::ActorState::Running.as_str_name() => Ok(()),
            _ => Err(anyhow::anyhow!("{said}: the roll did not find B running")),
        }
    });
    trace.say(format!(
        "CUTS: {}, each the step's drain time and a margin of {} s; once in a call",
        cut_bounds(),
        CUT_MARGIN.as_secs()
    ));
    judged("B and C moved to new workers", {
        let moved = || -> anyhow::Result<()> {
            let pool_after = pool_after.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
            let after = after.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
            trace.say(format!(
                "WORKERS after the upgrade: the pool's pods {pool_after:?}; B and C {after:?}"
            ));
            let mut wrong = Vec::new();
            for session in ["B", "C"] {
                let was = before
                    .iter()
                    .find(|(s, _, _)| s == session)
                    .map(|(_, _, w)| w.as_str())
                    .unwrap_or_default();
                let (state, now) = after
                    .iter()
                    .find(|(s, _, _)| s == session)
                    .map(|(_, state, w)| (state.as_str(), w.as_str()))
                    .unwrap_or(("not read", ""));
                let line = format!(
                    "{session} ran on {was:?} before the upgrade, and reads {state} on {now:?} after it"
                );
                trace.say(format!("WORKERS: {line}"));
                if was.is_empty() || !pool_before.iter().any(|p| p == was) {
                    wrong.push(format!("{line}: no worker of the pool before the upgrade"));
                } else if pool_after.iter().any(|p| p == was) {
                    wrong.push(format!("{line}: its old worker is still in the pool"));
                }
                if now.is_empty() || !pool_after.iter().any(|p| p == now) {
                    wrong.push(format!("{line}: no worker of the pool after the upgrade"));
                } else if pool_before.iter().any(|p| p == now) {
                    wrong.push(format!("{line}: it runs on a worker from before the roll"));
                }
            }
            // The driver's own lines that it suspended B and C for a
            // draining worker: the resume the router then held inside a
            // plain answer.
            let log = super::fault_worker::driver_log(cluster)?;
            trace.write("driver-after-the-upgrade.log", &log);
            for (session, actor) in [("B", &session_b.name), ("C", &session_c.name)] {
                let suspends = super::fault_worker::suspends_of(&log, actor);
                let draining: Vec<&str> = suspends
                    .iter()
                    .filter(|(why, _)| *why == "Draining")
                    .map(|(_, line)| line.trim())
                    .collect();
                trace.say(format!(
                    "WORKERS: the driver's log says it suspended {session} ({actor}) for a draining worker {} times: {draining:?}",
                    draining.len()
                ));
                if draining.is_empty() {
                    wrong.push(format!(
                        "the driver's log says no suspend of {session} ({actor}) for a draining worker: its move was not the drain's"
                    ));
                }
            }
            if let Some(entry) = entry {
                for session in ["B", "C"] {
                    let line = match longest_during_roll(&tries, entry, session) {
                        Some((call, at, seconds)) => format!(
                            "the longest call of {session} that began during the roll of the workers: call {call} at {at}, {seconds:.3} s from its first try to its answer"
                        ),
                        None => {
                            format!("no call of {session} began during the roll of the workers")
                        }
                    };
                    trace.say(format!("WORKERS: {line}"));
                    super::sessions::notice("agent-upgrade", &line);
                }
            }
            ensure!(wrong.is_empty(), "{}", wrong.join("; "));
            Ok(())
        };
        moved()
    });
    let (faults, said) = judge_tries(&tries, entry);
    let of = |session: &str| {
        let mine: Vec<&Try> = tries.iter().filter(|t| t.session == session).collect();
        let calls = mine.iter().map(|t| t.call).max().unwrap_or(0);
        let not: Vec<&Try> = mine
            .iter()
            .copied()
            .filter(|t| t.kind != Kind::Answered)
            .collect();
        format!(
            "{calls} calls, {} tries, {} answers that were not a plain one: {} retries asked, {} without a leading driver, {} cut, {} refused, {} failed execs of the suite's own; a resume that the router holds inside the answer's time reads as a plain answer",
            mine.len(),
            not.len(),
            not.iter()
                .filter(|t| matches!(t.kind, Kind::RetryAsked(_)))
                .count(),
            not.iter()
                .filter(|t| matches!(t.kind, Kind::NoLeader(_)))
                .count(),
            not.iter()
                .filter(|t| matches!(t.kind, Kind::Cut(_)))
                .count(),
            not.iter()
                .filter(|t| matches!(t.kind, Kind::Refused(_)))
                .count(),
            not.iter()
                .filter(|t| matches!(t.kind, Kind::SuiteExec(_)))
                .count(),
        )
    };
    let line_b = format!("B during the upgrade: {}", of("B"));
    let line_c = format!(
        "C during the upgrade: {}; {} notes answered 201",
        of("C"),
        kept.len()
    );
    for line in [&line_b, &line_c] {
        trace.say(line.clone());
        super::sessions::notice("agent-upgrade", line);
    }
    for line in &said {
        trace.say(format!("ALLOWED: {line}"));
    }
    judged("what B and C saw during the upgrade", {
        for fault in &faults {
            trace.say(format!("NOT ALLOWED: {fault}"));
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(anyhow::anyhow!("{}", faults.join("; ")))
        }
    });

    // A failed drive leaves the platform not as the judgements after this
    // need: its error ends the scenario, with the failures judged above.
    if let Some(e) = drive_error {
        let failed = failed.borrow();
        return Err(if failed.is_empty() {
            e
        } else {
            e.context(format!("and, judged before: {}", failed.join("; ")))
        });
    }
    judged(
        "Agent Substrate's move",
        substrate_upgrade::moved(cluster, &head, &opened_titles, &newer, &images, &installed),
    );
    judged(
        "every step of the upgrade passed",
        entry
            .context("the upgrade's changelog entry")
            .and_then(|e| {
                let not: Vec<String> = e
                    .steps
                    .iter()
                    .filter(|s| s.result != Some(StepResult::Passed))
                    .map(|s| format!("{} {:?}", s.id, s.result))
                    .collect();
                ensure!(not.is_empty(), "steps that did not pass: {not:?}");
                Ok(())
            }),
    );

    // After the last step: A, B, C, then a new session.
    judged(
        "session A after the upgrade",
        async {
            let now = sessions(cluster, &api, trace, "A after the upgrade").await?;
            let still = now
                .iter()
                .find(|s| s.uid == session_a.uid)
                .context("session A's actor is gone")?;
            ensure!(
                still.state == ate::ActorState::Suspended,
                "session A reads {:?} before its read, not SUSPENDED",
                still.state
            );
            let (read, took) = patiently(
                &mut calls,
                "upg-a",
                "caller-a reads session A after the upgrade",
                &a,
                "GET",
                &path,
                None,
            )?;
            ensure!(
                read.status == 200 && notes_of(&read.body)? == [NOTE_A],
                "session A read {} {:?}",
                read.status,
                read.body
            );
            let now = sessions(cluster, &api, trace, "A after its read").await?;
            ensure!(
                now.iter().any(|s| s.uid == session_a.uid
                    && s.state == ate::ActorState::Running),
                "session A's actor {} does not run after its read: {now:?}",
                session_a.name
            );
            let a_now =
                workers_of(cluster, &api, trace, "A after its read", &[("A", &session_a.uid)])
                    .await?;
            let worker = a_now.first().map(|(_, _, w)| w.clone()).unwrap_or_default();
            trace.say(format!("WORKERS: A runs on {worker:?} after its read"));
            ensure!(
                !worker.is_empty() && !pool_before.contains(&worker),
                "session A runs on {worker:?} after its read, not on a worker of the new pool"
            );
            trace.say(format!(
                "A: still SUSPENDED as actor {} after the upgrade, it read its note in {took:.1} s: a snapshot written at Agent Substrate {older}, resumed at {newer} on the new workers; both releases apply the same sandbox configuration, so this shows a snapshot that survives the upgrade's rolls, not one read under a new configuration",
                session_a.name
            ));
            Ok(())
        }
        .await,
    );
    judged(
        "session B after the upgrade",
        (|| {
            let (read, _) = patiently(
                &mut calls,
                "upg-b",
                "caller-a reads session B after the upgrade",
                &a,
                "GET",
                &path,
                None,
            )?;
            ensure!(
                read.status == 200 && notes_of(&read.body)? == [NOTE_B],
                "session B read {} {:?}",
                read.status,
                read.body
            );
            trace.say("B: it read its note after the upgrade");
            Ok(())
        })(),
    );
    judged(
        "session C after the upgrade",
        async {
            let (read, _) = patiently(
                &mut calls,
                "upg-c",
                "caller-b reads session C after the upgrade",
                &b,
                "GET",
                &path,
                None,
            )?;
            ensure!(
                read.status == 200,
                "session C read {} {:?}",
                read.status,
                read.body
            );
            let notes = notes_of(&read.body)?;
            let first = "note 0 of session C".to_owned();
            let lost: Vec<&String> = std::iter::once(&first)
                .chain(kept.iter())
                .filter(|n| !notes.contains(n))
                .collect();
            ensure!(
                lost.is_empty(),
                "session C lost notes it was answered 201 for: {lost:?}"
            );
            trace.say(format!(
                "C: it read every note it was answered 201 for, {} of them, {} notes in all",
                kept.len() + 1,
                notes.len()
            ));
            let (ended, _) = patiently(
                &mut calls,
                "upg-c",
                "caller-b ends session C",
                &b,
                "DELETE",
                &format!("/{TEAM}/{AGENT}/_tenir/session"),
                None,
            )?;
            ensure!(
                ended.status == 204,
                "the end of C: {} {}",
                ended.status,
                ended.body
            );
            wait_for(
                cluster,
                &api,
                trace,
                "session C is gone",
                Duration::from_secs(60),
                |now| !now.iter().any(|s| s.uid == session_c.uid),
            )
            .await?;
            trace.say("C: ended, 204, and gone from Agent Substrate");
            Ok(())
        }
        .await,
    );
    judged(
        "a new session after the upgrade",
        async {
            let now = sessions(cluster, &api, trace, "before session D").await?;
            let d = opened(
                cluster,
                &api,
                trace,
                &mut calls,
                &a,
                ("upg-d", NOTE_D),
                &now,
            )
            .await?;
            let (read, _) = patiently(
                &mut calls,
                "upg-d",
                "caller-a reads session D",
                &a,
                "GET",
                &path,
                None,
            )?;
            ensure!(
                read.status == 200 && notes_of(&read.body)? == [NOTE_D],
                "session D read {} {:?}",
                read.status,
                read.body
            );
            trace.say(format!(
                "D: a new session after the upgrade, actor {}, kept its note and read it back",
                d.name
            ));
            Ok(())
        }
        .await,
    );
    judged(
        "notes still placed and served",
        async {
            let head = common::head_record(&bare)?;
            let placed: Vec<String> = head.platforms[&lab()]
                .agents
                .iter()
                .map(|a| a.workload.to_string())
                .collect();
            ensure!(placed == ["growth/notes"], "placed agents: {placed:?}");
            // The upgrade's last change takes its Jobs and their settings
            // out of the record, and Argo CD prunes them after the merge,
            // one by one: until then `unexplained-objects` names them. The
            // keeper itself asks these checks of nobody, so the scenario
            // asks again every 10 s, for at most ONE_STATUS, as agent-first
            // waits for them; each failing round is kept.
            let mut rounds = String::new();
            let (checks, lines) = loop {
                let checks = keeper
                    .checker
                    .platform(&head, &lab(), &keeper.packs)
                    .await;
                let lines: Vec<String> = checks
                    .iter()
                    .map(|c| format!("{} {:?}: {}", c.name, c.result, c.evidence))
                    .collect();
                let passed = checks.iter().all(|c| c.result == CheckResult::Passed);
                if passed || idle_at.elapsed() > super::ONE_STATUS {
                    break (checks, lines);
                }
                rounds.push_str(&format!(
                    "-- {:.0} s after the keeper went idle, not all passed:\n{}\n",
                    idle_at.elapsed().as_secs_f64(),
                    lines
                        .iter()
                        .zip(&checks)
                        .filter(|(_, c)| c.result != CheckResult::Passed)
                        .map(|(l, _)| l.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
                tokio::time::sleep(Duration::from_secs(10)).await;
            };
            if !rounds.is_empty() {
                trace.write("keeper/platform-checks-after-before.txt", &rounds);
            }
            trace.say(format!(
                "the keeper's platform checks, asked every 10 s from when the keeper went idle for at most {} s: {} {:.0} s after it",
                super::ONE_STATUS.as_secs(),
                if checks.iter().all(|c| c.result == CheckResult::Passed) {
                    "all passed"
                } else {
                    "not all passed"
                },
                idle_at.elapsed().as_secs_f64()
            ));
            trace.write(
                "keeper/platform-checks-after.txt",
                &(lines.join("\n") + "\n"),
            );
            let not: Vec<&String> = checks
                .iter()
                .zip(&lines)
                .filter(|(c, _)| c.result != CheckResult::Passed)
                .map(|(_, l)| l)
                .collect();
            ensure!(not.is_empty(), "the keeper's platform checks: {not:?}");
            trace.say(format!(
                "notes is still placed, and the keeper's {} platform checks pass at Agent Substrate {newer}",
                checks.len()
            ));
            Ok(())
        }
        .await,
    );
    // Ops approve every step of the move, each platform-upgrade; its end,
    // within one minor release, is platform-patch, which Tenir merges alone.
    judged(
        "what waited for ops",
        crate::keeper::waited_for_ops(&|title| {
            title.starts_with("Move agent-substrate ") && !title.ends_with(": done")
        }),
    );
    let failed = failed.into_inner();
    ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, headers: &str, body: &str) -> Answer {
        Answer {
            status,
            seconds: 0.1,
            headers: headers.to_owned(),
            body: body.to_owned(),
        }
    }

    const ID: &str = "0f8e9c1a-2b3d-4e5f-8a9b-0c1d2e3f4a5b";

    #[test]
    fn an_answer_is_judged_by_what_the_design_allows_during_an_upgrade() {
        let later = format!(
            "{}\n",
            tenir_sessions::door::Sentence::Later.sentence(TEAM, ID)
        );
        let fault = format!(
            "{}\n",
            tenir_sessions::door::Sentence::Fault.sentence(TEAM, ID)
        );
        let resuming = "actor notes--0123 is still resuming, retry";
        let reset = "upstream connect error or disconnect/reset before headers. reset reason: connection termination";
        assert_eq!(kind_of(0, &answer(201, "", "kept"), 2), Kind::Answered);
        assert!(matches!(
            kind_of(0, &answer(503, "", resuming), 2),
            Kind::RetryAsked(_)
        ));
        assert!(matches!(
            kind_of(0, &answer(503, "retry-after: 2\n", &later), 2),
            Kind::RetryAsked(_)
        ));
        for (status, body) in [
            (
                503,
                "actor \"notes--0123\" unavailable: no worker has room for the actor",
            ),
            (503, "actor \"notes--0123\" unavailable: router at capacity"),
            (504, "actor notes--0123 request timed out"),
        ] {
            assert!(
                matches!(
                    kind_of(0, &answer(status, "", body), 2),
                    Kind::RetryAsked(_)
                ),
                "{status} {body}"
            );
        }
        // A driver that does not lead is no resume.
        let door = format!("{}{ID}\n", tenir_packs::render::door::NO_DRIVER_SENTENCE);
        let not_leading =
            format!("this replica of {TEAM}'s session driver does not lead now: try again\n");
        for got in [
            answer(
                503,
                "tenir-door-refusal: no-driver\r\nretry-after: 2\r\n",
                &door,
            ),
            answer(503, "retry-after: 2\r\n", &not_leading),
        ] {
            assert!(matches!(kind_of(0, &got, 2), Kind::NoLeader(_)), "{got:?}");
        }
        assert!(matches!(kind_of(56, &answer(0, "", ""), 2), Kind::Cut(_)));
        // The door's own, for a router it cannot reach.
        for (status, body) in [
            (503, "no healthy upstream"),
            (
                503,
                "upstream connect error or disconnect/reset before headers. reset reason: remote connection failure, transport failure reason: delayed connect error: Connection refused",
            ),
            (
                502,
                "upstream connect error or disconnect/reset before headers. reset reason: connection termination",
            ),
        ] {
            assert!(
                matches!(kind_of(0, &answer(status, "", body), 2), Kind::Cut(_)),
                "{status} {body}"
            );
        }
        assert!(matches!(
            kind_of(0, &answer(503, "", reset), 2),
            Kind::Cut(_)
        ));
        // A refusal that names no reason, a fault and a hang are not allowed.
        for (rc, got) in [
            (0, answer(504, "", "")),
            (0, answer(503, "", "")),
            (0, answer(500, "", &fault)),
            (0, answer(404, "", "")),
            (28, answer(0, "", "")),
        ] {
            assert!(
                matches!(kind_of(rc, &got, 2), Kind::Refused(_)),
                "{rc} {got:?}"
            );
        }
    }

    fn at(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    fn a_try(session: &'static str, call: usize, when: &str, kind: Kind, body: &str) -> Try {
        Try {
            session,
            call,
            at: at(when),
            rc: 0,
            answer: answer(200, "", body),
            kind,
            holder: "driver-0".into(),
        }
    }

    #[test]
    fn a_cut_is_allowed_once_and_only_while_workers_or_the_router_move() {
        let entry: tenir_record::ChangelogEntry = serde_saphyr::from_str(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Move agent-substrate\nreason: r\nclass: platform-upgrade\nundo: restore\nrule: { field: authority.platform-upgrade, authority: ask }\nopenedAt: 2026-12-15T10:00:00Z\nsteps:\n  - { id: pause, summary: s, startedAt: 2026-12-15T10:00:00Z, finishedAt: 2026-12-15T10:01:00Z }\n  - { id: worker-pools, summary: s, startedAt: 2026-12-15T10:01:00Z, finishedAt: 2026-12-15T10:05:00Z }\n  - { id: backup, summary: s, startedAt: 2026-12-15T10:05:00Z, finishedAt: 2026-12-15T10:06:00Z }\n",
        )
        .unwrap();
        let cut = || Kind::Cut("curl ended with 56, no answer".into());
        let note = "[\"a note of session B kept before the upgrade\"]";
        let tries = [
            a_try("C", 1, "2026-12-15T10:02:00Z", cut(), ""),
            a_try("C", 1, "2026-12-15T10:02:01Z", Kind::Answered, ""),
            a_try("C", 2, "2026-12-15T10:05:30Z", cut(), ""),
            a_try("C", 2, "2026-12-15T10:05:31Z", Kind::Answered, ""),
            a_try("C", 3, "2026-12-15T10:08:00Z", cut(), ""),
            a_try("C", 3, "2026-12-15T10:08:01Z", Kind::Answered, ""),
            a_try("B", 1, "2026-12-15T10:03:00Z", Kind::Answered, note),
        ];
        let (faults, said) = judge_tries(&tries, Some(&entry));
        // During the roll, and in the backup step, within the roll's drain
        // time and margin after it was done; not after that.
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("during worker-pools"), "{said:?}");
        assert!(
            said[1].contains("during backup") && said[1].contains("cut by the worker-pools step"),
            "{said:?}"
        );
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert!(faults[0].contains("during after backup"), "{faults:?}");
        // Twice in one call, and a call never answered.
        let tries = [
            a_try("C", 1, "2026-12-15T10:02:00Z", cut(), ""),
            a_try("C", 1, "2026-12-15T10:02:01Z", cut(), ""),
            a_try("C", 1, "2026-12-15T10:02:02Z", Kind::Answered, ""),
            a_try(
                "B",
                1,
                "2026-12-15T10:03:00Z",
                Kind::RetryAsked("x".into()),
                "",
            ),
        ];
        let (faults, _) = judge_tries(&tries, Some(&entry));
        assert!(
            faults.iter().any(|f| f.contains("cut 2 times")),
            "{faults:?}"
        );
        assert!(
            faults
                .iter()
                .any(|f| f.contains("session B call 1 was not answered")),
            "{faults:?}"
        );
        // B reads its note at every answer.
        let tries = [a_try("B", 1, "2026-12-15T10:03:00Z", Kind::Answered, "[]")];
        let (faults, _) = judge_tries(&tries, Some(&entry));
        assert!(faults[0].contains("not its note"), "{faults:?}");
    }

    #[test]
    fn no_leader_is_allowed_through_the_roll_only_as_long_as_one_change_of_leader() {
        let entry: tenir_record::ChangelogEntry = serde_saphyr::from_str(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Move agent-substrate\nreason: r\nclass: platform-upgrade\nundo: restore\nrule: { field: authority.platform-upgrade, authority: ask }\nopenedAt: 2026-12-15T10:00:00Z\nsteps:\n  - { id: node-agent, summary: s, startedAt: 2026-12-15T09:50:00Z, finishedAt: 2026-12-15T10:00:00Z }\n  - { id: pause, summary: s, startedAt: 2026-12-15T10:00:00Z, finishedAt: 2026-12-15T10:01:00Z }\n  - { id: worker-pools, summary: s, startedAt: 2026-12-15T10:01:00Z, finishedAt: 2026-12-15T10:05:00Z }\n",
        )
        .unwrap();
        let none = || Kind::NoLeader("the door's try later".into());
        // Within 30 s during the roll, and any time before the pause: one
        // change of leader, and a driver that need not lead yet.
        let tries = [
            a_try("C", 1, "2026-12-15T09:55:00Z", none(), ""),
            a_try("C", 1, "2026-12-15T09:58:00Z", Kind::Answered, ""),
            a_try("C", 2, "2026-12-15T10:02:00Z", none(), ""),
            a_try("C", 2, "2026-12-15T10:02:20Z", none(), ""),
            a_try("C", 2, "2026-12-15T10:02:21Z", Kind::Answered, ""),
        ];
        let (faults, said) = judge_tries(&tries, Some(&entry));
        assert!(faults.is_empty(), "{faults:?}");
        assert_eq!(said.len(), 3, "{said:?}");
        // Over a minute without a leading driver during the roll.
        let tries = [
            a_try("C", 1, "2026-12-15T10:02:00Z", none(), ""),
            a_try("C", 1, "2026-12-15T10:02:59Z", Kind::Answered, ""),
            a_try("C", 2, "2026-12-15T10:03:05Z", none(), ""),
            a_try("C", 2, "2026-12-15T10:03:06Z", Kind::Answered, ""),
        ];
        let (faults, _) = judge_tries(&tries, Some(&entry));
        assert!(
            faults
                .iter()
                .any(|f| f.contains("longer than one change of leader")),
            "{faults:?}"
        );
        // The suite's own failed execs are its own, and fail past a few.
        let exec = || Kind::SuiteExec("kubectl exec: no end within 90 s, stopped".into());
        let mut tries = vec![a_try("B", 1, "2026-12-15T09:40:00Z", exec(), "")];
        tries.push(a_try(
            "B",
            1,
            "2026-12-15T09:40:05Z",
            Kind::Answered,
            "[\"a note of session B kept before the upgrade\"]",
        ));
        let (faults, said) = judge_tries(&tries, Some(&entry));
        assert!(faults.is_empty(), "{faults:?}");
        assert!(said[0].contains("the suite's own"), "{said:?}");
        let tries: Vec<Try> = (1..=4)
            .flat_map(|call| {
                [
                    a_try("C", call, "2026-12-15T09:40:00Z", exec(), ""),
                    a_try("C", call, "2026-12-15T09:40:01Z", Kind::Answered, ""),
                ]
            })
            .collect();
        let (faults, _) = judge_tries(&tries, Some(&entry));
        assert!(
            faults.iter().any(|f| f.contains("failed 4 times")),
            "{faults:?}"
        );
    }
}
