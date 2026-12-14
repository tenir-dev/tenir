// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A worker goes while a session runs on it (the case "A
//! worker is `DRAINING`"), on a real Agent Substrate. It runs on the
//! platform agent-first leaves, after agent-sessions, in the same job: the
//! notes sample, which keeps its notes in a kept directory, its team's
//! session driver, the worker pool with its `preStop` hook, and the callers
//! notes lists. Run alone on a cluster without that platform, it says so and
//! fails.
//!
//! What it shows, from caller-a's pod through the door, from Agent
//! Substrate's own list and from the worker pods:
//!
//! 0. A place under `sessions.max`: caller-a and the second caller end the
//!    sessions agent-sessions left them (`lead-1`, `max-<n>`: 204 or 404),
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
//!    its deadline. agent-sessions ends by deleting the leading driver's
//!    pod, so the scenario reads the lease (its holder and `acquireTime`),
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
//! 5. A dead process, recorded and judged by nothing. Caller-a ends
//!    `fault-1`, writes a note in session `fault-2`, asks the agent for a
//!    503 of its own, then asks its process to end: the notes image
//!    agent-first builds has the path [`ANSWER_503_PATH`], which the agent
//!    answers 503 itself, and the path [`EXIT_PATH`], which ends the
//!    process at once inside its sandbox, with no answer (the image's
//!    `EXIT_PATH` build argument; the sample built without it has no such
//!    path, nor the other). The scenario records what the caller reads, what
//!    the session driver's log says the door's access-log line carried for
//!    the agent's own 503 and for each 503 after the exit
//!    (status, response flags, Envoy's details, the body's length, the
//!    router's `x-envoy-upstream-service-time`, when the router's first
//!    byte came), what the caller reads on its next request, and what Agent
//!    Substrate reads of the session over 30 s (`RUNNING` or `CRASHED`);
//!    then caller-a ends the session. All of it goes into the traces
//!    (`dead-process.txt`) and into the job's log, as one block. A refusal
//!    of the door or the driver ("try later", 503 with `Retry-After`) never
//!    reached the process, so the exit request is asked again, up to five
//!    times. It fails only when it cannot observe: no session to end, no
//!    answer from the door, a refusal of the exit request each time (said
//!    as `NOT OBSERVED`), no line of the driver's for a 503, a path
//!    missing from the image. The driver writes a line for a 503 alone, so
//!    an agent's 200 is not recorded. An end of `fault-2` that fails is said in the
//!    block and then fails the scenario: it is the suite's only end of a
//!    session whose process died. A later change reads these facts to tell a dead process from
//!    the door's own reply and from an agent's answer.
//!
//! It prints the times: from the deletion to `SUSPENDED`, to the answer,
//! and how long the old pod had left. It adds about four minutes to the
//! job (the wait for the leader to settle and step 4's included), up to
//! `expireAfter` more when agent-sessions left every place taken.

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
const WORKERS: &str = "tenir-workers";

/// The path of the notes image agent-first builds that ends the agent's
/// process (the Dockerfile's `EXIT_PATH`).
pub(super) const EXIT_PATH: &str = "/test/exit-now";

/// The path of the notes image agent-first builds that the agent answers
/// 503 on itself (the Dockerfile's `ANSWER_503_PATH`).
pub(super) const ANSWER_503_PATH: &str = "/test/answer-503";

/// The note caller-a writes in `fault-1`, and reads back from another
/// worker. A body goes to the caller's pod inside a shell's single quotes,
/// so it holds no quote (`Caller::call_in` refuses one).
const NOTE: &str = "a note kept across the end of its worker";

/// The note caller-a writes in `fault-3`, and reads back from another
/// worker after a drain under a new leader.
const NEW_LEADER_NOTE: &str = "a note kept across a drain under a new leader";

/// The note caller-a writes in `fault-2` before its process ends.
const DEAD_NOTE: &str = "a note before its process ends";

/// How long after the worker pod's deletion the session must read
/// `SUSPENDED`.
const SUSPENDED_WITHIN: Duration = Duration::from_secs(30);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::under(cluster, "agent-fault-worker")?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    let clean = trace.check_secrets();
    outcome?;
    clean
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
fn driver_log(cluster: &Cluster) -> anyhow::Result<String> {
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
fn suspends_of<'l>(log: &'l str, actor: &str) -> Vec<(&'l str, &'l str)> {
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
        .context("agent-fault-worker runs on the platform agent-first leaves: run agent-first first, in the same run")?;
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
            waited.elapsed() < expire_after + Duration::from_secs(60),
            "agent-fault-worker needs a place under sessions.max {max}, and Agent Substrate holds {now:?}"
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

    // 5. A dead process, recorded.
    dead_process(cluster, trace, &api, &mut calls, &a, &base).await?;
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

/// Step 5: what a dead process gives on this Agent Substrate, recorded.
/// Fails only when it cannot observe.
async fn dead_process(
    cluster: &Cluster,
    trace: &Trace,
    api: &Api,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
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
        "cannot observe a dead process: caller-a's end of fault-1 got {} {}",
        ended.status,
        ended.body
    );
    let (wrote, _) = patiently(
        calls,
        "fault-2",
        "caller-a writes a note in session fault-2",
        a,
        "POST",
        &format!("{base}/notes"),
        Some(DEAD_NOTE),
    )?;
    ensure!(
        wrote.status == 201,
        "cannot observe a dead process: caller-a's note in fault-2 got {} {}",
        wrote.status,
        wrote.body
    );
    let control = api.control(cluster).await?;
    let actor = control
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
        .context(
            "cannot observe a dead process: no running session of notes after the note in fault-2",
        )?
        .name()
        .to_owned();
    let mut block = vec![format!(
        "DEAD PROCESS, as this Agent Substrate gives it (session fault-2, actor {actor}; recorded, judged by nothing)"
    )];
    let before = session(cluster, api, &actor).await?;
    block.push(format!("before: Agent Substrate reads {before:?}"));
    let said = format!("the door answered 503 for session {actor},");
    // Before its process ends, the agent answers a 503 itself: what the
    // door's line carries for it, beside what it carries below for the 503
    // of a process that is gone.
    let (own, _) = patiently(
        calls,
        "fault-2",
        "caller-a asks the notes agent of fault-2 for a 503 of its own",
        a,
        "GET",
        &format!("{base}{ANSWER_503_PATH}"),
        None,
    )?;
    ensure!(
        own.status == 503 && super::sessions::retry_after(&own.headers).is_none(),
        "cannot observe the agent's own 503: GET {ANSWER_503_PATH} got {} {}: the notes image has no such path (agent-first builds it with ANSWER_503_PATH), or the door or the driver refused it",
        own.status,
        own.body
    );
    let own_lines = lines_said(cluster, &said, &[]).await?;
    block.push(format!(
        "the agent's own 503, before its process ends: the caller read {} in {:.3} s, a body of {} bytes: {:?}; the driver's log of the door's line for it ({}): {}",
        own.status,
        own.seconds,
        own.body.len(),
        own.body.trim(),
        own_lines.len(),
        if own_lines.is_empty() {
            "none".to_owned()
        } else {
            own_lines.join("\n    ")
        }
    ));
    ensure!(
        !own_lines.is_empty(),
        "cannot observe what the door's log carried for the agent's own 503: the driver's log has no line for it within 15 s"
    );
    let asked = Instant::now();
    // A refusal of the door or the driver ("try later": 503 with
    // `Retry-After`) never reached the process, so it is asked again, up to
    // five times; the router's 503 has no `Retry-After`, and is the answer
    // to record.
    let (exit, _) = patiently(
        calls,
        "fault-2",
        "caller-a asks the notes process of fault-2 to end",
        a,
        "GET",
        &format!("{base}{EXIT_PATH}"),
        None,
    )?;
    let refused = exit.status == 503 && super::sessions::retry_after(&exit.headers).is_some();
    ensure!(
        exit.status != 404 && exit.status != 0,
        "cannot observe a dead process: GET {EXIT_PATH} got {} {}: the notes image has no such path (agent-first builds it with EXIT_PATH)",
        exit.status,
        exit.body
    );
    block.push(format!(
        "the exit request: the caller read {} in {:.3} s, a body of {} bytes: {:?}; its headers: {}",
        exit.status,
        exit.seconds,
        exit.body.len(),
        exit.body.trim(),
        exit.headers.trim().replace('\n', " | ")
    ));
    let mut states = Vec::new();
    let mut next = None;
    for at in [0u64, 2, 5, 10, 20, 30] {
        let due = asked + Duration::from_secs(at);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            tokio::time::sleep(wait).await;
        }
        let now = session(cluster, api, &actor).await?;
        states.push(format!(
            "+{:.1} s {}",
            asked.elapsed().as_secs_f64(),
            now.as_ref()
                .map_or_else(|| "gone".to_owned(), |(s, p)| format!("{s:?} on {p}"))
        ));
        if at == 2 {
            let (read, _) = calls.make_in(
                "fault-2",
                "caller-a reads its notes in fault-2 after its process ended",
                a,
                "GET",
                &format!("{base}/notes"),
                None,
                true,
            )?;
            next = Some(format!(
                "the next request, GET /notes at +{:.1} s: the caller read {} in {:.3} s, a body of {} bytes: {:?}",
                asked.elapsed().as_secs_f64(),
                read.status,
                read.seconds,
                read.body.len(),
                read.body.trim()
            ));
        }
    }
    block.extend(next);
    block.push(format!(
        "Agent Substrate reads the session: {}",
        states.join("; ")
    ));
    let lines = lines_said(cluster, &said, &own_lines).await?;
    let exit_said = refused || exit.status != 503 || !lines.is_empty();
    block.push(format!(
        "the driver's log of the door's lines for its 503s ({}): {}",
        lines.len(),
        if lines.is_empty() {
            "none".to_owned()
        } else {
            lines.join("\n    ")
        }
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
    let end_failed = ended.status != 204;
    block.push(format!(
        "caller-a ends the session: {} {}{}",
        ended.status,
        ended.body.trim(),
        if end_failed { " (the end failed)" } else { "" }
    ));
    if refused {
        block.push(format!(
            "NOT OBSERVED: the door or the session driver refused the exit request each time, {} {:?}, so the process was never asked to end",
            exit.status,
            exit.body.trim()
        ));
    }
    let text = block.join("\n  ") + "\n";
    trace.write("dead-process.txt", &text);
    for line in &block {
        trace.say(line.clone());
    }
    super::sessions::notice(
        "agent-fault-worker, a dead process",
        &block[1..].join(" / "),
    );
    ensure!(
        !refused,
        "cannot observe a dead process: the door or the session driver refused the exit request each time ({} {:?})",
        exit.status,
        exit.body.trim()
    );
    ensure!(
        exit_said,
        "cannot observe what the door's log carried: the caller read 503 and the driver's log has no line for it within 15 s"
    );
    ensure!(
        !end_failed,
        "caller-a's end of session fault-2, whose process ended, failed: {} {}",
        ended.status,
        ended.body.trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the scenario sends passes the caller's helper, which a real
    /// run alone would show otherwise: no quote in a body, and session
    /// names of letters, digits and '-' (run 49122893878 failed on
    /// "a body with a quote" before its first note).
    #[test]
    fn what_the_scenario_sends_passes_the_caller_s_helper() {
        for body in [NOTE, NEW_LEADER_NOTE, DEAD_NOTE] {
            assert!(!body.contains('\''), "{body}");
        }
        for session in ["fault-1", "fault-2", "fault-3"] {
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
