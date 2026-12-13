// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A worker goes while a session runs on it (design section 7, the row "A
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
//! 1. Caller-a writes a note in session `fault-1`; Agent Substrate lists
//!    the session `RUNNING` on a worker pod, which the scenario prints.
//! 2. That worker pod is deleted, with its grace period (the pool's
//!    `preStop` hook holds `SIGTERM` back). The session reads `SUSPENDED`
//!    in Agent Substrate within 30 s of the deletion and before
//!    `suspendAfter` has passed since the write, so no idle suspend could
//!    have made it, while the old pod is still there, marked for deletion.
//!    The design's bound: the driver sees the mark within its sweep of a
//!    second, and suspends a session with no request in flight at once,
//!    synchronously (C5: 0.5 to 1.3 s); expected, about 2 to 5 s. The
//!    suspend was the driver's drain: its log says it suspended the session
//!    for `Draining`, after the line that the session's worker pod is
//!    draining, and says no other suspend of the session (`Save` at
//!    `saveEvery`, `Idle` at `suspendAfter`, `Room` for `atOnce`) before it.
//! 3. Caller-a reads its notes in `fault-1`, tried again on 503 with
//!    `Retry-After` as design 6.5 says: 200, with the note it wrote, and
//!    Agent Substrate lists the session on another worker pod than the one
//!    deleted. Expected within the resume time of the agent's CPU limit
//!    (C1: 8.4 s at 250m on a runner), with up to five tries.
//!
//! 4. A dead process, recorded and judged by nothing. Caller-a ends
//!    `fault-1`, writes a note in session `fault-2`, then asks its process to end: the notes
//!    image agent-first builds has the path [`EXIT_PATH`], which ends the
//!    process at once inside its sandbox, with no answer (the image's
//!    `EXIT_PATH` build argument; the sample built without it has no such
//!    path). The scenario records what the caller reads, what the session
//!    driver's log says the door's access-log line carried for each 503
//!    (status, response flags, Envoy's details, the body's length, the
//!    router's `x-envoy-upstream-service-time`, when the router's first
//!    byte came), what the caller reads on its next request, and what Agent
//!    Substrate reads of the session over 30 s (`RUNNING` or `CRASHED`);
//!    then caller-a ends the session. All of it goes into the traces
//!    (`dead-process.txt`) and into the job's log, as one block. It fails
//!    only when it cannot observe: no session to end, no answer from the
//!    door, no line of the driver's for the 503, the path missing from the
//!    image. A later change reads these facts to tell a dead process from
//!    the door's own reply and from an agent's answer.
//!
//! It prints the times: from the deletion to `SUSPENDED`, to the answer,
//! and how long the old pod had left. It adds about a minute and a half to
//! the job, up to `expireAfter` more when agent-sessions left every place
//! taken.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_record::agent::AgentFile;
use tenir_substrate::control::{ActorExt, ate};

use super::sessions::patiently;
use super::{AGENT, CALLERS, Caller, Calls, RUNS, TEAM, Trace, notes_of};
use crate::cluster::Cluster;
use crate::substrate::Api;

/// The worker pool's namespace, the pack's default.
const WORKERS: &str = "tenir-workers";

/// The path of the notes image agent-first builds that ends the agent's
/// process (the Dockerfile's `EXIT_PATH`).
pub(super) const EXIT_PATH: &str = "/test/exit-now";

/// The note caller-a writes in `fault-1`, and reads back from another
/// worker. A body goes to the caller's pod inside a shell's single quotes,
/// so it holds no quote (`Caller::call_in` refuses one).
const NOTE: &str = "a note kept across the end of its worker";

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

    // 1. A note in fault-1, on a worker.
    let note = NOTE;
    let (wrote, _) = patiently(
        &mut calls,
        "fault-1",
        "caller-a writes a note in session fault-1",
        &a,
        "POST",
        &format!("{base}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "caller-a's note: {} {}",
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
        .context("no running session of notes after caller-a's write in fault-1")?;
    let fault = fault.name().to_owned();
    let (state, pod) = session(cluster, &api, &fault)
        .await?
        .context("fault-1's actor")?;
    ensure!(
        state == ate::ActorState::Running && !pod.is_empty(),
        "session fault-1 ({fault}) is {state:?} on '{pod}' after the write"
    );
    let others: Vec<String> = ready_workers(cluster)?
        .into_iter()
        .filter(|w| *w != pod)
        .collect();
    trace.say(format!(
        "session fault-1 is the actor {fault}, running on worker pod {pod}; the other ready worker pods: {others:?}"
    ));
    ensure!(
        !others.is_empty(),
        "agent-fault-worker needs a second ready worker pod besides {pod}, and {WORKERS} has none: the session would have nowhere to resume. It would take a worker pool of two workers or more on this platform"
    );

    // 2. The worker pod is deleted; the session is suspended before it goes.
    let deleted = Instant::now();
    cluster.kubectl(&["-n", WORKERS, "delete", "pod", &pod, "--wait=false"])?;
    trace.say(format!(
        "deleted worker pod {pod}, {:.1} s after the write",
        deleted.duration_since(written).as_secs_f64()
    ));
    let suspended = loop {
        let now = session(cluster, &api, &fault).await?;
        if let Some((ate::ActorState::Suspended, _)) = now {
            break deleted.elapsed();
        }
        ensure!(
            deleted.elapsed() < SUSPENDED_WITHIN,
            "session fault-1 is {now:?} {} s after its worker pod {pod} was deleted",
            SUSPENDED_WITHIN.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let marked = pod_marked(cluster, &pod);
    trace.say(format!(
        "session fault-1 read SUSPENDED {:.2} s after its worker pod was deleted; the pod is {}",
        suspended.as_secs_f64(),
        marked.as_ref().map_or_else(
            || "gone already".to_owned(),
            |at| format!("still there, marked for deletion ({at})")
        )
    ));
    ensure!(
        marked.is_some(),
        "the worker pod {pod} was gone before the session read SUSPENDED: the suspend did not come before the worker's end"
    );
    ensure!(
        written.elapsed() < suspend_after,
        "session fault-1 read SUSPENDED {:.0} s after its write, not before suspendAfter ({} s): an idle suspend could have made it",
        written.elapsed().as_secs_f64(),
        suspend_after.as_secs()
    );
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
    trace.write("driver-after-the-drain.log", &log);
    let suspends = suspends_of(&log, &fault);
    let draining = log.lines().find(|l| {
        l.contains(&format!(
            "session {fault} runs on worker pod {pod}, which is draining"
        ))
    });
    trace.say(format!(
        "the driver's log of session fault-1: {}; its suspends: {:?}",
        draining.map_or("no line that its worker is draining", str::trim),
        suspends.iter().map(|(_, l)| l.trim()).collect::<Vec<_>>()
    ));
    ensure!(
        draining.is_some(),
        "the driver's log has no line that session fault-1 ({fault}) runs on worker pod {pod}, which is draining"
    );
    ensure!(
        suspends.iter().any(|(why, _)| *why == "Draining"),
        "the driver's log says no suspend of session fault-1 ({fault}) for Draining: the suspend was not the driver's drain"
    );
    let others: Vec<&str> = suspends
        .iter()
        .filter(|(why, _)| *why != "Draining")
        .map(|(_, l)| *l)
        .collect();
    ensure!(
        others.is_empty(),
        "the driver's log says another suspend of session fault-1 ({fault}), which could explain the one seen: {others:?}"
    );

    // 3. The next request reads the note, from another worker.
    let (read, took) = patiently(
        &mut calls,
        "fault-1",
        "caller-a reads its notes in fault-1 after its worker went",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        read.status == 200 && notes_of(&read.body)? == [note],
        "caller-a's read after the worker went: {} {}",
        read.status,
        read.body
    );
    let (state, now_on) = session(cluster, &api, &fault)
        .await?
        .context("fault-1's actor after the read")?;
    trace.say(format!(
        "caller-a read its note in {took:.2} s, {:.1} s after the deletion; the session is {state:?} on worker pod {now_on}",
        deleted.elapsed().as_secs_f64()
    ));
    ensure!(
        now_on != pod,
        "session fault-1 answered from {now_on}, the worker pod that was deleted"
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

    // 4. A dead process, recorded.
    dead_process(cluster, trace, &api, &mut calls, &a, &base).await?;
    trace.say(format!(
        "agent-fault-worker took {:.0} s",
        began.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// Step 4: what a dead process gives on this Agent Substrate, recorded.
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
    let asked = Instant::now();
    let (exit, _) = calls.make_in(
        "fault-2",
        "caller-a asks the notes process of fault-2 to end",
        a,
        "GET",
        &format!("{base}{EXIT_PATH}"),
        None,
        true,
    )?;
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
    let said = format!("the door answered 503 for session {actor},");
    let mut lines = Vec::new();
    let waited = Instant::now();
    while waited.elapsed() < Duration::from_secs(15) {
        let log = driver_log(cluster)?;
        lines = log
            .lines()
            .filter(|l| l.contains(&said))
            .map(|l| l.trim().to_owned())
            .collect();
        if !lines.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let exit_said = exit.status != 503 || !lines.is_empty();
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
    block.push(format!(
        "caller-a ends the session: {} {}",
        ended.status,
        ended.body.trim()
    ));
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
        exit_said,
        "cannot observe what the door's log carried: the caller read 503 and the driver's log has no line for it within 15 s"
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
        for body in [NOTE, DEAD_NOTE] {
            assert!(!body.contains('\''), "{body}");
        }
        for session in ["fault-1", "fault-2"] {
            assert!(
                session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "{session}"
            );
        }
        assert!(EXIT_PATH.bytes().all(|b| b != b'\''));
    }
}
