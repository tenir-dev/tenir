// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agents keep serving when Tenir is uninstalled: work does not need Tenir.
//! It runs last on the platform agent-first leaves, in the same job, after
//! agent-fault-worker, since it takes Tenir away: nothing runs after it on
//! that platform. It reads notes and its callers as agent-sessions does,
//! from the agent's ConfigMap and the pods agent-first left; run alone on a
//! cluster without that platform, it says so and fails.
//!
//! 0. It starts from no serving session of notes: agent-fault-worker ends
//!    its own, and any other expires within `expireAfter`, so the scenario
//!    waits `expireAfter` and a minute at most.
//! 1. Before: caller-a keeps a note in `kept-suspended`, then in
//!    `kept-running`, then opens a third session, `kept-room`. With `atOnce`
//!    2 the driver makes room by suspending the quietest, `kept-suspended`:
//!    Agent Substrate lists it `SUSPENDED` and `kept-running` `RUNNING`.
//!    caller-a ends `kept-room`. A suspend for room rather than an idle one
//!    leaves `kept-suspended` most of `expireAfter` to be read after Tenir
//!    has gone.
//! 2. Tenir leaves the cluster exactly as `tenir install --uninstall` says:
//!    the scenario runs every `kubectl` line it prints, in order, as
//!    remove-tenir does, and caller-a reads `kept-running` after each. Then
//!    `tenir-system` and the `tenir-reader` ClusterRole are gone, Argo CD
//!    holds no application of the record, and every pod that runs Tenir's
//!    image is a key relay of the door or a team's session driver. The
//!    suite's keeper runs in the suite's process, and only on the ticks a
//!    scenario drives: this scenario makes no keeper and drives none, and
//!    agent-first's record lived in agent-first's own temporary directory.
//!    So from here nothing of Tenir acts on the cluster but the door and the
//!    driver. The keeper's account is gone with `tenir-system`, so the
//!    scenario reads Agent Substrate's list of actors, from the start, with
//!    a token of growth's session driver's account, the editor of growth's
//!    atespace.
//! 3. After, each judged on its own, so that one run says every fault:
//!    - `kept-suspended`, `SUSPENDED`, is resumed by a request and reads its
//!      note (read first: it expires `expireAfter` after its last request);
//!    - `kept-running` reads its note;
//!    - a new session, `after-1`, keeps a note, reads `SUSPENDED` in Agent
//!      Substrate after `suspendAfter` (and before `suspendAfter` and a
//!      margin), and reads its note back;
//!    - caller-a ends `after-1`: 204, and its actor is gone within 30 s;
//!    - caller-b, which notes no longer lists, is refused 403 with the
//!      driver's own words for a caller the agent does not list;
//!    - the leading driver's pod is deleted: the session `after-lead`
//!      answers with its note within agent-sessions' bound for a change of
//!      leader, and the Deployment brings a pod back, ready, running the
//!      image of the pod it replaced, from the node;
//!    - one door pod is deleted: caller-a's session `after-door` is answered
//!      through the Service, with its note, every few seconds until the
//!      Deployment's new pod is ready, and then through that new pod
//!      itself, by its address, which needs its key relay to have fetched
//!      the API server's keys and its certificates to have been issued,
//!      none of it by Tenir. Its key relay runs the image of the pod it
//!      replaced;
//!    - what is left is listed and compared with what the uninstall's text
//!      and the guide say stays: the door, each team's driver, its lease
//!      and accounts, the agents' files, the guard on the keeper's right to
//!      try agents and its Role, and the driver's reader in the workers'
//!      namespace; anything else of the kinds listed fails;
//!    - nothing put Tenir back: `tenir-system` and the record's
//!      applications are still gone.
//!
//! What it saw goes under `agent-first/agent-remove-tenir/`, checked for
//! secrets as agent-first's traces are. It adds about ten minutes to the
//! job: up to `expireAfter` for the sessions agent-fault-worker left, and
//! `suspendAfter` for the new session's idle suspend.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_packs::render::{door, session_driver};
use tenir_record::agent::{AgentFile, SCENARIO_ACCOUNT, TRIAL_ACCOUNT};
use tenir_sessions::SuspendFor;
use tenir_sessions::door::DEAD_LINES_LATE;
use tenir_substrate::control::ate;

use super::common::{self, lab};
use super::fault_worker::{WORKERS, driver_log, suspends_of};
use super::sessions::{
    LEADER_CHANGE_WITHIN, Session, leader_change, notice, patiently, patiently_at,
    serving_of_notes, sessions, wait_for,
};
use super::{
    AGENT, CALLERS, Caller, Calls, DOOR, RUNS, TEAM, Trace, command_tenir, image_repository,
    not_ready_pods, notes_of,
};
use crate::cluster::Cluster;
use crate::substrate::Api;

/// How long a deleted pod of the door or the driver may take to be back,
/// ready: its image is on the node, its certificates are issued in
/// seconds, and its readiness is probed every 5 s (the door) or 10 s (the
/// driver). Five minutes is more than ten times what the build's own
/// rollouts took for a pod on the runner.
const BACK_WITHIN: Duration = Duration::from_secs(300);

/// The margin over `suspendAfter` for an idle suspend to show in Agent
/// Substrate's list: the driver's sweep runs every second, the list here
/// every 2 s, and the runner is slow. agent-sessions uses the same.
const IDLE_MARGIN: Duration = Duration::from_secs(45);

/// How long a session the caller ended may take to leave Agent Substrate's
/// list: agent-sessions' bound.
const ENDED_WITHIN: Duration = Duration::from_secs(30);

/// What is kept of kept-suspended's `expireAfter` for the checks after the
/// uninstall and its read: the uninstall's commands must end before only
/// this is left.
const READ_MARGIN: Duration = Duration::from_secs(20);

/// The pause between two reads of `after-door` while a door pod is
/// replaced.
const DOOR_READ_EVERY: Duration = Duration::from_secs(3);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::under(cluster, "agent-remove-tenir")?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    let clean = trace.check_secrets();
    outcome?;
    clean
}

/// The judgements after Tenir left, each said as it is made, and the ones
/// that failed.
struct Judged<'t> {
    trace: &'t Trace,
    failed: Vec<String>,
    passed: usize,
}

impl Judged<'_> {
    fn said(&mut self, what: &str, outcome: anyhow::Result<String>) {
        match outcome {
            Ok(line) => {
                self.passed += 1;
                self.trace.say(format!("PASS {what}: {line}"));
            }
            Err(e) => {
                self.trace.say(format!("FAIL {what}: {e:#}"));
                self.failed.push(what.to_owned());
            }
        }
    }
}

/// One pod, as the API server has it now.
#[derive(Debug, Clone)]
struct Pod {
    name: String,
    ip: String,
    node: String,
    ready: bool,
    deleting: bool,
    /// The id of the image each container ran, by the container's name,
    /// as the node's runtime gave it.
    images: BTreeMap<String, String>,
}

fn pods(cluster: &Cluster, namespace: &str, selector: &str) -> anyhow::Result<Vec<Pod>> {
    let list: Value = serde_json::from_str(
        &cluster.kubectl(&["-n", namespace, "get", "pods", "-l", selector, "-o", "json"])?,
    )?;
    Ok(list["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            Pod {
                name: text(&p["metadata"]["name"]),
                ip: text(&p["status"]["podIP"]),
                node: text(&p["spec"]["nodeName"]),
                ready: p["status"]["conditions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|c| c["type"] == "Ready" && c["status"] == "True"),
                deleting: !p["metadata"]["deletionTimestamp"].is_null(),
                images: ["initContainerStatuses", "containerStatuses"]
                    .iter()
                    .flat_map(|l| p["status"][*l].as_array().into_iter().flatten())
                    .map(|c| (text(&c["name"]), text(&c["imageID"])))
                    .collect(),
            }
        })
        .collect())
}

/// Each pod of `namespace` with its phase and its conditions' reasons, for a
/// pod that did not come back: a pod not scheduled has no container to say
/// why.
fn pods_said(cluster: &Cluster, namespace: &str) -> String {
    let phases = cluster
        .kubectl(&[
            "-n",
            namespace,
            "get",
            "pods",
            "-o",
            "jsonpath={range .items[*]}{.metadata.name} {.status.phase}: {range .status.conditions[*]}{.type}={.status} {.reason} {.message}; {end}{\"\\n\"}{end}",
        ])
        .unwrap_or_else(|e| format!("the pods of {namespace} could not be read: {e:#}"));
    format!("{phases}{}", not_ready_pods(cluster, &[namespace]))
}

/// Waits, every 2 s and until [`BACK_WITHIN`] after `since`, the delete of
/// `gone`, until `selector` names `want` pods that are ready and not being
/// deleted, none of them `gone`. Gives them and the time from `since` to
/// when they were seen so.
fn back_ready(
    cluster: &Cluster,
    namespace: &str,
    selector: &str,
    gone: &str,
    want: usize,
    since: Instant,
) -> anyhow::Result<(Vec<Pod>, Duration)> {
    loop {
        let now = pods(cluster, namespace, selector)?;
        let ready: Vec<Pod> = now
            .iter()
            .filter(|p| p.ready && !p.deleting && p.name != gone)
            .cloned()
            .collect();
        if ready.len() >= want {
            return Ok((ready, since.elapsed()));
        }
        ensure!(
            since.elapsed() < BACK_WITHIN,
            "{namespace} has {} pods of {selector} ready, not {want}, {} s after {gone} was deleted: {now:?}\n{}",
            ready.len(),
            BACK_WITHIN.as_secs(),
            pods_said(cluster, namespace)
        );
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// What the scenario reads of notes and its callers on the platform
/// agent-first left.
struct Platform {
    suspend_after: Duration,
    expire_after: Duration,
    at_once: u32,
}

fn platform(cluster: &Cluster, trace: &Trace) -> anyhow::Result<Platform> {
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
        .context("agent-remove-tenir runs on the platform agent-first leaves: run agent-first first, in the same run")?;
    let file = AgentFile::read(&text).map_err(|e| anyhow::anyhow!("the agent's file: {e:?}"))?;
    let settings = &file.settings;
    let suspend_after = Duration::from_secs(settings.suspend_after.seconds());
    let expire_after = Duration::from_secs(settings.sessions.expire_after.seconds());
    let max = settings.sessions.max;
    trace.say(format!(
        "notes, as its file says: suspendAfter {} s, expireAfter {} s, sessions.max {max}, atOnce {}",
        suspend_after.as_secs(),
        expire_after.as_secs(),
        settings.at_once
    ));
    // Three sessions at once (kept-suspended, kept-running and one more),
    // two of them running, and an idle suspend and an expiry within the
    // scenario's waits.
    ensure!(
        max >= 3
            && settings.at_once == 2
            && suspend_after <= Duration::from_secs(120)
            && expire_after <= Duration::from_secs(300)
            && expire_after > suspend_after + IDLE_MARGIN,
        "agent-remove-tenir needs notes' short settings (sessions.max 3 or more, atOnce 2, suspendAfter at most 2 m, expireAfter at most 5 m), as fixtures/records/agent-first and agent-first's last change give them"
    );
    let listed: Vec<String> = settings
        .callers
        .iter()
        .filter_map(|c| match c {
            tenir_record::agent::Caller::Pod { namespace, account }
                if namespace.as_str() == CALLERS =>
            {
                Some(account.as_str().to_owned())
            }
            _ => None,
        })
        .collect();
    ensure!(
        listed.iter().any(|p| p == "caller-a") && !listed.iter().any(|p| p == "caller-b"),
        "agent-remove-tenir needs caller-a listed by notes and caller-b not, as agent-first's change of callers leaves them; notes lists {listed:?}"
    );
    cluster
        .kubectl(&["-n", CALLERS, "get", "pod", "caller-a", "caller-b"])
        .context(
            "agent-remove-tenir runs on the platform agent-first leaves: its callers are not there",
        )?;
    trace.say(format!(
        "notes lists the pod callers {listed:?}: caller-a makes the sessions, caller-b is the caller it does not list"
    ));
    Ok(Platform {
        suspend_after,
        expire_after,
        at_once: settings.at_once,
    })
}

/// The one serving session of notes in `after` that `before` does not hold.
fn new_session(before: &[Session], after: &[Session], what: &str) -> anyhow::Result<Session> {
    let new: Vec<&Session> = after
        .iter()
        .filter(|s| !before.iter().any(|b| b.uid == s.uid))
        .collect();
    ensure!(
        new.len() == 1,
        "{what} made {} new sessions: {new:?}",
        new.len()
    );
    Ok(new[0].clone())
}

/// caller-a's note in `session`: 201, after the waits the driver asks.
fn write_note(
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    session: &str,
    note: &str,
) -> anyhow::Result<()> {
    let (wrote, _) = patiently(
        calls,
        session,
        &format!("caller-a writes a note in {session}"),
        a,
        "POST",
        &format!("{base}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "caller-a's note in {session}: {} {}",
        wrote.status,
        wrote.body
    );
    Ok(())
}

/// caller-a reads `session`, through the door's Service or, with `pod_ip`,
/// that door's pod: 200 with `note` alone. Gives the time of every try.
fn read_note(
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    pod_ip: Option<&str>,
    session: &str,
    what: &str,
    note: &str,
) -> anyhow::Result<f64> {
    let (read, took) = patiently_at(
        calls,
        pod_ip,
        session,
        what,
        a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(read.status == 200, "{what}: {} {}", read.status, read.body);
    ensure!(
        notes_of(&read.body)? == [note],
        "{what}: it read {:?}, not its note {note:?}",
        read.body
    );
    Ok(took)
}

/// caller-a ends `session`: 204, or 404 for one already gone.
fn end_session(
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    session: &str,
) -> anyhow::Result<u16> {
    let (ended, _) = patiently(
        calls,
        session,
        &format!("caller-a ends {session}"),
        a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    ensure!(
        matches!(ended.status, 204 | 404),
        "caller-a's end of {session}: {} {}",
        ended.status,
        ended.body
    );
    Ok(ended.status)
}

/// The driver's own line that it suspended the actor `actor` for `want`,
/// and for nothing else: its log, both replicas, read as
/// agent-fault-worker reads it, and kept. Gives the line.
fn suspended_for(
    cluster: &Cluster,
    trace: &Trace,
    actor: &str,
    want: SuspendFor,
) -> anyhow::Result<String> {
    let want = format!("{want:?}");
    let log = driver_log(cluster)?;
    trace.write(&format!("driver-after-the-suspend-of-{actor}.log"), &log);
    let suspends = suspends_of(&log, actor);
    let line = suspends
        .iter()
        .find(|(why, _)| *why == want)
        .map(|(_, line)| line.trim().to_owned())
        .with_context(|| {
            format!("the driver's log says no suspend of {actor} for {want}: {suspends:?}")
        })?;
    let other: Vec<&&str> = suspends
        .iter()
        .filter(|(why, _)| *why != want)
        .map(|(why, _)| why)
        .collect();
    ensure!(
        other.is_empty(),
        "the driver's log says other suspends of {actor} than for {want}: {other:?}"
    );
    Ok(line)
}

/// caller-a ends each of `sessions`, 204 or 404, and the trace says how
/// each end answered: a failure here is said, and judged by the step that
/// needs the room.
fn end_quietly(
    trace: &Trace,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    sessions: &[&str],
) {
    let said: Vec<String> = sessions
        .iter()
        .map(|session| match end_session(calls, a, base, session) {
            Ok(status) => format!("{session} {status}"),
            Err(e) => format!("{session}: {e:#}"),
        })
        .collect();
    trace.say(format!(
        "the scenario's sessions ended before the next step: {}",
        said.join("; ")
    ));
}

fn state_of(list: &[Session], uid: &str) -> Option<ate::ActorState> {
    list.iter().find(|s| s.uid == uid).map(|s| s.state)
}

fn said_state(state: Option<ate::ActorState>) -> &'static str {
    state.map_or("gone", |s| s.as_str_name())
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let began = Instant::now();
    let platform = platform(cluster, trace)?;
    let packs = common::packs()?;
    let tenir_image =
        tenir_packs::mirror::tenir_image(&packs, tenir_packs::mirror::TENIR_REPOSITORY)
            .context("the tenir pack pins no release")?;
    // The keeper's account goes with tenir-system: the scenario reads Agent
    // Substrate's list throughout with the account of growth's driver,
    // which the atespace makes its editor.
    let api = Api::as_account(RUNS, session_driver::NAME);
    trace.say(format!(
        "Agent Substrate's list of actors is read with a token of {RUNS}/{}, the editor of {TEAM}'s atespace: the keeper's account goes with tenir-system",
        session_driver::NAME
    ));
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
    let mut calls = Calls { trace, n: 0 };
    let base = format!("/{TEAM}/{AGENT}");

    // 0. No serving session of notes left from the scenarios before.
    let left = sessions(cluster, &api, trace, "left before agent-remove-tenir").await?;
    if !left.is_empty() {
        let within = platform.expire_after + Duration::from_secs(60);
        trace.say(format!(
            "START: sessions of notes left by the scenarios before: {:?}; waiting {} s at most (expireAfter and a minute) until none is left",
            left.iter()
                .map(|s| (&s.name, s.state.as_str_name()))
                .collect::<Vec<_>>(),
            within.as_secs()
        ));
        let waited = wait_for(
            cluster,
            &api,
            trace,
            "no session of notes is left",
            within,
            |now| !now.iter().any(|s| serving_of_notes(&s.name)),
        )
        .await?;
        trace.say(format!(
            "START: no session of notes is left after {:.0} s",
            waited.as_secs_f64()
        ));
    }
    let none = sessions(cluster, &api, trace, "before agent-remove-tenir").await?;
    ensure!(
        none.is_empty(),
        "agent-remove-tenir starts from no session of notes, and Agent Substrate holds {none:?}"
    );

    // 1. Before: one session left running, one suspended.
    let note_suspended = "a note kept in a session suspended when Tenir left";
    let note_running = "a note kept in a session running when Tenir left";
    write_note(&mut calls, &a, &base, "kept-suspended", note_suspended)?;
    let suspended_written = Instant::now();
    // The door tells the driver that a request ended by a log line that
    // comes up to a second late, from each door pod on its own timer, and
    // the driver counts a request in flight until its line comes: it
    // promises to suspend the session quiet longest among those it knows
    // idle, not to order writes closer than its lines. So each session's
    // last request is given the time of the driver's wait for late lines
    // before the next session is made.
    // The bound: the door's wait for a late line, at its default batch of one second.
    tokio::time::sleep(DEAD_LINES_LATE).await;
    let one = sessions(cluster, &api, trace, "after kept-suspended's write").await?;
    let kept_suspended = new_session(&none, &one, "the write in kept-suspended")?;
    write_note(&mut calls, &a, &base, "kept-running", note_running)?;
    // kept-running's last request: it stays RUNNING while it is quieter
    // than suspendAfter.
    let mut running_last = Instant::now();
    // The bound: the door's wait for a late line, at its default batch of one second.
    tokio::time::sleep(DEAD_LINES_LATE).await;
    let two = sessions(cluster, &api, trace, "after kept-running's write").await?;
    let kept_running = new_session(&one, &two, "the write in kept-running")?;
    // A third session makes room under atOnce 2 by suspending the quietest,
    // kept-suspended.
    write_note(&mut calls, &a, &base, "kept-room", "a note that makes room")?;
    let three = sessions(cluster, &api, trace, "after kept-room's write").await?;
    let room = new_session(&two, &three, "the write in kept-room")?;
    wait_for(
        cluster,
        &api,
        trace,
        "kept-suspended reads SUSPENDED and kept-running RUNNING",
        ENDED_WITHIN,
        |now| {
            state_of(now, &kept_suspended.uid) == Some(ate::ActorState::Suspended)
                && state_of(now, &kept_running.uid) == Some(ate::ActorState::Running)
        },
    )
    .await?;
    let why = suspended_for(cluster, trace, &kept_suspended.name, SuspendFor::Room)?;
    trace.say(format!(
        "BEFORE: the driver's log for kept-suspended: {why}"
    ));
    end_session(&mut calls, &a, &base, "kept-room")?;
    wait_for(
        cluster,
        &api,
        trace,
        "kept-room is gone after its end",
        ENDED_WITHIN,
        |now| state_of(now, &room.uid).is_none(),
    )
    .await?;
    let before = sessions(cluster, &api, trace, "before Tenir leaves").await?;
    let quiet = running_last.elapsed();
    ensure!(
        quiet < platform.suspend_after
            || state_of(&before, &kept_running.uid) == Some(ate::ActorState::Running),
        "the runner's margin was used up, not a fault seen: kept-running had been quiet {:.0} s when Agent Substrate was read, past suspendAfter {} s, so the driver may have suspended it for being idle before Tenir left",
        quiet.as_secs_f64(),
        platform.suspend_after.as_secs()
    );
    ensure!(
        state_of(&before, &kept_suspended.uid) == Some(ate::ActorState::Suspended)
            && state_of(&before, &kept_running.uid) == Some(ate::ActorState::Running),
        "before Tenir leaves, kept-suspended reads {} and kept-running {}: {before:?}",
        said_state(state_of(&before, &kept_suspended.uid)),
        said_state(state_of(&before, &kept_running.uid))
    );
    trace.say(format!(
        "MARGINS before Tenir leaves: kept-running quiet {:.0} s, {:.0} s of suspendAfter {} s left; kept-suspended quiet {:.0} s, {:.0} s of expireAfter {} s left",
        quiet.as_secs_f64(),
        platform.suspend_after.saturating_sub(quiet).as_secs_f64(),
        platform.suspend_after.as_secs(),
        suspended_written.elapsed().as_secs_f64(),
        platform
            .expire_after
            .saturating_sub(suspended_written.elapsed())
            .as_secs_f64(),
        platform.expire_after.as_secs()
    ));
    trace.say(format!(
        "BEFORE: kept-suspended ({}) reads SUSPENDED, suspended for room by kept-room's open {:.0} s after its write, and kept-running ({}) reads RUNNING; kept-room was ended",
        kept_suspended.name,
        suspended_written.elapsed().as_secs_f64(),
        kept_running.name
    ));
    let drivers_before = pods(cluster, RUNS, &driver_selector())?;
    let doors_before = pods(cluster, DOOR, &door_selector())?;
    trace.say(format!(
        "BEFORE: the driver's pods {:?}, the door's pods {:?}",
        drivers_before.iter().map(|p| &p.name).collect::<Vec<_>>(),
        doors_before.iter().map(|p| &p.name).collect::<Vec<_>>()
    ));
    // The containers that run Tenir's image where agents serve: each door
    // pod's key relay and each driver pod's container, as seen now. AX,
    // which stays as the uninstall's text says, runs Tenir's image in its
    // database's pod; this platform has no AX, and a pod of AX's is said,
    // not counted.
    let repositories = tenir_repositories(&tenir_image);
    let ax = packs
        .get("ax")
        .and_then(|p| p.parameters.iter().find(|x| x.name == "namespace"))
        .and_then(|x| x.default.clone())
        .unwrap_or_default();
    let not_ax = |c: &String| ax.is_empty() || !c.starts_with(&format!("{ax}/"));
    let mut serving: Vec<String> = doors_before
        .iter()
        .filter(|p| !p.deleting)
        .map(|p| format!("{DOOR}/{} key-relay", p.name))
        .chain(
            drivers_before
                .iter()
                .filter(|p| !p.deleting)
                .map(|p| format!("{RUNS}/{} {}", p.name, session_driver::NAME)),
        )
        .collect();
    serving.sort();
    let doors = serving
        .iter()
        .filter(|c| c.starts_with(&format!("{DOOR}/")))
        .count();
    ensure!(
        doors >= 1 && serving.len() > doors,
        "before Tenir leaves, the door's key relays and the driver's containers are {serving:?}: the platform agent-first leaves has both"
    );
    let tenir_before: Vec<String> = tenir_pods(cluster, &repositories)?
        .into_iter()
        .filter(|c| not_ax(c))
        .collect();
    trace.write(
        "tenir-image-pods-before.txt",
        &(tenir_before.join("\n") + "\n"),
    );
    ensure!(
        serving.iter().all(|c| tenir_before.contains(c)),
        "before Tenir leaves, the containers found running Tenir's image by {repositories:?} are {tenir_before:?}, which miss some of the door's key relays and the driver's containers {serving:?}: the check after the uninstall would not see them"
    );

    // 2. Tenir leaves, as `tenir install --uninstall` says.
    let cluster_name = lab();
    let steps = command_tenir(&["install", "--cluster", cluster_name.as_str(), "--uninstall"])?;
    trace.write("uninstall.txt", &steps);
    // Each command, the namespace's deletion among them, must end while
    // kept-suspended can still be read: before its expireAfter, less
    // READ_MARGIN for the checks and the reads after.
    let uninstall_by = suspended_written + platform.expire_after.saturating_sub(READ_MARGIN);
    trace.say(format!(
        "UNINSTALL: its commands have {:.0} s to end, until {} s of kept-suspended's expireAfter {} s are left",
        uninstall_by
            .saturating_duration_since(Instant::now())
            .as_secs_f64(),
        READ_MARGIN.as_secs(),
        platform.expire_after.as_secs()
    ));
    let mut during = Vec::new();
    for line in steps.lines().filter(|l| l.starts_with("kubectl ")) {
        let args: Vec<&str> = line["kubectl ".len()..].split_whitespace().collect();
        let started = Instant::now();
        let limit = uninstall_by.saturating_duration_since(started);
        ensure!(
            !limit.is_zero(),
            "the runner's margin was used up, not a fault seen: the uninstall's commands before `kubectl {}` took until less than {} s of kept-suspended's expireAfter {} s was left",
            args.join(" "),
            READ_MARGIN.as_secs(),
            platform.expire_after.as_secs()
        );
        let out = cluster.kubectl_within(&args, limit).with_context(|| {
            format!(
                "`kubectl {}`, given {:.0} s, the rest of kept-suspended's expireAfter but {} s: if it ran out, the runner's margin was used up",
                args.join(" "),
                limit.as_secs_f64(),
                READ_MARGIN.as_secs()
            )
        })?;
        trace.say(format!(
            "UNINSTALL: kubectl {} ({:.1} s, {:.0} s given): {}",
            args.join(" "),
            started.elapsed().as_secs_f64(),
            limit.as_secs_f64(),
            out.trim().replace('\n', "; ")
        ));
        let read = read_note(
            &mut calls,
            &a,
            &base,
            None,
            "kept-running",
            "caller-a reads kept-running while Tenir leaves",
            note_running,
        );
        running_last = Instant::now();
        during.push(match read {
            Ok(_) => format!("after `{}`: its note", args.join(" ")),
            Err(e) => format!("after `{}`: FAILED {e:#}", args.join(" ")),
        });
    }
    let left_at = Instant::now();
    let gone =
        |args: &[&str]| -> anyhow::Result<bool> { Ok(cluster.kubectl(args)?.trim().is_empty()) };
    ensure!(
        gone(&[
            "get",
            "namespace",
            "tenir-system",
            "--ignore-not-found",
            "-o",
            "name"
        ])?,
        "tenir-system is still there after the uninstall"
    );
    ensure!(
        gone(&[
            "get",
            "clusterrole,clusterrolebinding",
            "tenir-reader",
            "--ignore-not-found",
            "-o",
            "name"
        ])?,
        "tenir-reader is still there after the uninstall"
    );
    let applications = record_applications(cluster)?;
    ensure!(
        applications.is_empty(),
        "Argo CD still holds the record's applications {applications:?}"
    );
    let running_tenir: Vec<String> = tenir_pods(cluster, &repositories)?;
    trace.write("tenir-image-pods.txt", &(running_tenir.join("\n") + "\n"));
    let counted: Vec<String> = running_tenir
        .iter()
        .filter(|c| not_ax(c))
        .cloned()
        .collect();
    ensure!(
        counted == serving,
        "after the uninstall, the containers that run Tenir's image ({repositories:?}) are {counted:?}, not exactly the door's key relays and the driver's containers seen before it, {serving:?}"
    );
    trace.say(format!(
        "TENIR LEFT: tenir-system and tenir-reader are gone, and Argo CD holds no application of the record. Nothing of Tenir acts from here but the door and the driver: the containers that run Tenir's image ({repositories:?}) are exactly the door's key relays and the driver's containers seen before the uninstall, {counted:?}, as they were before it; the suite's keeper runs in the suite's process only on the ticks a scenario drives, and this scenario makes no keeper and drives none"
    ));

    // 3. After, each judged on its own.
    let mut judged = Judged {
        trace,
        failed: Vec::new(),
        passed: 0,
    };
    judged.said(
        "kept-running answered while Tenir left",
        if during.iter().any(|d| d.contains("FAILED")) {
            Err(anyhow::anyhow!("{}", during.join("; ")))
        } else {
            Ok(during.join("; "))
        },
    );

    // kept-suspended first: it expires expireAfter after its last request.
    let outcome = async {
        let quiet = suspended_written.elapsed();
        ensure!(
            quiet < platform.expire_after,
            "the runner's margin was used up, not a fault seen: kept-suspended's last request was {:.0} s ago, past expireAfter {} s, so the driver may have ended it (the uninstall took {:.0} s)",
            quiet.as_secs_f64(),
            platform.expire_after.as_secs(),
            (left_at - suspended_written).as_secs_f64()
        );
        let now = sessions(cluster, &api, trace, "kept-suspended before its read").await?;
        let was = state_of(&now, &kept_suspended.uid);
        ensure!(
            was == Some(ate::ActorState::Suspended),
            "kept-suspended reads {} before its read, not SUSPENDED",
            said_state(was)
        );
        let took = read_note(
            &mut calls,
            &a,
            &base,
            None,
            "kept-suspended",
            "caller-a reads kept-suspended after Tenir left",
            note_suspended,
        )?;
        let after = sessions(cluster, &api, trace, "kept-suspended after its read").await?;
        let is = state_of(&after, &kept_suspended.uid);
        ensure!(
            is == Some(ate::ActorState::Running),
            "kept-suspended reads {} after its read, not RUNNING",
            said_state(is)
        );
        Ok::<String, anyhow::Error>(format!(
            "SUSPENDED before, read {:.0} s after its last request with {:.0} s of expireAfter {} s left, resumed by the read under the same actor {}, which answered its note in {took:.1} s with its tries, and reads RUNNING",
            quiet.as_secs_f64(),
            platform.expire_after.saturating_sub(quiet).as_secs_f64(),
            platform.expire_after.as_secs(),
            kept_suspended.name
        ))
    }
    .await;
    judged.said("the suspended session resumes and reads its note", outcome);

    let outcome = async {
        let quiet = running_last.elapsed();
        let now = sessions(cluster, &api, trace, "kept-running before its read").await?;
        let was = state_of(&now, &kept_running.uid);
        ensure!(
            was.is_some() || quiet < platform.expire_after,
            "the runner's margin was used up, not a fault seen: kept-running is gone, quiet {:.0} s, past expireAfter {} s",
            quiet.as_secs_f64(),
            platform.expire_after.as_secs()
        );
        ensure!(was.is_some(), "kept-running is gone from Agent Substrate");
        let took = read_note(
            &mut calls,
            &a,
            &base,
            None,
            "kept-running",
            "caller-a reads kept-running after Tenir left",
            note_running,
        )?;
        Ok::<String, anyhow::Error>(format!(
            "the actor {} read {} before the read, quiet {:.0} s ({:.0} s of suspendAfter {} s left, {:.0} s of expireAfter {} s), and answered its note in {took:.1} s with its tries",
            kept_running.name,
            said_state(was),
            quiet.as_secs_f64(),
            platform.suspend_after.saturating_sub(quiet).as_secs_f64(),
            platform.suspend_after.as_secs(),
            platform.expire_after.saturating_sub(quiet).as_secs_f64(),
            platform.expire_after.as_secs()
        ))
    }
    .await;
    judged.said("the running session reads its note", outcome);

    let outcome = async {
        let note = "a note kept in a session opened after Tenir left";
        let was = sessions(cluster, &api, trace, "before after-1").await?;
        write_note(&mut calls, &a, &base, "after-1", note)?;
        let written = Instant::now();
        let now = sessions(cluster, &api, trace, "after after-1's write").await?;
        let new = new_session(&was, &now, "the write in after-1")?;
        let within = platform.suspend_after + IDLE_MARGIN;
        wait_for(
            cluster,
            &api,
            trace,
            "after-1 is suspended",
            within,
            |now| state_of(now, &new.uid) == Some(ate::ActorState::Suspended),
        )
        .await?;
        let idle = written.elapsed();
        ensure!(
            idle + Duration::from_secs(2) >= platform.suspend_after,
            "after-1 read SUSPENDED {:.1} s after its write, before suspendAfter {} s: not the driver's idle suspend",
            idle.as_secs_f64(),
            platform.suspend_after.as_secs()
        );
        let why = suspended_for(cluster, trace, &new.name, SuspendFor::Idle)?;
        let took = read_note(
            &mut calls,
            &a,
            &base,
            None,
            "after-1",
            "caller-a reads after-1 after its idle suspend",
            note,
        )?;
        let ended = end_session(&mut calls, &a, &base, "after-1")?;
        ensure!(ended == 204, "caller-a's end of after-1 answered {ended}");
        wait_for(
            cluster,
            &api,
            trace,
            "after-1 is gone after its end",
            ENDED_WITHIN,
            |now| state_of(now, &new.uid).is_none(),
        )
        .await?;
        Ok::<String, anyhow::Error>(format!(
            "the new session {} kept its note, read SUSPENDED {:.1} s after its write (suspendAfter {} s, looked for {} s at most), the driver's log saying {why}, and read its note back in {took:.1} s with its tries; then caller-a's DELETE answered 204 and the actor was gone within {} s",
            new.name,
            idle.as_secs_f64(),
            platform.suspend_after.as_secs(),
            within.as_secs(),
            ENDED_WITHIN.as_secs()
        ))
    }
    .await;
    judged.said(
        "a new session opens, is suspended by the driver, reads its note back, and ends at its caller's request",
        outcome,
    );

    let outcome = (|| {
        let words = tenir_sessions::Refusal::NotACaller {
            agent: AGENT.to_owned(),
            caller: format!("pod:{CALLERS}/{}", b.pod),
        }
        .to_string();
        let (refused, _) = calls.make_in(
            "after-refused",
            "caller-b, not listed, calls after Tenir left",
            &b,
            "GET",
            &format!("{base}/notes"),
            None,
            true,
        )?;
        ensure!(
            refused.status == 403 && refused.body.contains(&words),
            "caller-b: {} {}, not 403 with {words:?}",
            refused.status,
            refused.body
        );
        Ok::<String, anyhow::Error>(format!("403, \"{}\"", refused.body.trim()))
    })();
    judged.said("a caller the agent does not list is refused", outcome);

    // The sessions of the judgements before, ended whether those passed or
    // not, so that a fault part-way does not show again as a refusal for
    // sessions.max in the next step.
    end_quietly(
        trace,
        &mut calls,
        &a,
        &base,
        &["kept-suspended", "kept-running", "after-1"],
    );
    let outcome = (|| {
        let (deleted, leads, deleted_at) = leader_change(
            cluster,
            trace,
            &mut calls,
            &a,
            &base,
            platform.at_once,
            "after-lead",
            "agent-remove-tenir",
        )?;
        let ran = drivers_before
            .iter()
            .find(|p| p.name == deleted)
            .and_then(|p| p.images.get(session_driver::NAME))
            .with_context(|| format!("the image {deleted} ran, read before Tenir left"))?
            .clone();
        let (ready, took) = back_ready(
            cluster,
            RUNS,
            &driver_selector(),
            &deleted,
            session_driver::REPLICAS as usize,
            deleted_at,
        )?;
        let new: Vec<&Pod> = ready
            .iter()
            .filter(|p| !drivers_before.iter().any(|b| b.name == p.name))
            .collect();
        ensure!(
            new.len() == 1,
            "the driver's ready pods after the delete of {deleted}: {ready:?}"
        );
        let runs = new[0]
            .images
            .get(session_driver::NAME)
            .cloned()
            .unwrap_or_default();
        ensure!(
            same_image(&runs, &ran),
            "the driver's new pod {} runs {runs}, not {ran}, the image of {deleted} it replaced",
            new[0].name
        );
        Ok::<String, anyhow::Error>(format!(
            "{leads} leads after the delete of {deleted} and answered within {} s; the Deployment's new pod {} on {} was seen ready {:.1} s after the delete, looked for once the session had answered and every 2 s after (at most {} s from the delete), running {runs}, the image {deleted} ran",
            LEADER_CHANGE_WITHIN.as_secs(),
            new[0].name,
            new[0].node,
            took.as_secs_f64(),
            BACK_WITHIN.as_secs()
        ))
    })();
    judged.said(
        "the other driver leads and serves, and the Deployment brings the pod back",
        outcome,
    );

    end_quietly(trace, &mut calls, &a, &base, &["after-lead"]);
    let outcome = door_replaced(cluster, trace, &mut calls, &a, &base, &doors_before);
    end_quietly(trace, &mut calls, &a, &base, &["after-door"]);
    judged.said(
        "callers are answered through the other door pod, and the new door pod serves",
        outcome,
    );

    judged.said(
        "what is left is the scenario's list of what Tenir made for agents, which the guide names and the uninstall's text names by kind",
        left_on_the_cluster(cluster, trace, &steps),
    );

    let outcome = (|| {
        ensure!(
            gone(&[
                "get",
                "namespace",
                "tenir-system",
                "--ignore-not-found",
                "-o",
                "name"
            ])?,
            "tenir-system is back"
        );
        let applications = record_applications(cluster)?;
        ensure!(
            applications.is_empty(),
            "Argo CD holds the record's applications {applications:?} again"
        );
        Ok::<String, anyhow::Error>(format!(
            "{:.0} s after Tenir left, tenir-system and the record's applications are still gone",
            left_at.elapsed().as_secs_f64()
        ))
    })();
    judged.said("nothing put Tenir back", outcome);

    let line = format!(
        "{} judgements after Tenir left passed, {} failed{}; the scenario took {:.0} s",
        judged.passed,
        judged.failed.len(),
        if judged.failed.is_empty() {
            String::new()
        } else {
            format!(": {}", judged.failed.join("; "))
        },
        began.elapsed().as_secs_f64()
    );
    trace.say(line.clone());
    notice("agent-remove-tenir", &line);
    ensure!(judged.failed.is_empty(), "{line}");
    Ok(())
}

/// Whether two containers ran the same image, by the digest in the image
/// ids their nodes gave: a node names an image the suite loaded by its id
/// (`sha256:…`, or, loaded before the load dropped its digest names, by the
/// day of its import, `docker.io/library/import-<date>@sha256:…`), and one
/// that a kubelet pulled by its repository.
fn same_image(a: &str, b: &str) -> bool {
    let digest = |id: &str| id.rsplit('@').next().unwrap_or(id).to_owned();
    !a.is_empty() && digest(a) == digest(b)
}

fn driver_selector() -> String {
    format!("{}={}", session_driver::POD_LABEL, session_driver::NAME)
}

fn door_selector() -> String {
    format!("app.kubernetes.io/name={}", door::DEPLOYMENT)
}

/// The record's applications that Argo CD still holds, of those the
/// uninstall deletes.
fn record_applications(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    Ok(cluster
        .kubectl(&[
            "-n",
            "argocd",
            "get",
            "applications.argoproj.io",
            "-o",
            "jsonpath={range .items[*]}{.metadata.name}{\"\\n\"}{end}",
        ])?
        .lines()
        .filter(|n| {
            matches!(
                *n,
                "tenir-system" | "tenir-apps" | "tenir-serving" | "tenir-models"
            )
        })
        .map(str::to_owned)
        .collect())
}

/// The repositories Tenir's image goes by in the suite: the release's that
/// the `tenir` pack pins, which the nodes hold this checkout's image under,
/// and the one the suite built it into (`TENIR_SUITE_IMAGE`), which no pod
/// is to name.
fn tenir_repositories(release: &str) -> Vec<String> {
    let mut repositories = vec![image_repository(release).to_owned()];
    if let Ok(built) = std::env::var("TENIR_SUITE_IMAGE") {
        let built = image_repository(&built).to_owned();
        if !repositories.contains(&built) {
            repositories.push(built);
        }
    }
    repositories
}

/// Each container of a pod that runs or waits to run an image of one of
/// `repositories`, as `<namespace>/<pod> <container>`, sorted.
fn tenir_pods(cluster: &Cluster, repositories: &[String]) -> anyhow::Result<Vec<String>> {
    let pods: Value =
        serde_json::from_str(&cluster.kubectl(&["get", "pods", "-A", "-o", "json"])?)?;
    let mut found = Vec::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        if !matches!(pod["status"]["phase"].as_str(), Some("Running" | "Pending")) {
            continue;
        }
        for container in ["initContainers", "containers"]
            .iter()
            .flat_map(|l| pod["spec"][*l].as_array().into_iter().flatten())
        {
            let repository = image_repository(container["image"].as_str().unwrap_or_default());
            if repositories.iter().any(|r| r == repository) {
                found.push(format!(
                    "{}/{} {}",
                    pod["metadata"]["namespace"].as_str().unwrap_or("?"),
                    pod["metadata"]["name"].as_str().unwrap_or("?"),
                    container["name"].as_str().unwrap_or("?")
                ));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// One door pod is deleted. caller-a's session `after-door` is read through
/// the door's Service until the Deployment's new pod is ready, each read
/// answered with its note; then through the new pod itself.
fn door_replaced(
    cluster: &Cluster,
    trace: &Trace,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    before: &[Pod],
) -> anyhow::Result<String> {
    let note = "a note read while a door pod is replaced";
    write_note(calls, a, base, "after-door", note)?;
    let old = before
        .iter()
        .filter(|p| p.ready && !p.deleting)
        .min_by(|x, y| x.name.cmp(&y.name))
        .context("no ready door pod before Tenir left")?
        .clone();
    let relay = old
        .images
        .get("key-relay")
        .cloned()
        .context("the door pod's key relay ran no image")?;
    cluster.kubectl(&["-n", DOOR, "delete", "pod", &old.name, "--wait=false"])?;
    let deleted = Instant::now();
    trace.say(format!(
        "DOOR: deleted the door pod {} on {}, whose key relay ran {relay}",
        old.name, old.node
    ));
    // A read first, then a look for the new pod: at least one read is made
    // while the pod is replaced.
    let mut reads = 0;
    let new = loop {
        read_note(
            calls,
            a,
            base,
            None,
            "after-door",
            "caller-a reads after-door while a door pod is replaced",
            note,
        )
        .with_context(|| {
            format!(
                "{:.1} s after the delete of the door pod {}",
                deleted.elapsed().as_secs_f64(),
                old.name
            )
        })?;
        reads += 1;
        let now = pods(cluster, DOOR, &door_selector())?;
        let fresh = now
            .iter()
            .find(|p| p.ready && !p.deleting && !before.iter().any(|b| b.name == p.name));
        if let Some(fresh) = fresh {
            break fresh.clone();
        }
        ensure!(
            deleted.elapsed() < BACK_WITHIN,
            "no new door pod is ready {} s after the delete of {}, so the door is left with one pod: {now:?}\n{}",
            BACK_WITHIN.as_secs(),
            old.name,
            pods_said(cluster, DOOR)
        );
        std::thread::sleep(DOOR_READ_EVERY);
    };
    ensure!(
        reads >= 1,
        "no read was made while the door pod {} was replaced",
        old.name
    );
    let ready_after = deleted.elapsed();
    let runs = new.images.get("key-relay").cloned().unwrap_or_default();
    ensure!(
        same_image(&runs, &relay),
        "the new door pod {}'s key relay runs {runs}, not {relay}, the image of the pod it replaced",
        new.name
    );
    // The new pod is ready while Envoy serves, which may be before its key
    // relay's first fetch of the API server's keys has reached Envoy: a
    // read it refuses 401 then is tried again, every 3 s, for one of the
    // relay's fetch periods and half a minute.
    let keys_within = Duration::from_secs(u64::from(door::KEY_RELAY_EVERY_SECONDS) + 30);
    let started = Instant::now();
    let mut refused = 0;
    let through_new = loop {
        let (answer, _) = patiently_at(
            calls,
            Some(&new.ip),
            "after-door",
            "caller-a reads after-door through the new door pod",
            a,
            "GET",
            &format!("{base}/notes"),
            None,
        )?;
        if answer.status == 401 && started.elapsed() < keys_within {
            refused += 1;
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }
        break answer;
    };
    let took = started.elapsed();
    ensure!(
        through_new.status == 200,
        "the read through the new door pod {} at {}: {} {} after {:.1} s, {refused} reads refused 401 before it (tried again on 401 for {} s at most)",
        new.name,
        new.ip,
        through_new.status,
        through_new.body,
        took.as_secs_f64(),
        keys_within.as_secs()
    );
    ensure!(
        notes_of(&through_new.body)? == [note],
        "the read through the new door pod read {:?}, not its note",
        through_new.body
    );
    Ok(format!(
        "after the delete of {}, {reads} {} through the Service, every {} s, each answered with the note, until the new pod {} on {} was ready {:.0} s after the delete (at most {} s); its key relay runs {runs}, the image of the pod it replaced; a read sent to the new pod at {} answered with the note {:.1} s after the first try, {refused} tries refused 401 before it (tried again on 401 for {} s at most): its key relay fetched the API server's keys, which verified caller-a's token, and its certificates were issued, with Tenir gone",
        old.name,
        if reads == 1 { "read" } else { "reads" },
        DOOR_READ_EVERY.as_secs(),
        new.name,
        new.node,
        ready_after.as_secs_f64(),
        BACK_WITHIN.as_secs(),
        new.ip,
        took.as_secs_f64(),
        keys_within.as_secs()
    ))
}

/// The kinds listed in the door's namespace and a team's runs namespace.
const KINDS: &str = "deployments,services,serviceaccounts,roles,rolebindings,networkpolicies,poddisruptionbudgets,resourcequotas,leases,configmaps,cronjobs";

/// Each object of [`KINDS`] in `namespace`, as `<Kind>/<name>`, with whether
/// it carries the label of an agent's file.
fn objects(cluster: &Cluster, namespace: &str) -> anyhow::Result<Vec<(String, bool)>> {
    let list: Value =
        serde_json::from_str(&cluster.kubectl(&["-n", namespace, "get", KINDS, "-o", "json"])?)?;
    Ok(list["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            (
                format!(
                    "{}/{}",
                    o["kind"].as_str().unwrap_or("?"),
                    o["metadata"]["name"].as_str().unwrap_or("?")
                ),
                !o["metadata"]["labels"]["tenir.dev/agent"].is_null(),
            )
        })
        .collect())
}

/// The Secrets of `namespace`, by name and type alone: no value is read.
fn secrets(cluster: &Cluster, namespace: &str) -> anyhow::Result<Vec<(String, String)>> {
    Ok(cluster
        .kubectl(&[
            "-n",
            namespace,
            "get",
            "secrets",
            "-o",
            "jsonpath={range .items[*]}{.metadata.name} {.type}{\"\\n\"}{end}",
        ])?
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(n, t)| (n.to_owned(), t.to_owned()))
        .collect())
}

/// What is left of the door and the driver, against the scenario's own
/// list of what Tenir makes for agents, by the product's names (the
/// renderer's constants), which the guide's list of what stays and its
/// removal by hand name one by one: each object of the list is there, and
/// nothing else of [`KINDS`] is, but the namespace's own `default` account
/// and root CA, a copy of the pull Secret ops made, and a task's schedule.
/// The guide is not read here; the uninstall's text is, for the kinds of
/// object it says stay.
fn left_on_the_cluster(
    cluster: &Cluster,
    trace: &Trace,
    uninstall: &str,
) -> anyhow::Result<String> {
    use session_driver::{LEASE_NAME, NAME, QUOTA, TRIAL_ROLE, trial_guard, workers_reader};
    let team = tenir_record::Name::new(TEAM).map_err(|e| anyhow::anyhow!("{e}"))?;
    trace.say(
        "LEFT: comparing the cluster with the scenario's own list of what Tenir made for agents, by the renderer's names, which the guide's removal by hand names one by one; the guide itself is not read",
    );
    // The text's lines, joined, as a reader reads them.
    let text = uninstall.replace("\n#   ", " ");
    for said in [
        "the door, in tenir-door",
        "in tenir-runs-<team>, the team's session driver",
        "the keeper's right to try agents there (tenir-keeper-trial)",
        "the driver's reader in the worker pool's namespace",
        "cluster-wide, the guard on that right",
    ] {
        ensure!(
            text.contains(said),
            "the uninstall's text does not say {said:?} stays"
        );
    }
    let mut report = String::new();
    let mut missing = Vec::new();
    let mut unnamed = Vec::new();
    let mut check =
        |place: &str, found: &[String], expected: &[String], allowed: &dyn Fn(&str) -> bool| {
            report.push_str(&format!("{place}:\n"));
            for object in found {
                let known = expected.contains(object) || allowed(object);
                report.push_str(&format!(
                    "  {object}{}\n",
                    if known { "" } else { "  NOT NAMED" }
                ));
                if !known {
                    unnamed.push(format!("{place}: {object}"));
                }
            }
            for object in expected {
                if !found.contains(object) {
                    report.push_str(&format!("  {object}  MISSING\n"));
                    missing.push(format!("{place}: {object}"));
                }
            }
        };
    let names = |objects: &[(String, bool)]| -> Vec<String> {
        objects.iter().map(|(o, _)| o.clone()).collect()
    };
    let ignored = |o: &str| matches!(o, "ServiceAccount/default" | "ConfigMap/kube-root-ca.crt");

    // The door's namespace.
    let in_door = objects(cluster, DOOR)?;
    let door_expected: Vec<String> = [
        format!("Deployment/{}", door::DEPLOYMENT),
        format!("Service/{}", door::SERVICE),
        format!("Service/{}", door::STATUS_SERVICE),
        format!("ServiceAccount/{}", door::ACCOUNT),
        format!("NetworkPolicy/{}", door::DEPLOYMENT),
        format!("PodDisruptionBudget/{}", door::DEPLOYMENT),
        "ConfigMap/door-config".to_owned(),
    ]
    .into();
    check(DOOR, &names(&in_door), &door_expected, &ignored);

    // The team's runs namespace: the driver, its accounts, its lease, the
    // agents' files, the keeper's trial right and the quota.
    let in_runs = objects(cluster, RUNS)?;
    let files: BTreeSet<String> = in_runs
        .iter()
        .filter(|(o, agent)| *agent && o.starts_with("ConfigMap/"))
        .map(|(o, _)| o.clone())
        .collect();
    ensure!(
        files.contains(&format!("ConfigMap/{AGENT}")),
        "notes' file is not among the agents' files left in {RUNS}: {files:?}"
    );
    let mut runs_expected: Vec<String> = [
        "Deployment",
        "Service",
        "ServiceAccount",
        "Role",
        "RoleBinding",
        "NetworkPolicy",
        "PodDisruptionBudget",
    ]
    .iter()
    .map(|k| format!("{k}/{NAME}"))
    .collect();
    runs_expected.extend([
        format!("Lease/{LEASE_NAME}"),
        format!("ServiceAccount/{SCENARIO_ACCOUNT}"),
        format!("ServiceAccount/{TRIAL_ACCOUNT}"),
        format!("Role/{TRIAL_ROLE}"),
        format!("RoleBinding/{TRIAL_ROLE}"),
        format!("ResourceQuota/{QUOTA}"),
    ]);
    runs_expected.extend(files.iter().cloned());
    // A task's schedule stays too, as the uninstall's text says.
    let runs_allowed = |o: &str| ignored(o) || o.starts_with("CronJob/");
    check(RUNS, &names(&in_runs), &runs_expected, &runs_allowed);

    // The driver's reader in the workers' namespace, and the guard on the
    // keeper's trial right, cluster-wide: both labelled with the team.
    let by_team = format!("tenir.dev/team={TEAM}");
    let list = |args: &[&str]| -> anyhow::Result<Vec<String>> {
        Ok(cluster.kubectl(args)?.lines().map(str::to_owned).collect())
    };
    let jsonpath = "jsonpath={range .items[*]}{.kind}/{.metadata.name}{\"\\n\"}{end}";
    let in_workers = list(&[
        "-n",
        WORKERS,
        "get",
        "roles,rolebindings",
        "-l",
        &by_team,
        "-o",
        jsonpath,
    ])?;
    let reader = workers_reader(&team);
    check(
        WORKERS,
        &in_workers,
        &[format!("Role/{reader}"), format!("RoleBinding/{reader}")],
        &|_: &str| false,
    );
    let guards = list(&[
        "get",
        "validatingadmissionpolicies,validatingadmissionpolicybindings",
        "-l",
        &by_team,
        "-o",
        jsonpath,
    ])?;
    let guard = trial_guard(&team);
    check(
        "the cluster",
        &guards,
        &[
            format!("ValidatingAdmissionPolicy/{guard}"),
            format!("ValidatingAdmissionPolicyBinding/{guard}"),
        ],
        &|_: &str| false,
    );

    // Secrets, by name and type: a copy of the pull Secret ops made is
    // named in the guide; any other is not.
    let mut copies = Vec::new();
    for namespace in [DOOR, RUNS] {
        for (name, kind) in secrets(cluster, namespace)? {
            let known = kind == "kubernetes.io/dockerconfigjson";
            report.push_str(&format!(
                "{namespace}: Secret/{name} ({kind}){}\n",
                if known { "" } else { "  NOT NAMED" }
            ));
            if known {
                copies.push(format!("{namespace}/{name}"));
            } else {
                unnamed.push(format!("{namespace}: Secret/{name} ({kind})"));
            }
        }
    }
    let namespaces = list(&[
        "get",
        "namespace",
        DOOR,
        RUNS,
        "-o",
        "jsonpath={range .items[*]}{.metadata.name}{\"\\n\"}{end}",
    ])?;
    ensure!(
        namespaces.len() == 2,
        "the namespaces {DOOR} and {RUNS} are not both there: {namespaces:?}"
    );
    trace.write("left-after-tenir.txt", &report);
    ensure!(
        missing.is_empty() && unnamed.is_empty(),
        "what is left differs from the scenario's list of what Tenir made for agents, which the guide's removal by hand names: missing {missing:?}; left and not in the list {unnamed:?}\n{report}"
    );
    Ok(format!(
        "the namespaces {DOOR} and {RUNS}; in {DOOR}: {door_expected:?}; in {RUNS}: {runs_expected:?}; in {WORKERS}: the driver's reader {reader}; cluster-wide: the guard {guard}, policy and binding; copies of the pull Secret: {copies:?}; nothing else of {KINDS}. This is the scenario's own list of what Tenir made for agents, by the renderer's names, against the cluster; the guide's removal by hand names each of them, and the uninstall's text names each kind (the door, the driver with its lease and accounts, the agents' files, the keeper's trial right, the driver's reader and the guard), the runs namespace's quota aside"
    ))
}

#[cfg(test)]
mod tests {
    use super::same_image;

    #[test]
    fn the_same_image_is_known_by_its_digest_on_either_node() {
        let loaded = "docker.io/library/import-2026-12-16@sha256:10f90168c5fe90d63fd6f7042a4cf2b012062db5baa7cef7720fdf98799ae7fa";
        let next_day = "docker.io/library/import-2026-12-17@sha256:10f90168c5fe90d63fd6f7042a4cf2b012062db5baa7cef7720fdf98799ae7fa";
        let pulled = "ghcr.io/tenir-dev/tenir@sha256:0000000000000000000000000000000000000000000000000000000000000000";
        assert!(same_image(loaded, loaded));
        assert!(same_image(loaded, next_day));
        assert!(!same_image(loaded, pulled));
        assert!(!same_image("", ""), "a container that ran nothing yet");
    }
}
