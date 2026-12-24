// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A worker goes while a session runs on it (the case "A
//! worker is `DRAINING`"), on a real Agent Substrate. It runs on the
//! platform agent-tried-once leaves, after it, in the same job: the notes
//! sample, which keeps its notes in a kept directory, its team's
//! session driver, the worker pool with its `preStop` hook, and the callers
//! notes lists. Run alone on a cluster without that platform, it says so and
//! fails.
//!
//! What it shows, from caller-a's pod through the door, from Agent
//! Substrate's own list and from the worker pods:
//!
//! 0. A place under `sessions.max`: caller-a and the second caller end the
//!    sessions agent-sessions would leave them on one cluster (`lead-1`,
//!    `max-<n>`: 204 or 404),
//!    and the scenario waits, `expireAfter` and a minute at most, until
//!    fewer than `sessions.max` serving sessions of notes are left. A
//!    second worker pod must be ready besides the one the session will run
//!    on: without one, the session has nowhere to go, and the scenario says
//!    so and fails (it would take a pool of two workers or more).
//! 1. The leading driver has settled. A driver that starts to lead takes a
//!    session with no request in flight as free only once it has led for
//!    the agent's answer limit (`answerWithin`, 1 minute for notes) and
//!    5 s, since a request the other replica let in may still be in flight;
//!    before that, a draining worker's session waits for that moment or for
//!    its deadline. A leader may be new, as after agent-sessions, which
//!    deletes the leading driver's pod, so the scenario reads the lease (its holder and `acquireTime`),
//!    prints when that replica settles, and waits for it, with 3 s for the
//!    clocks. Run 49133364087 did not wait: the new leader took the lease
//!    at 17:02:18.9, the worker pod was deleted at 17:02:27.3, the driver
//!    saw it draining at 17:02:28.2 (`suspended within 118757 ms`), and the
//!    session still read `RUNNING` 30 s later, as the driver's rules say:
//!    it would have been suspended at its settle, 17:03:23.9, before its
//!    deadline and the worker's `SIGTERM` (step 4 shows that case).
//! 2. Caller-a writes a note in session `fault-1`; Agent Substrate lists
//!    the session `RUNNING` on a worker pod, which the scenario prints.
//!    That worker pod is deleted, with its grace period (the pool's
//!    `preStop` hook holds `SIGTERM` back). The session reads `SUSPENDED`
//!    in Agent Substrate within 30 s of the deletion and before
//!    `suspendAfter` has passed since the write, so no idle suspend could
//!    have made it, while the old pod is still there, marked for deletion.
//!    The bound: the driver sees the mark within its sweep of a
//!    second, and suspends a session with no request in flight at once,
//!    synchronously (0.5 to 1.3 s on a real Agent Substrate); expected, about 2 to 5 s. The
//!    suspend was the driver's drain: its log says it suspended the session
//!    for `Draining`, after the line that the session's worker pod is
//!    draining, and says no other suspend of the session (`Save` at
//!    `saveEvery`, `Idle` at `suspendAfter`, `Room` for `atOnce`) before it.
//! 3. Caller-a reads its notes in `fault-1`, tried again on 503 with
//!    `Retry-After` as the door asks: 200, with the note it wrote, and
//!    Agent Substrate lists the session on another worker pod than the one
//!    deleted. Expected within the resume time of the agent's CPU limit
//!    (8.4 s at 250m on a runner), with up to five tries.
//! 4. The same under a leader that has not settled. Caller-a ends
//!    `fault-1`, the leading driver's pod is deleted, and once the lease
//!    names the other replica caller-a writes a note in `fault-3` and its
//!    worker pod is deleted. The session reads `SUSPENDED` when that replica
//!    settles or at its deadline, 2 minutes after the deletion, whichever
//!    comes first (3 s either side for the clocks, and 12 s for the sweep
//!    and the suspend), not before, and while the worker pod is still
//!    there; the driver's log says `Draining` and no other suspend; caller-a
//!    reads its note from another worker, then ends `fault-3`. The
//!    deletion must have landed more than 3 s before that replica settles,
//!    or the step fails: it would show the settled case of steps 2 and 3,
//!    not a drain under a leader that has not settled. It adds about a
//!    minute and a half.
//!
//! 5. A dead process, put back to its last save. Caller-a ends `fault-1`,
//!    writes a note in session `fault-2`, waits until the driver's idle
//!    suspend has saved it (`suspendAfter`), and writes a second note. The
//!    agent answers two requests in a row with a 503 of its own, in the
//!    router's very 95 bytes (the notes image agent-tried-once builds has the
//!    path [`ANSWER_503_PATH`]): the
//!    driver reverts nothing, its lines call both the agent's own, and the
//!    session reads `RUNNING`. Then caller-a asks the process to end
//!    ([`EXIT_PATH`], which ends it at once inside its sandbox, with no
//!    answer): that request and the next, two seconds later, read the
//!    router's own 503. The driver reverts the session for a dead process,
//!    and for that alone; Agent Substrate reads it `RUNNING` until then; the
//!    `Reverted` Event says the process answered nothing to two requests in
//!    a row; and the next request reads the first note and not the second,
//!    with `Tenir-Session-Restored`. Each 503's line of the driver's (what
//!    the door's access log carried: flags, Envoy's details, the body's
//!    length, the router's `x-envoy-upstream-service-time`) and Agent
//!    Substrate's reads with their times go into `dead-process.txt` and the
//!    job's log. Caller-a ends the session.
//! 6. A crash, for real. Caller-a writes a note in `fault-4`, waits for the
//!    idle suspend's save, writes a second note, and the session's sandbox
//!    is killed: on the kind node of its worker pod, `kill -9` of that
//!    pod's `runsc` processes. When the node cannot be reached so, or no
//!    such process is found, the worker pod is deleted with no grace period
//!    instead, a pod killed without warning, and the block says which and
//!    why. Agent Substrate reads the session `CRASHED`. The first request
//!    after it reads the router's 503 with Agent Substrate's words for a
//!    crashed session; the driver reverts the session for the crash, once,
//!    within 10 s of that request: by its read of the session for that
//!    503, whose line then says it starts the revert, or by its pass's
//!    list, when that list read the crash first and the read found the
//!    revert under way or done. The block says which. Its `Reverted` Event carries Agent
//!    Substrate's crash message; the next request reads the first note and
//!    not the second, with `Tenir-Session-Restored`. All of it goes into `crash.txt`
//!    and the job's log. Caller-a ends the session.
//!
//! It prints the times: from the deletion to `SUSPENDED`, to the answer,
//! and how long the old pod had left. It adds about four minutes to the
//! job (the wait for the leader to settle and step 4's included), and
//! about two minutes more for the saves of steps 5 and 6, up to
//! `expireAfter` more when every place is taken as it starts.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_record::agent::AgentFile;
use tenir_substrate::control::{ActorExt, ate};

use tenir_record::agent::ANSWER_LIMIT_SECONDS;
use tenir_sessions::door::{DRAIN_WAIT, LOG_SLACK};

use super::sessions::patiently;
use super::{AGENT, CALLERS, Caller, Calls, LEASE, RUNS, TEAM, Trace, notes_of};
use crate::cluster::Cluster;
use crate::substrate::Api;

/// The worker pool's namespace, the pack's default.
pub(super) const WORKERS: &str = "tenir-workers";

/// The path of the notes image agent-tried-once builds that ends the agent's
/// process (the Dockerfile's `EXIT_PATH`).
pub(super) const EXIT_PATH: &str = "/test/exit-now";

/// The path of the notes image agent-tried-once builds that the agent answers
/// 503 on itself (the Dockerfile's `ANSWER_503_PATH`).
pub(super) const ANSWER_503_PATH: &str = "/test/answer-503";

/// The note caller-a writes in `fault-1`, and reads back from another
/// worker. A body goes to the caller's pod inside a shell's single quotes,
/// so it holds no quote (`Caller::call_at` refuses one).
const NOTE: &str = "a note kept across the end of its worker";

/// The note caller-a writes in `fault-3`, and reads back from another
/// worker after a drain under a new leader.
const NEW_LEADER_NOTE: &str = "a note kept across a drain under a new leader";

/// The note caller-a writes in `fault-2` before its last save.
const DEAD_NOTE: &str = "a note saved before its process ends";

/// The note caller-a writes in `fault-2` after its last save: lost with the
/// revert.
const DEAD_NOTE_LOST: &str = "a note written after the save, lost when its process ends";

/// The note caller-a writes in `fault-4` before its last save.
const CRASH_NOTE: &str = "a note saved before its sandbox is killed";

/// The note caller-a writes in `fault-4` after its last save: lost with the
/// revert.
const CRASH_NOTE_LOST: &str = "a note written after the save, lost when its sandbox is killed";

/// The length of the words Agent Substrate's router writes when an actor's
/// process closes the connection without an answer, which the suite's
/// build of the notes sample answers its own 503 with.
const ROUTER_WORDS_BYTES: usize = 95;

/// How long after the first request that read the router's 503 for a
/// crashed session the driver must have reverted it: its read of the
/// session follows the door's log line, which comes within about a
/// second, and the revert takes a fraction of one. 10 s, well short of a
/// pass's half minute.
const CRASH_REVERTED_WITHIN: Duration = Duration::from_secs(10);

/// The longest `suspendAfter` and `expireAfter` the scenario runs with:
/// those agent-tried-once leaves notes with.
const SHORT_SUSPEND: Duration = Duration::from_secs(120);
const SHORT_EXPIRY: Duration = Duration::from_secs(300);

/// How long the scenario waits for a place under `sessions.max`: the
/// sessions it ended go at once, and one left idle goes within the
/// shortest expiry it runs with, and a minute.
const PLACE_WITHIN: Duration = Duration::from_secs(300 + 60);

/// How long after the worker pod's deletion the session must read
/// `SUSPENDED`.
const SUSPENDED_WITHIN: Duration = Duration::from_secs(30);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::under(cluster, "agent-fault-worker")?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    leave(cluster, &trace);
    trace.collect(cluster);
    let clean = trace.check_secrets();
    outcome?;
    clean
}

/// Leaves the platform as the scenarios after this one need it, whatever
/// came of the steps: caller-a ends every session the scenario may have
/// opened (204, or 404 for one it never opened or already ended), so that
/// none of them holds a place or a worker's memory when a step failed
/// before it ended its own.
fn leave(cluster: &Cluster, trace: &Trace) {
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let mut calls = Calls { trace, n: 1000 };
    let base = format!("/{TEAM}/{AGENT}/_tenir/session");
    for name in ["fault-1", "fault-2", "fault-3", "fault-4"] {
        if let Ok((answer, _)) = patiently(
            &mut calls,
            name,
            &format!("caller-a ends {name}, if it is there"),
            &a,
            "DELETE",
            &base,
            None,
        ) && answer.status == 204
        {
            trace.say(format!("LEFT: caller-a ended {name}"));
        }
    }
}

/// A session of notes, as Agent Substrate lists it: its state and the
/// worker pod it runs on.
async fn session(
    cluster: &Cluster,
    api: &Api,
    name: &str,
) -> anyhow::Result<Option<(ate::ActorState, String)>> {
    let control = api.control(cluster).await?;
    let listed = control.list_actors(TEAM).await?;
    Ok(listed.iter().find(|a| a.name() == name).map(|a| {
        let pod = a
            .status
            .as_ref()
            .and_then(|s| s.worker_assignment.as_ref())
            .map(|w| w.worker_pod.clone())
            .unwrap_or_default();
        (a.state(), pod)
    }))
}

/// The serving sessions of notes Agent Substrate holds, not deleting.
async fn serving(cluster: &Cluster, api: &Api) -> anyhow::Result<Vec<(String, ate::ActorState)>> {
    let control = api.control(cluster).await?;
    Ok(control
        .list_actors(TEAM)
        .await?
        .iter()
        .filter(|a| {
            a.name().starts_with(&format!("{AGENT}--"))
                && !a.name().starts_with(&format!("{AGENT}--p"))
                && a.state() != ate::ActorState::Deleting
        })
        .map(|a| (a.name().to_owned(), a.state()))
        .collect())
}

/// The worker pods that are ready, and are not marked for deletion.
fn ready_workers(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    let all = cluster.kubectl(&[
        "-n",
        WORKERS,
        "get",
        "pods",
        "-o",
        r#"jsonpath={range .items[*]}{.metadata.name}{" "}{.metadata.deletionTimestamp}{" "}{.status.conditions[?(@.type=="Ready")].status}{"\n"}{end}"#,
    ])?;
    Ok(all
        .lines()
        .filter_map(|line| {
            // Its name and Ready=True, with no deletion time between.
            let parts: Vec<&str> = line.split_whitespace().collect();
            (parts.len() == 2 && parts[1] == "True").then(|| parts[0].to_owned())
        })
        .collect())
}

/// The session driver's log, both replicas, whole.
pub(super) fn driver_log(cluster: &Cluster) -> anyhow::Result<String> {
    cluster.kubectl(&[
        "-n",
        RUNS,
        "logs",
        "-l",
        "app.kubernetes.io/name=session-driver",
        "--all-containers",
        "--prefix",
        "--tail=-1",
    ])
}

/// The lines of `log` that say the driver suspended `actor`, and why: the
/// word between the parentheses after its name.
pub(super) fn suspends_of<'l>(log: &'l str, actor: &str) -> Vec<(&'l str, &'l str)> {
    let said = format!("suspended session {actor} (");
    log.lines()
        .filter_map(|line| {
            let rest = &line[line.find(&said)? + said.len()..];
            Some((rest.split(')').next().unwrap_or(""), line))
        })
        .collect()
}

/// Whether the pod `name` is still there, and when it was marked for
/// deletion.
fn pod_marked(cluster: &Cluster, name: &str) -> Option<String> {
    cluster
        .kubectl(&[
            "-n",
            WORKERS,
            "get",
            "pod",
            name,
            "--ignore-not-found",
            "-o",
            "jsonpath={.metadata.deletionTimestamp}",
        ])
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let began = Instant::now();
    let text = cluster
        .kubectl(&[
            "-n",
            RUNS,
            "get",
            "configmap",
            AGENT,
            "-o",
            "jsonpath={.data.agent\\.yaml}",
        ])
        .context("agent-fault-worker runs on the platform agent-tried-once leaves: run agent-tried-once first, in the same run")?;
    let file = AgentFile::read(&text).map_err(|e| anyhow::anyhow!("the agent's file: {e:?}"))?;
    let settings = &file.settings;
    let suspend_after = Duration::from_secs(settings.suspend_after.seconds());
    let expire_after = Duration::from_secs(settings.sessions.expire_after.seconds());
    let max = usize::try_from(settings.sessions.max)?;
    trace.say(format!(
        "notes, as its file says: suspendAfter {} s, expireAfter {} s, sessions.max {max}, atOnce {}",
        suspend_after.as_secs(),
        expire_after.as_secs(),
        settings.at_once
    ));
    // It runs on the platform agent-tried-once leaves, with notes' short
    // settings: without them its waits, which follow them, would last as
    // long as an hour, and it says so at once instead.
    ensure!(
        suspend_after <= SHORT_SUSPEND
            && expire_after <= SHORT_EXPIRY
            && settings.at_once < settings.sessions.max,
        "agent-fault-worker needs notes' short settings (suspendAfter at most {} s, expireAfter at most {} s, atOnce under sessions.max), as fixtures/records/agent-first and agent-tried-once give them: notes has suspendAfter {} s, expireAfter {} s, atOnce {} and sessions.max {}",
        SHORT_SUSPEND.as_secs(),
        SHORT_EXPIRY.as_secs(),
        suspend_after.as_secs(),
        expire_after.as_secs(),
        settings.at_once,
        settings.sessions.max
    );
    let listed: Vec<&str> = settings
        .callers
        .iter()
        .filter_map(|c| match c {
            tenir_record::agent::Caller::Pod { namespace, account }
                if namespace.as_str() == CALLERS =>
            {
                Some(account.as_str())
            }
            _ => None,
        })
        .collect();
    ensure!(
        listed.contains(&"caller-a"),
        "agent-fault-worker needs caller-a listed by notes, which lists {listed:?}"
    );
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let api = Api::default();
    let mut calls = Calls { trace, n: 0 };
    let base = format!("/{TEAM}/{AGENT}");

    // 0. A place under sessions.max, and a second worker.
    for pod in &listed {
        let caller = Caller {
            cluster,
            namespace: CALLERS,
            pod,
        };
        let names: Vec<String> = std::iter::once("lead-1".to_owned())
            .chain((1..=max).map(|n| format!("max-{n}")))
            .collect();
        for name in names {
            let (ended, _) = patiently(
                &mut calls,
                &name,
                &format!("{pod} ends its session {name}, left by agent-sessions"),
                &caller,
                "DELETE",
                &format!("{base}/_tenir/session"),
                None,
            )?;
            ensure!(
                matches!(ended.status, 204 | 404),
                "{pod}'s end of its session {name}: {} {}",
                ended.status,
                ended.body
            );
        }
    }
    let waited = Instant::now();
    loop {
        let now = serving(cluster, &api).await?;
        if now.len() < max {
            trace.say(format!(
                "START: {} serving sessions of notes left, under sessions.max {max}, after {:.0} s: {now:?}",
                now.len(),
                waited.elapsed().as_secs_f64()
            ));
            break;
        }
        ensure!(
            waited.elapsed() < PLACE_WITHIN,
            "agent-fault-worker needs a place under sessions.max {max}, and after {} s Agent Substrate still holds {now:?}",
            PLACE_WITHIN.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    // 1. The leading driver has led for its settle time.
    let (holder, acquired, settle) = leader_settles(cluster, settings)?;
    let wait = until_wall(settle) + SETTLE_MARGIN;
    trace.say(format!(
        "SETTLED: the lease {LEASE} names {holder}, taken at {acquired}; with answerWithin {} s and the driver's {} s for its log, that replica takes a session with no request in flight as free from {settle}: waiting {:.1} s for it",
        settle_of(settings).saturating_sub(LOG_SLACK).as_secs(),
        LOG_SLACK.as_secs(),
        wait.as_secs_f64()
    ));
    tokio::time::sleep(wait).await;

    // 2 and 3. fault-1's worker goes, under a settled leader.
    drain_case(
        cluster,
        trace,
        &api,
        &mut calls,
        &a,
        &base,
        ("fault-1", NOTE),
        None,
        suspend_after,
    )
    .await?;

    // 4. fault-3's worker goes, under a leader that has not settled.
    new_leader_case(
        cluster,
        trace,
        &api,
        &mut calls,
        &a,
        &base,
        settings,
        suspend_after,
    )
    .await?;

    // 5. A dead process, put back to its last save.
    dead_process(cluster, trace, &api, &mut calls, &a, &base, suspend_after).await?;

    // 6. A crash, for real.
    crash(cluster, trace, &api, &mut calls, &a, &base, suspend_after).await?;
    trace.say(format!(
        "agent-fault-worker took {:.0} s",
        began.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// How long a driver that starts to lead waits before it takes a session
/// with no request in flight as free, as the door's server reckons it:
/// the agent's answer limit (its `answerWithin`, 5 minutes at most) and
/// [`LOG_SLACK`], since a request the other replica let in may still be in
/// flight until then.
fn settle_of(settings: &tenir_record::agent::SessionSettings) -> Duration {
    Duration::from_secs(match settings.answer_within.seconds() {
        0 => ANSWER_LIMIT_SECONDS,
        s => s.min(ANSWER_LIMIT_SECONDS),
    }) + LOG_SLACK
}

/// The leading driver, as the lease names it: its pod, when it took the
/// lease (the lease's `acquireTime`, which the driver writes by its clock
/// when it takes the lease from another holder or a free one), and when it
/// settles ([`settle_of`] after that). A lease that lapses and comes back to
/// the same replica keeps its `acquireTime` though the replica waits again:
/// the run's driver logs say so if it happened.
fn leader_settles(
    cluster: &Cluster,
    settings: &tenir_record::agent::SessionSettings,
) -> anyhow::Result<(String, jiff::Timestamp, jiff::Timestamp)> {
    let read = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "lease",
        LEASE,
        "-o",
        "jsonpath={.spec.holderIdentity} {.spec.acquireTime}",
    ])?;
    let mut parts = read.split_whitespace();
    let holder = parts
        .next()
        .with_context(|| format!("the driver's lease {LEASE} has no holder: {read:?}"))?
        .to_owned();
    let acquired: jiff::Timestamp = parts
        .next()
        .with_context(|| format!("the driver's lease {LEASE} has no acquireTime: {read:?}"))?
        .parse()
        .with_context(|| format!("the driver's lease {LEASE}'s acquireTime: {read:?}"))?;
    let settle = acquired.checked_add(jiff::SignedDuration::try_from(settle_of(settings))?)?;
    Ok((holder, acquired, settle))
}

/// How long from now until `at`, by this machine's clock: nothing for a
/// time past.
fn until_wall(at: jiff::Timestamp) -> Duration {
    let left = at.duration_since(jiff::Timestamp::now());
    if left.is_negative() {
        Duration::ZERO
    } else {
        left.unsigned_abs()
    }
}

/// What the scenario adds to a time it reads from the cluster, for the
/// clocks of the driver, the API server and this machine.
const SETTLE_MARGIN: Duration = Duration::from_secs(3);

/// The steps of one drain: caller-a writes `note` in session `name`, the
/// worker pod it runs on is deleted, the session reads `SUSPENDED` while
/// the pod is still there, by the driver's drain and no other suspend, and
/// caller-a reads its note back from another worker.
///
/// `settle` is `None` under a leader that has settled: the session is
/// suspended at the driver's next sweep, within [`SUSPENDED_WITHIN`], and
/// before `suspendAfter` since the write. It is the time a new leader
/// settles otherwise: the session is suspended at that time or at its
/// deadline, [`DRAIN_WAIT`] after the deletion, whichever comes first, and
/// not before ([`SETTLE_MARGIN`] either side, and the sweep and the suspend
/// after it).
#[allow(clippy::too_many_arguments)]
async fn drain_case(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    (name, note): (&str, &str),
    settle: Option<jiff::Timestamp>,
    suspend_after: Duration,
) -> anyhow::Result<()> {
    let (wrote, _) = patiently(
        calls,
        name,
        &format!("caller-a writes a note in session {name}"),
        a,
        "POST",
        &format!("{base}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "caller-a's note in {name}: {} {}",
        wrote.status,
        wrote.body
    );
    let written = Instant::now();
    let control = api.control(cluster).await?;
    let fault = control
        .list_actors(TEAM)
        .await?
        .into_iter()
        .filter(|a| a.name().starts_with(&format!("{AGENT}--")))
        .filter(|a| a.state() == ate::ActorState::Running)
        .max_by_key(|a| {
            a.metadata
                .as_ref()
                .and_then(|m| m.create_time.as_ref())
                .map_or(0, |t| t.seconds)
        })
        .with_context(|| format!("no running session of notes after caller-a's write in {name}"))?;
    let fault = fault.name().to_owned();
    let (state, pod) = session(cluster, api, &fault)
        .await?
        .with_context(|| format!("{name}'s actor"))?;
    ensure!(
        state == ate::ActorState::Running && !pod.is_empty(),
        "session {name} ({fault}) is {state:?} on '{pod}' after the write"
    );
    let others: Vec<String> = ready_workers(cluster)?
        .into_iter()
        .filter(|w| *w != pod)
        .collect();
    trace.say(format!(
        "session {name} is the actor {fault}, running on worker pod {pod}; the other ready worker pods: {others:?}"
    ));
    ensure!(
        !others.is_empty(),
        "agent-fault-worker needs a second ready worker pod besides {pod}, and {WORKERS} has none: the session would have nowhere to resume. It would take a worker pool of two workers or more on this platform"
    );

    // The worker pod is deleted; the session is suspended before it goes.
    let deleted = Instant::now();
    let deleted_wall = jiff::Timestamp::now();
    cluster.kubectl(&["-n", WORKERS, "delete", "pod", &pod, "--wait=false"])?;
    if let Some(settle) = settle {
        // The deletion has landed by now; a leader that settles too soon
        // after it would show the settled case instead.
        let landed = jiff::Timestamp::now();
        let margin = jiff::SignedDuration::try_from(SETTLE_MARGIN)?;
        ensure!(
            landed.checked_add(margin)? < settle,
            "the worker pod {pod} of session {name} was deleted at {landed}, not {} s or more before the new leader settles at {settle}: this step would show the drain under a settled leader, not under one that has not settled",
            SETTLE_MARGIN.as_secs()
        );
    }
    let (earliest, latest) = match settle {
        None => (Duration::ZERO, SUSPENDED_WITHIN),
        Some(settle) => {
            let to_settle = settle.duration_since(deleted_wall);
            let to_settle = if to_settle.is_negative() {
                Duration::ZERO
            } else {
                to_settle.unsigned_abs()
            };
            let due = to_settle.min(DRAIN_WAIT);
            (
                due.saturating_sub(SETTLE_MARGIN),
                due + SETTLE_MARGIN + Duration::from_secs(12),
            )
        }
    };
    trace.say(format!(
        "deleted worker pod {pod}, {:.1} s after the write; the session is to read SUSPENDED {:.1} to {:.1} s after the deletion",
        deleted.duration_since(written).as_secs_f64(),
        earliest.as_secs_f64(),
        latest.as_secs_f64()
    ));
    let suspended = loop {
        let now = session(cluster, api, &fault).await?;
        if let Some((ate::ActorState::Suspended, _)) = now {
            break deleted.elapsed();
        }
        ensure!(
            deleted.elapsed() < latest,
            "session {name} is {now:?} {:.0} s after its worker pod {pod} was deleted",
            latest.as_secs_f64()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let marked = pod_marked(cluster, &pod);
    trace.say(format!(
        "session {name} read SUSPENDED {:.2} s after its worker pod was deleted; the pod is {}",
        suspended.as_secs_f64(),
        marked.as_ref().map_or_else(
            || "gone already".to_owned(),
            |at| format!("still there, marked for deletion ({at})")
        )
    ));
    ensure!(
        suspended >= earliest,
        "session {name} read SUSPENDED {:.1} s after its worker pod was deleted, before the new leader settled ({:.1} s): a suspend then may cut a request the other replica let in",
        suspended.as_secs_f64(),
        earliest.as_secs_f64()
    );
    ensure!(
        marked.is_some(),
        "the worker pod {pod} was gone before the session read SUSPENDED: the suspend did not come before the worker's end"
    );
    if settle.is_none() {
        ensure!(
            written.elapsed() < suspend_after,
            "session {name} read SUSPENDED {:.0} s after its write, not before suspendAfter ({} s): an idle suspend could have made it",
            written.elapsed().as_secs_f64(),
            suspend_after.as_secs()
        );
    }
    // The suspend was the driver's drain, and no other suspend of it: its
    // log line comes once the call has returned, so it may follow the read.
    let mut log = String::new();
    let waited = Instant::now();
    while waited.elapsed() < Duration::from_secs(10) {
        log = driver_log(cluster)?;
        if suspends_of(&log, &fault)
            .iter()
            .any(|(why, _)| *why == "Draining")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    trace.write(&format!("driver-after-the-drain-of-{name}.log"), &log);
    let suspends = suspends_of(&log, &fault);
    let draining = log.lines().find(|l| {
        l.contains(&format!(
            "session {fault} runs on worker pod {pod}, which is draining"
        ))
    });
    trace.say(format!(
        "the driver's log of session {name}: {}; its suspends: {:?}",
        draining.map_or("no line that its worker is draining", str::trim),
        suspends.iter().map(|(_, l)| l.trim()).collect::<Vec<_>>()
    ));
    ensure!(
        draining.is_some(),
        "the driver's log has no line that session {name} ({fault}) runs on worker pod {pod}, which is draining"
    );
    ensure!(
        suspends.iter().any(|(why, _)| *why == "Draining"),
        "the driver's log says no suspend of session {name} ({fault}) for Draining: the suspend was not the driver's drain"
    );
    let others: Vec<&str> = suspends
        .iter()
        .filter(|(why, _)| *why != "Draining")
        .map(|(_, l)| *l)
        .collect();
    ensure!(
        others.is_empty(),
        "the driver's log says another suspend of session {name} ({fault}), which could explain the one seen: {others:?}"
    );

    // The next request reads the note, from another worker.
    let (read, took) = patiently(
        calls,
        name,
        &format!("caller-a reads its notes in {name} after its worker went"),
        a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        read.status == 200 && notes_of(&read.body)? == [note],
        "caller-a's read of {name} after the worker went: {} {}",
        read.status,
        read.body
    );
    let (state, now_on) = session(cluster, api, &fault)
        .await?
        .with_context(|| format!("{name}'s actor after the read"))?;
    trace.say(format!(
        "caller-a read its note in {took:.2} s, {:.1} s after the deletion; the session is {state:?} on worker pod {now_on}",
        deleted.elapsed().as_secs_f64()
    ));
    ensure!(
        now_on != pod,
        "session {name} answered from {now_on}, the worker pod that was deleted"
    );
    let left = pod_marked(cluster, &pod);
    trace.say(format!(
        "the deleted worker pod {pod} is {} {:.1} s after its deletion",
        if left.is_some() {
            "still there"
        } else {
            "gone"
        },
        deleted.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// How long the lease may take to name another pod after the leading
/// driver's pod is deleted: a stop hands it back and the other replica
/// takes it within a second or two; run 49133364087 saw 16 s.
const LEADER_CHANGE_WITHIN: Duration = Duration::from_secs(45);

/// Step 4: the leading driver's pod is deleted, and, while the replica
/// that took the lease has led for less than its settle time, the worker
/// of session `fault-3` goes. caller-a ends `fault-1` first, so that the
/// place is there.
#[allow(clippy::too_many_arguments)]
async fn new_leader_case(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    settings: &tenir_record::agent::SessionSettings,
    suspend_after: Duration,
) -> anyhow::Result<()> {
    let (ended, _) = patiently(
        calls,
        "fault-1",
        "caller-a ends session fault-1",
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    ensure!(
        matches!(ended.status, 204 | 404),
        "caller-a's end of fault-1: {} {}",
        ended.status,
        ended.body
    );
    let (holder, _, _) = leader_settles(cluster, settings)?;
    cluster.kubectl(&["-n", RUNS, "delete", "pod", &holder, "--wait=false"])?;
    let deleted = Instant::now();
    trace.say(format!(
        "NEW LEADER: deleted the pod {holder}, which held the lease {LEASE}"
    ));
    let (now, acquired, settle) = loop {
        let read = leader_settles(cluster, settings);
        if let Ok((now, acquired, settle)) = &read
            && *now != holder
        {
            break (now.clone(), *acquired, *settle);
        }
        ensure!(
            deleted.elapsed() < LEADER_CHANGE_WITHIN,
            "the lease {LEASE} names no other pod than {holder} {} s after its delete: {read:?}",
            LEADER_CHANGE_WITHIN.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    trace.say(format!(
        "NEW LEADER: the lease {LEASE} names {now} {:.1} s after the delete, taken at {acquired}; it settles at {settle}, {:.1} s from now",
        deleted.elapsed().as_secs_f64(),
        until_wall(settle).as_secs_f64()
    ));
    ensure!(
        until_wall(settle) > Duration::from_secs(20),
        "the new leader settles in {:.1} s, too soon to show a drain before it settles",
        until_wall(settle).as_secs_f64()
    );
    drain_case(
        cluster,
        trace,
        api,
        calls,
        a,
        base,
        ("fault-3", NEW_LEADER_NOTE),
        Some(settle),
        suspend_after,
    )
    .await?;
    let (ended, _) = patiently(
        calls,
        "fault-3",
        "caller-a ends session fault-3",
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    ensure!(
        ended.status == 204,
        "caller-a's end of fault-3: {} {}",
        ended.status,
        ended.body
    );
    Ok(())
}

/// The lines of the session driver's log that hold `said`, but for those of
/// `seen`, once there is one, within 15 s; none after that.
async fn lines_said(cluster: &Cluster, said: &str, seen: &[String]) -> anyhow::Result<Vec<String>> {
    let waited = Instant::now();
    loop {
        let log = driver_log(cluster)?;
        let lines: Vec<String> = log
            .lines()
            .filter(|l| l.contains(said))
            .map(|l| l.trim().to_owned())
            .filter(|l| !seen.contains(l))
            .collect();
        if !lines.is_empty() || waited.elapsed() >= Duration::from_secs(15) {
            return Ok(lines);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The session `name`'s actor: the newest running session of notes.
async fn newest_running(cluster: &Cluster, api: &Api, name: &str) -> anyhow::Result<String> {
    let control = api.control(cluster).await?;
    Ok(control
        .list_actors(TEAM)
        .await?
        .into_iter()
        .filter(|x| x.name().starts_with(&format!("{AGENT}--")))
        .filter(|x| x.state() == ate::ActorState::Running)
        .max_by_key(|x| {
            x.metadata
                .as_ref()
                .and_then(|m| m.create_time.as_ref())
                .map_or(0, |t| t.seconds)
        })
        .with_context(|| format!("no running session of notes after the note in {name}"))?
        .name()
        .to_owned())
}

/// Caller-a writes `note` in session `name`: 201, or the step fails.
fn write_note(
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    name: &str,
    note: &str,
) -> anyhow::Result<()> {
    let (wrote, _) = patiently(
        calls,
        name,
        &format!("caller-a writes a note in session {name}"),
        a,
        "POST",
        &format!("{base}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "caller-a's note in {name} got {} {}",
        wrote.status,
        wrote.body
    );
    Ok(())
}

/// Waits until Agent Substrate reads `actor` suspended by the driver's idle
/// suspend, which saves it synchronously, since notes keeps its notes in a
/// kept directory: its last durable save. `suspendAfter` and 45 s at most.
async fn saved_by_idle(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    actor: &str,
    suspend_after: Duration,
) -> anyhow::Result<()> {
    let waited = Instant::now();
    loop {
        let now = session(cluster, api, actor).await?;
        if matches!(now, Some((ate::ActorState::Suspended, _))) {
            trace.say(format!(
                "SAVED: {actor} read SUSPENDED {:.1} s after the note, by the driver's idle suspend (suspendAfter {} s): its last durable save",
                waited.elapsed().as_secs_f64(),
                suspend_after.as_secs()
            ));
            return Ok(());
        }
        ensure!(
            waited.elapsed() < suspend_after + Duration::from_secs(45),
            "{actor} was not suspended within suspendAfter and 45 s of its note: {now:?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// The value of the header `name` in `headers`, if one is there.
fn header<'h>(headers: &'h str, name: &str) -> Option<&'h str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then_some(value.trim())
    })
}

/// The message of the agent's last `Reverted` Event, once it names `actor`,
/// within 15 s: the driver keeps one series for each agent and reason.
async fn reverted_event(cluster: &Cluster, actor: &str) -> anyhow::Result<Option<String>> {
    let waited = Instant::now();
    loop {
        let events: serde_json::Value =
            serde_json::from_str(&cluster.kubectl(&["-n", RUNS, "get", "events", "-o", "json"])?)?;
        let found = events["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["reason"] == "Reverted")
            .filter_map(|e| e["message"].as_str())
            .find(|m| m.contains(actor))
            .map(str::to_owned);
        if found.is_some() || waited.elapsed() >= Duration::from_secs(15) {
            return Ok(found);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// True when every state sampled before the first `Reverting` was
/// `Running`. From `Reverting` on nothing counts: the revert begun is the
/// driver's own act, and its log line comes only after the call returns.
fn running_until_revert(states: &[Option<ate::ActorState>]) -> bool {
    states
        .iter()
        .take_while(|s| !matches!(s, Some(ate::ActorState::Reverting)))
        .all(|s| matches!(s, Some(ate::ActorState::Running)))
}

/// The lines of the driver's log that say it reverted `actor`, and why.
fn reverts_of(log: &str, actor: &str) -> Vec<String> {
    let said = format!("reverted session {actor} for ");
    log.lines()
        .filter(|l| l.contains(&said))
        .map(|l| l.trim().to_owned())
        .collect()
}

/// Step 5: a dead process, put back to its last save. Caller-a writes a
/// note in `fault-2`, the driver's idle suspend saves it, caller-a writes a
/// second note; the agent answers two requests in a row with a 503 of its
/// own, which reverts nothing; then the process exits, the next request
/// also reads the router's 503, and the driver reverts the session, for that
/// reason and no other, while Agent Substrate reads it `RUNNING` until the
/// revert; the next request reads the first note and not the second, with
/// `Tenir-Session-Restored`. What the door's log carried for each 503, as the
/// driver's log says it, is kept: it is the evidence.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn dead_process(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    suspend_after: Duration,
) -> anyhow::Result<()> {
    // Its place: fault-1 is ended first.
    let (ended, _) = patiently(
        calls,
        "fault-1",
        "caller-a ends session fault-1",
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    ensure!(
        matches!(ended.status, 204 | 404),
        "caller-a's end of fault-1 got {} {}",
        ended.status,
        ended.body
    );
    write_note(calls, a, base, "fault-2", DEAD_NOTE)?;
    let actor = newest_running(cluster, api, "fault-2").await?;
    saved_by_idle(cluster, trace, api, &actor, suspend_after).await?;
    write_note(calls, a, base, "fault-2", DEAD_NOTE_LOST)?;
    let mut block = vec![format!(
        "DEAD PROCESS (session fault-2, actor {actor}): saved with the note {DEAD_NOTE:?}, then the note {DEAD_NOTE_LOST:?} written"
    )];
    let said = format!("the door answered 503 for session {actor},");

    // The agent's own 503, twice in a row, with the router's very words:
    // no revert.
    let mut own_bytes = Vec::new();
    for n in 1..=2 {
        let (own, _) = patiently(
            calls,
            "fault-2",
            &format!("caller-a asks the notes agent of fault-2 for a 503 of its own ({n})"),
            a,
            "GET",
            &format!("{base}{ANSWER_503_PATH}"),
            None,
        )?;
        ensure!(
            own.status == 503 && super::sessions::retry_after(&own.headers).is_none(),
            "the agent's own 503: GET {ANSWER_503_PATH} got {} {}: the notes image has no such path (agent-tried-once builds it with ANSWER_503_PATH), or the door or the driver refused it",
            own.status,
            own.body
        );
        block.push(format!(
            "the agent's own 503 ({n}): the caller read {} in {:.3} s, a body of {} bytes",
            own.status,
            own.seconds,
            own.body.len()
        ));
        own_bytes.push(own.body.len());
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    // Past the door's batch of lines and the driver's wait for late ones.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let own_lines = lines_said(cluster, &said, &[]).await?;
    for line in &own_lines {
        block.push(format!("  driver: {line}"));
    }
    let log = driver_log(cluster)?;
    let early = reverts_of(&log, &actor);
    let state = session(cluster, api, &actor).await?;
    block.push(format!(
        "after the agent's own 503 twice: Agent Substrate reads {state:?}; the driver's reverts of it: {early:?}"
    ));
    let own_judged = own_bytes.iter().all(|b| *b == ROUTER_WORDS_BYTES)
        && early.is_empty()
        && matches!(state, Some((ate::ActorState::Running, _)))
        && own_lines.len() >= 2
        && own_lines
            .iter()
            .all(|l| l.contains("an answer of the agent's own process"));

    // The process exits; the exit request and the next read the router's 503.
    let (exit, _) = patiently(
        calls,
        "fault-2",
        "caller-a asks the notes process of fault-2 to end",
        a,
        "GET",
        &format!("{base}{EXIT_PATH}"),
        None,
    )?;
    let asked = Instant::now();
    block.push(format!(
        "the exit request: the caller read {} in {:.3} s, a body of {} bytes: {:?}",
        exit.status,
        exit.seconds,
        exit.body.len(),
        exit.body.trim()
    ));
    ensure!(
        exit.status == 503 && super::sessions::retry_after(&exit.headers).is_none(),
        "the exit request: GET {EXIT_PATH} got {} {}, not the router's 503: the notes image has no such path (agent-tried-once builds it with EXIT_PATH), or the door or the driver refused it each time",
        exit.status,
        exit.body.trim()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (second, _) = calls.make_in(
        "fault-2",
        "caller-a reads its notes in fault-2 after its process ended",
        a,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    block.push(format!(
        "the next request, GET /notes at +{:.1} s: the caller read {} in {:.3} s, a body of {} bytes: {:?}",
        asked.elapsed().as_secs_f64(),
        second.status,
        second.seconds,
        second.body.len(),
        second.body.trim()
    ));
    // What Agent Substrate reads until the driver says it reverted.
    let mut states = Vec::new();
    let mut reverts = Vec::new();
    let mut judged = Vec::new();
    while asked.elapsed() < Duration::from_secs(40) {
        let now = session(cluster, api, &actor).await?;
        reverts = reverts_of(&driver_log(cluster)?, &actor);
        states.push(format!(
            "+{:.1} s {}",
            asked.elapsed().as_secs_f64(),
            now.as_ref()
                .map_or_else(|| "gone".to_owned(), |(s, p)| format!("{s:?} on {p}"))
        ));
        if !reverts.is_empty() {
            break;
        }
        judged.push(now.map(|(s, _)| s));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let running_until_revert = running_until_revert(&judged);
    block.push(format!(
        "Agent Substrate reads the session: {}",
        states.join("; ")
    ));
    block.push(format!("the driver's reverts of it: {reverts:?}"));
    let lines = lines_said(cluster, &said, &own_lines).await?;
    for line in &lines {
        block.push(format!("  driver: {line}"));
    }
    let event = reverted_event(cluster, &actor).await?;
    block.push(format!("the Reverted Event: {event:?}"));
    let (next, _) = patiently(
        calls,
        "fault-2",
        "caller-a reads its notes in fault-2 after the revert",
        a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    let restored = header(&next.headers, "tenir-session-restored").map(str::to_owned);
    block.push(format!(
        "after the revert, GET /notes: {} in {:.3} s, Tenir-Session-Restored {restored:?}, body {:?}",
        next.status,
        next.seconds,
        next.body.trim()
    ));
    let (ended, _) = patiently(
        calls,
        "fault-2",
        "caller-a ends session fault-2",
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    block.push(format!(
        "caller-a ends the session: {} {}",
        ended.status,
        ended.body.trim()
    ));
    // The last read of the driver's log, after the session's end: an ended
    // session cannot be reverted again, and a revert's line is written only
    // after Agent Substrate's call returns. "Exactly one revert, for a
    // crash" is judged on this read.
    reverts = reverts_of(&driver_log(cluster)?, &actor);
    block.push(format!(
        "the driver's reverts of it after the end: {reverts:?}"
    ));
    let text = block.join("\n  ") + "\n";
    trace.write("dead-process.txt", &text);
    for line in &block {
        trace.say(line.clone());
    }
    super::sessions::notice("agent-fault-worker, a dead process", &block.join(" / "));
    ensure!(
        own_judged,
        "the agent's own 503 twice in a row: its body is not the router's {ROUTER_WORDS_BYTES} bytes ({own_bytes:?}), or the driver reverted the session, or it does not read running, or the driver's lines do not call both the agent's own (see dead-process.txt)"
    );
    ensure!(
        second.status == 503 && super::sessions::retry_after(&second.headers).is_none(),
        "the request after the exit read {} {:?}, not the router's 503",
        second.status,
        second.body.trim()
    );
    ensure!(
        reverts.len() == 1 && reverts[0].contains("for a dead process"),
        "the driver did not revert {actor} for a dead process, and for that alone, within 40 s of the exit: {reverts:?}"
    );
    ensure!(
        running_until_revert,
        "Agent Substrate read {actor} other than running before the revert began (Reverting): {states:?}"
    );
    ensure!(
        event
            .as_deref()
            .is_some_and(|m| m.contains(tenir_sessions::driver::DEAD_PROCESS_SAID)),
        "the Reverted Event does not say the process answered nothing: {event:?}"
    );
    ensure!(
        next.status == 200
            && next.body.contains(DEAD_NOTE)
            && !next.body.contains(DEAD_NOTE_LOST)
            && restored.is_some(),
        "after the revert, caller-a read {} {:?} with Tenir-Session-Restored {restored:?}, not the note of the last save alone with the header",
        next.status,
        next.body.trim()
    );
    ensure!(
        ended.status == 204,
        "caller-a's end of fault-2 failed: {} {}",
        ended.status,
        ended.body.trim()
    );
    Ok(())
}

/// The script a kind node runs to kill a worker pod's sandboxes: every
/// `runsc` process in the cgroup of the pod whose uid is `$1`, with
/// `kill -9`, as the cluster checks killed a sandbox. It prints each process
/// it killed, and how many.
const KILL_SANDBOX: &str = r#"uid="$1"; u2=$(echo "$uid" | tr - _); n=0
for d in /proc/[0-9]*; do
  p=${d#/proc/}
  cmd=$(tr '\0' ' ' <"$d/cmdline" 2>/dev/null) || continue
  case "$cmd" in *runsc*) ;; *) continue ;; esac
  if grep -q -e "$uid" -e "$u2" "$d/cgroup" 2>/dev/null; then
    kill -9 "$p" 2>/dev/null && { echo "killed $p: $cmd" | cut -c1-160; n=$((n+1)); }
  fi
done
echo "killed $n""#;

/// Kills the sandbox of the session on the worker pod `pod`: on the kind
/// node that runs it, the pod's `runsc` processes, with `kill -9`. When no
/// node can be reached that way (no `docker`, or the node is not a
/// container) or nothing was killed, the worker pod is deleted with no
/// grace period, as a pod killed without warning, which Agent Substrate
/// also reads as a crash of its sessions. Returns what was done, as said.
fn kill_sandbox(cluster: &Cluster, pod: &str) -> anyhow::Result<String> {
    let node = cluster.kubectl(&[
        "-n",
        WORKERS,
        "get",
        "pod",
        pod,
        "-o",
        "jsonpath={.spec.nodeName}",
    ])?;
    let uid = cluster.kubectl(&[
        "-n",
        WORKERS,
        "get",
        "pod",
        pod,
        "-o",
        "jsonpath={.metadata.uid}",
    ])?;
    let (node, uid) = (node.trim(), uid.trim());
    let tried = std::process::Command::new("docker")
        .args(["exec", node, "sh", "-c", KILL_SANDBOX, "sh", uid])
        .output();
    let said = match &tried {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !text.ends_with("killed 0") {
                return Ok(format!(
                    "killed the sandbox: on node {node}, kill -9 of the runsc processes of worker pod {pod} (uid {uid}): {}",
                    text.replace('\n', " | ")
                ));
            }
            format!("docker exec {node} found no runsc process of pod {pod}: {text}")
        }
        Ok(out) => format!(
            "docker exec {node} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => format!("docker exec {node} could not run: {e}"),
    };
    cluster.kubectl(&[
        "-n",
        WORKERS,
        "delete",
        "pod",
        pod,
        "--grace-period=0",
        "--force",
        "--wait=false",
    ])?;
    Ok(format!(
        "{said}; so the worker pod {pod} was deleted with no grace period instead, as a pod killed without warning"
    ))
}

/// Step 6: a crash, for real. Caller-a writes a note in `fault-4`, the
/// driver's idle suspend saves it, caller-a writes a second note, and the
/// session's sandbox is killed ([`kill_sandbox`]). Agent Substrate reads it
/// `CRASHED`; the driver reverts it for the crash, its `Reverted` Event
/// carries Agent Substrate's crash message, and the next request reads the
/// first note and not the second, with `Tenir-Session-Restored`.
#[allow(clippy::too_many_lines)]
async fn crash(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    suspend_after: Duration,
) -> anyhow::Result<()> {
    write_note(calls, a, base, "fault-4", CRASH_NOTE)?;
    let actor = newest_running(cluster, api, "fault-4").await?;
    saved_by_idle(cluster, trace, api, &actor, suspend_after).await?;
    write_note(calls, a, base, "fault-4", CRASH_NOTE_LOST)?;
    let (_, pod) = session(cluster, api, &actor)
        .await?
        .with_context(|| format!("{actor} is not listed after its second note"))?;
    let control = api.control(cluster).await?;
    let beside: Vec<String> = control
        .list_actors(TEAM)
        .await?
        .iter()
        .filter(|x| x.name() != actor && x.state() == ate::ActorState::Running)
        .filter(|x| {
            x.status
                .as_ref()
                .and_then(|s| s.worker_assignment.as_ref())
                .is_some_and(|w| w.worker_pod == pod)
        })
        .map(|x| x.name().to_owned())
        .collect();
    let mut block = vec![format!(
        "CRASH (session fault-4, actor {actor} on worker pod {pod}, other running sessions there: {beside:?}): saved with the note {CRASH_NOTE:?}, then the note {CRASH_NOTE_LOST:?} written"
    )];
    let killed = Instant::now();
    let how = kill_sandbox(cluster, &pod)?;
    block.push(how);
    let mut states = Vec::new();
    let mut crashed = false;
    let mut reverts: Vec<String>;
    while killed.elapsed() < Duration::from_secs(40) {
        let now = session(cluster, api, &actor).await?;
        crashed |= matches!(now, Some((ate::ActorState::Crashed, _)));
        reverts = reverts_of(&driver_log(cluster)?, &actor);
        states.push(format!(
            "+{:.1} s {}",
            killed.elapsed().as_secs_f64(),
            now.as_ref()
                .map_or_else(|| "gone".to_owned(), |(s, p)| format!("{s:?} on {p}"))
        ));
        if crashed || !reverts.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    block.push(format!(
        "Agent Substrate reads the session: {}",
        states.join("; ")
    ));
    // The first request after the crash takes one of two orders. The door
    // lets it in from memory, and the router refuses it itself, with Agent
    // Substrate's words: that 503 makes the driver read the session, and
    // revert it for the crash. Or the driver's pass has read the crash
    // first, and reverted the session before the request arrives: the
    // request is then answered by the session as of its last save.
    let (first, _) = calls.make_in(
        "fault-4",
        "caller-a reads its notes in fault-4 after the crash",
        a,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    let asked = Instant::now();
    let first_restored = header(&first.headers, "tenir-session-restored").map(str::to_owned);
    block.push(format!(
        "the first request after the crash, GET /notes at +{:.1} s: {} in {:.3} s, Tenir-Session-Restored {first_restored:?}, a body of {} bytes: {:?}",
        killed.elapsed().as_secs_f64(),
        first.status,
        first.seconds,
        first.body.len(),
        first.body.trim()
    ));
    // The door sets the header on every answer after a revert, so the order
    // where the pass reverted first rests on it as well as on the body.
    let back_at_save = first.status == 200
        && first.body.contains(CRASH_NOTE)
        && !first.body.contains(CRASH_NOTE_LOST)
        && first_restored.is_some();
    block.push(
        if back_at_save {
            "order taken: the driver's pass reverted the session before the first request, which read it back at its last save"
        } else {
            "order taken: the first request read the router's 503, and the driver reverted the session after it"
        }
        .to_owned(),
    );
    // The driver's read for the 503 is looked for only in the order where
    // there is a 503 to read for.
    let mut looked = Vec::new();
    if !back_at_save {
        let said = format!("read session {actor} again after the router's own 503 for it");
        looked = lines_said(cluster, &said, &[]).await?;
        for line in &looked {
            block.push(format!("  driver: {line}"));
        }
    }
    // The driver's log is read afresh after the request, whichever order
    // it took, and whatever the wait above took: the line of the revert
    // comes after the revert call returns, which can be after the last read
    // of the loop before the request.
    loop {
        reverts = reverts_of(&driver_log(cluster)?, &actor);
        if !reverts.is_empty() || asked.elapsed() >= CRASH_REVERTED_WITHIN {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let reverted_after = asked.elapsed();
    block.push(format!(
        "the driver's reverts of it, {:.1} s after that request: {reverts:?}",
        reverted_after.as_secs_f64()
    ));
    // Either of the driver's two paths counts: its read for the router's
    // 503 says when it starts the revert; otherwise its pass's list, which
    // can read the crash before the door's line for that 503 comes, started
    // it, and the read found the session being reverted or back at its save.
    let by_read = looked
        .iter()
        .any(|l| l.contains("reverting it for the crash"));
    block.push(format!(
        "the revert was started by {}",
        if by_read {
            "the driver's read of the session for the router's 503"
        } else {
            "the driver once its pass's list had read the crash, before its read for the router's 503 did"
        }
    ));
    // The next request gets the session as of its last save.
    let (next, _) = patiently(
        calls,
        "fault-4",
        "caller-a reads its notes in fault-4 after the revert",
        a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    let restored = header(&next.headers, "tenir-session-restored").map(str::to_owned);
    block.push(format!(
        "after the revert, GET /notes at +{:.1} s: {} in {:.3} s, Tenir-Session-Restored {restored:?}, body {:?}",
        killed.elapsed().as_secs_f64(),
        next.status,
        next.seconds,
        next.body.trim()
    ));
    let event = reverted_event(cluster, &actor).await?;
    block.push(format!("the Reverted Event: {event:?}"));
    let (ended, _) = patiently(
        calls,
        "fault-4",
        "caller-a ends session fault-4",
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    block.push(format!(
        "caller-a ends the session: {} {}",
        ended.status,
        ended.body.trim()
    ));
    let text = block.join("\n  ") + "\n";
    trace.write("crash.txt", &text);
    for line in &block {
        trace.say(line.clone());
    }
    super::sessions::notice("agent-fault-worker, a crash", &block.join(" / "));
    ensure!(
        crashed || reverts.iter().any(|r| r.contains("for a crash")),
        "Agent Substrate never read {actor} CRASHED, and the driver reverted no crash of it: {states:?}"
    );
    ensure!(
        back_at_save
            || (first.status == 503
                && super::sessions::retry_after(&first.headers).is_none()
                && first.body.contains("ACTOR_STATE_CRASHED")),
        "the first request after the crash read {} {:?}, neither the router's 503 with Agent Substrate's words for a crashed session nor the session back at its last save (the note saved before the kill, not the one written after it)",
        first.status,
        first.body.trim()
    );
    ensure!(
        !reverts.is_empty() && (back_at_save || reverted_after < CRASH_REVERTED_WITHIN),
        "the driver did not revert {actor} within {} s of the first request after the crash: {reverts:?}",
        CRASH_REVERTED_WITHIN.as_secs()
    );
    ensure!(
        reverts.len() == 1 && reverts[0].contains("for a crash"),
        "the driver did not revert {actor} for a crash, and once: {reverts:?}"
    );
    ensure!(
        event
            .as_deref()
            .is_some_and(|m| m.contains("Agent Substrate's crash message")),
        "the Reverted Event does not carry Agent Substrate's crash message: {event:?}"
    );
    ensure!(
        next.status == 200
            && next.body.contains(CRASH_NOTE)
            && !next.body.contains(CRASH_NOTE_LOST)
            && restored.is_some(),
        "after the crash, caller-a read {} {:?} with Tenir-Session-Restored {restored:?}, not the note of the last save alone with the header",
        next.status,
        next.body.trim()
    );
    ensure!(
        ended.status == 204,
        "caller-a's end of fault-4 failed: {} {}",
        ended.status,
        ended.body.trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A revert under way is the driver's own act: it writes its line only
    /// after the revert call returns, so a pass may read `Reverting` first.
    /// Run 49824320969 read Running four times, Reverting, then Suspended.
    #[test]
    fn running_until_the_revert_begins() {
        use ate::ActorState::{Reverting, Running, Suspended};
        let r = Some(Running);
        assert!(running_until_revert(&[]));
        assert!(running_until_revert(&[r, r, r]));
        assert!(running_until_revert(&[
            r,
            r,
            Some(Reverting),
            Some(Suspended)
        ]));
        assert!(running_until_revert(&[Some(Reverting), None]));
        assert!(!running_until_revert(&[
            r,
            Some(Suspended),
            Some(Reverting)
        ]));
        assert!(!running_until_revert(&[r, None, r]));
    }

    /// What the scenario sends passes the caller's helper, which a real
    /// run alone would show otherwise: no quote in a body, and session
    /// names of letters, digits and '-' (run 49122893878 failed on
    /// "a body with a quote" before its first note).
    #[test]
    fn what_the_scenario_sends_passes_the_caller_s_helper() {
        for body in [
            NOTE,
            NEW_LEADER_NOTE,
            DEAD_NOTE,
            DEAD_NOTE_LOST,
            CRASH_NOTE,
            CRASH_NOTE_LOST,
        ] {
            assert!(!body.contains('\''), "{body}");
        }
        for session in ["fault-1", "fault-2", "fault-3", "fault-4"] {
            assert!(
                session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "{session}"
            );
        }
        assert!(EXIT_PATH.bytes().all(|b| b != b'\''));
        assert!(ANSWER_503_PATH.bytes().all(|b| b != b'\''));
    }
}
