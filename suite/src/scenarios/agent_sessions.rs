// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A session's life on a real Agent Substrate, when nothing goes wrong:
//! idle suspends, a resume with the kept files, the cap
//! on sessions, an end at the caller's request, and expiry. It runs on the
//! platform agent-first leaves, in the same job, after it: the notes sample,
//! placed with short settings (`suspendAfter` 45 s, `sessions.max` 3,
//! `atOnce` 2, in `fixtures/records/agent-first`, and `expireAfter` 2 m, which
//! agent-first's last change places), its team's
//! session driver, and two callers it lists: caller-a and a second one
//! (stranger, once agent-first has changed notes' callers). Run alone on a
//! cluster without that platform, it says so and fails.
//!
//! What it shows, from the callers' pods through the door, and from Agent
//! Substrate's own list:
//!
//! 0. It starts from no session of notes. agent-first leaves sessions,
//!    which count towards `sessions.max`: each caller the agent lists ends
//!    its session of agent-first's name (`DELETE …/_tenir/session`, 204 or
//!    404), and the scenario waits, `expireAfter` and a minute at most,
//!    until none is left, for a session of a caller the agent no longer
//!    lists expires. So no step rests on how long agent-first took.
//! 1. A note written in a session is read back after the driver suspended
//!    the session for being idle: the actor reads `SUSPENDED` within
//!    `suspendAfter` and a margin of the write, and the next request,
//!    which the router resumes, reads the note. The suspend must move the
//!    actor's `update_time`, which is printed before and after. The resume
//!    is timed (the whole call, with its tries on `503 still resuming`),
//!    printed, compared with the agent's `resumeWithin`, and the verdict
//!    put on the job as a notice; a resume over it is said, and does not
//!    fail the scenario: Tenir does not yet act on `resumeWithin`, and
//!    kind's runner does not judge the promise.
//! 2. New sessions are opened until the driver refuses one: 429, with its
//!    reason, while Agent Substrate holds exactly `sessions.max` serving
//!    sessions of notes, and no more than `atOnce` of them run.
//! 3. Room under `atOnce`: with `atOnce` 2 and three
//!    sessions, the second caller's second session made room by suspending life-1,
//!    the quietest; life-1's next read makes room again, by suspending the
//!    quietest of the second caller's, and reads its note back. Each suspend counts
//!    as room only while less than `suspendAfter` has passed since the
//!    suspended session's last request: no idle suspend could have made it.
//! 4. `DELETE …/_tenir/session` ends the caller's session: 204, and the
//!    actor is gone from Agent Substrate; the same name then opens a new,
//!    empty session, an actor of another uid with no note.
//! 5. That new session, left alone, reads `SUSPENDED` and is then deleted
//!    once it has had no request for `expireAfter`: it is gone from Agent
//!    Substrate between 5 s before and 30 s after `expireAfter` from the
//!    answer to its last request, by the scenario's clock.
//! 6. A scenario's suspend: a pod running as the team's scenario account in
//!    its runs namespace, as a scenario's Job does, opens a candidate
//!    session of notes, keeps a note, and sends `POST
//!    …/_candidate/<version>/_tenir/suspend`: 204, Agent Substrate reads
//!    the actor `SUSPENDED` at once after it, and the driver's `Saved`
//!    Event says, in the product's words, that it saved that actor to
//!    storage synchronously for a scenario; the next read resumes the
//!    session and gives the note back. Caller-a's suspend call on the
//!    serving route is refused, 501, in the driver's words that say who may
//!    send it. The candidate session is ended, and the pod deleted, with a
//!    bounded wait, before the next step: on a failure too.
//! 7. A change of the leading session driver: the second caller ends its
//!    sessions, caller-a writes a note in a new session, and the pod that holds
//!    the driver's lease is deleted. Caller-a reads that session until the
//!    lease names another pod, and the session's answer is the first 200 after
//!    that: a 200 before it may still come from the stopping leader, which
//!    serves until it is signalled. Every other answer is a "try later" in
//!    full, the door's own when no replica serves (503, `Retry-After: 2`,
//!    `tenir-door-refusal: no-driver` and its sentence with the request's id)
//!    or the driver's when a question reaches a replica that does not lead
//!    (503, its `Retry-After`, none of the door's header, one of its
//!    sentences), never a bare 503 and never a 404; each read waits the
//!    `Retry-After` it was given. The session answers with its note within 30 s
//!    of the delete, whatever came before: a replica that stops hands the lease
//!    back and the other takes it at its next look, a second or two, and the
//!    door uses it within 2 s of its first `SERVING`; a leader that crashed
//!    would leave up to 15 s. The step prints how many answers of each kind
//!    came, how long it took, and the lease's holder before and after. It is
//!    the first change of the leading driver on a real Agent Substrate.
//!
//! What it adds to the job: about 4 minutes, mostly waiting: up to
//! `suspendAfter` and a margin for the idle suspend, and `expireAfter` for
//! the expiry; up to `expireAfter` more when a session of agent-first's
//! cannot be ended by its caller; the start of the scenario account's pod
//! and a few seconds for its suspend; a few seconds for the change of
//! leader, 30 s at most.
//!
//! A call that the driver answers 503 with `Retry-After` (a place being
//! made, a suspend under way) is tried again after the wait it asks, five
//! times at most, as a caller is to.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_record::agent::{AgentFile, SessionSettings};
use tenir_substrate::control::{ActorExt, ate};

use super::{AGENT, CALLERS, Caller, Calls, LEASE, RUNS, SESSION, TEAM, Trace, notes_of};
use crate::cluster::Cluster;
use crate::substrate::Api;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::under(cluster, "agent-sessions")?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    let clean = trace.check_secrets();
    outcome?;
    clean
}

/// One serving session of notes, as Agent Substrate lists it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Session {
    pub(super) name: String,
    pub(super) uid: String,
    pub(super) state: ate::ActorState,
    /// Its `update_time`, when it has one.
    pub(super) updated: Option<jiff::Timestamp>,
}

impl Session {
    fn of(a: &ate::Actor) -> Self {
        Self {
            name: a.name().to_owned(),
            uid: a.uid().to_owned(),
            state: a.state(),
            updated: a
                .metadata
                .as_ref()
                .and_then(|m| m.update_time.as_ref())
                .and_then(|t| jiff::Timestamp::new(t.seconds, t.nanos).ok()),
        }
    }
}

/// [`Calls::make_in`] with the caller's token, tried again while the driver
/// answers 503 with `Retry-After`, after the wait it asks (5 s at most),
/// five tries at most: the last answer, and the time of every try.
pub(super) fn patiently(
    calls: &mut Calls<'_>,
    session: &str,
    what: &str,
    caller: &Caller<'_>,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> anyhow::Result<(super::Answer, f64)> {
    patiently_at(calls, None, session, what, caller, method, path, body)
}

/// [`patiently`], to the door's pod at `pod_ip` when one is given
/// ([`super::Caller::call_at`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn patiently_at(
    calls: &mut Calls<'_>,
    pod_ip: Option<&str>,
    session: &str,
    what: &str,
    caller: &Caller<'_>,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> anyhow::Result<(super::Answer, f64)> {
    let started = Instant::now();
    let mut tries = 0;
    loop {
        tries += 1;
        let (answer, _) = calls.make_at(pod_ip, session, what, caller, method, path, body, true)?;
        let wait = (answer.status == 503)
            .then(|| retry_after(&answer.headers))
            .flatten();
        match wait {
            Some(wait) if tries < 5 => {
                std::thread::sleep(Duration::from_secs(wait.min(5)));
            }
            _ => return Ok((answer, started.elapsed().as_secs_f64())),
        }
    }
}

/// The seconds an answer's `Retry-After` asks for.
pub(super) fn retry_after(headers: &str) -> Option<u64> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("retry-after")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

/// A line for the job's page, where a reader sees it without opening the
/// traces: a notice, when the suite runs in GitHub Actions.
pub(super) fn notice(title: &str, line: &str) {
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        println!("::notice title={title}::{}", line.replace('\n', " "));
    }
}

/// An `update_time`, as the trace says it.
fn said(t: Option<jiff::Timestamp>) -> String {
    t.map_or_else(|| "none".to_owned(), |t| t.to_string())
}

/// The serving sessions of notes, as Agent Substrate lists them, kept in
/// the trace as `substrate/<when>.txt`.
pub(super) async fn sessions(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    when: &str,
) -> anyhow::Result<Vec<Session>> {
    let control = api.control(cluster).await?;
    let listed = control.list_actors(TEAM).await?;
    let mut found: Vec<Session> = listed
        .iter()
        .filter(|a| serving_of_notes(a.name()))
        .filter(|a| a.state() != ate::ActorState::Deleting)
        .map(Session::of)
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    trace.write(
        &format!(
            "substrate/{}.txt",
            when.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ),
        &format!("{when}: {} actors in {TEAM}\n{listed:#?}\n", listed.len()),
    );
    Ok(found)
}

/// Whether the actor `name` is a serving session of notes, not a candidate
/// one.
pub(super) fn serving_of_notes(name: &str) -> bool {
    name.starts_with(&format!("{AGENT}--")) && !name.starts_with(&format!("{AGENT}--p"))
}

/// Polls Agent Substrate every 2 s until `done` holds of notes' serving
/// sessions, for at most `within`: the time it took, or an error that says
/// what was last seen.
pub(super) async fn wait_for(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    what: &str,
    within: Duration,
    done: impl Fn(&[Session]) -> bool,
) -> anyhow::Result<Duration> {
    let started = Instant::now();
    loop {
        let control = api.control(cluster).await?;
        let listed = control.list_actors(TEAM).await?;
        let now: Vec<Session> = listed
            .iter()
            .filter(|a| a.state() != ate::ActorState::Deleting)
            .map(Session::of)
            .collect();
        if done(&now) {
            let took = started.elapsed();
            sessions(cluster, api, trace, &format!("when {what}")).await?;
            return Ok(took);
        }
        if started.elapsed() > within {
            sessions(cluster, api, trace, &format!("not {what}")).await?;
            anyhow::bail!(
                "{what}: not within {} s; Agent Substrate holds {now:?}",
                within.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let began = Instant::now();
    // The platform agent-first left: the agent's file and the callers.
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
        .context("agent-sessions runs on the platform agent-first leaves: run agent-first first, in the same run")?;
    let file = AgentFile::read(&text).map_err(|e| anyhow::anyhow!("the agent's file: {e:?}"))?;
    let settings = &file.settings;
    let suspend_after = Duration::from_secs(settings.suspend_after.seconds());
    let expire_after = Duration::from_secs(settings.sessions.expire_after.seconds());
    let resume_within = Duration::from_secs(settings.resume_within.seconds());
    let max = usize::try_from(settings.sessions.max)?;
    trace.say(format!(
        "notes, as its file says: suspendAfter {} s, resumeWithin {} s, answerWithin {} s, sessions.max {max}, expireAfter {} s, atOnce {}, saveEvery {:?}",
        suspend_after.as_secs(),
        resume_within.as_secs(),
        settings.answer_within.seconds(),
        expire_after.as_secs(),
        settings.at_once,
        settings.save_every.as_ref().map(|d| d.seconds()),
    ));
    let at_once = usize::try_from(settings.at_once)?;
    ensure!(
        suspend_after <= Duration::from_secs(120)
            && expire_after <= Duration::from_secs(300)
            && at_once < max,
        "agent-sessions needs notes' short settings (suspendAfter at most 2 m, expireAfter at most 5 m, atOnce under sessions.max), as fixtures/records/agent-first and agent-first's last change give them"
    );
    // The pods the agent lists as callers now: agent-first ends with a
    // change of them, which drops caller-b and lists stranger.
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
    let second = *listed
        .iter()
        .find(|pod| **pod != "caller-a")
        .with_context(|| {
            format!("agent-sessions needs caller-a and a second pod caller of {CALLERS} listed by notes, which lists {listed:?}")
        })?;
    ensure!(
        listed.contains(&"caller-a"),
        "agent-sessions needs caller-a listed by notes, which lists {listed:?}"
    );
    cluster
        .kubectl(&["-n", CALLERS, "get", "pod", "caller-a", second])
        .context(
            "agent-sessions runs on the platform agent-first leaves: its callers are not there",
        )?;
    trace.say(format!(
        "notes lists the pod callers {listed:?}: caller-a and {second} make this scenario's calls"
    ));
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let b = Caller {
        cluster,
        namespace: CALLERS,
        pod: second,
    };
    let api = Api::default();
    let mut calls = Calls { trace, n: 0 };
    let base = format!("/{TEAM}/{AGENT}");

    // 0. No session of notes left from agent-first: they count towards
    // sessions.max, and step 2 would find no room under atOnce.
    let left = sessions(cluster, &api, trace, "left by agent-first").await?;
    trace.say(format!(
        "notes' serving sessions left by agent-first: {:?}",
        left.iter()
            .map(|s| (&s.name, s.state.as_str_name()))
            .collect::<Vec<_>>()
    ));
    if !left.is_empty() {
        for pod in &listed {
            let caller = Caller {
                cluster,
                namespace: CALLERS,
                pod,
            };
            let (ended, _) = patiently(
                &mut calls,
                SESSION,
                &format!("{pod} ends its session {SESSION}, left by agent-first"),
                &caller,
                "DELETE",
                &format!("{base}/_tenir/session"),
                None,
            )?;
            ensure!(
                matches!(ended.status, 204 | 404),
                "{pod}'s end of its session {SESSION}: {} {}",
                ended.status,
                ended.body
            );
            trace.say(format!(
                "START: {pod}'s DELETE of its session {SESSION} answered {}",
                ended.status
            ));
        }
        let waited = wait_for(
            cluster,
            &api,
            trace,
            "no session of notes is left",
            expire_after + Duration::from_secs(60),
            |now| !now.iter().any(|s| serving_of_notes(&s.name)),
        )
        .await?;
        trace.say(format!(
            "START: no session of notes is left after {:.0} s, its listed callers {listed:?} having ended theirs",
            waited.as_secs_f64()
        ));
    }
    let before = sessions(cluster, &api, trace, "before agent-sessions").await?;
    ensure!(
        before.is_empty(),
        "agent-sessions starts from no session of notes, and Agent Substrate holds {before:?}"
    );

    // 1. A note survives an idle suspend and the resume after it.
    let note = "a note kept across an idle suspend";
    let (wrote, _) = patiently(
        &mut calls,
        "life-1",
        "caller-a writes a note in session life-1",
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
    let after = sessions(cluster, &api, trace, "after the write in life-1").await?;
    let new: Vec<&Session> = after
        .iter()
        .filter(|s| !before.iter().any(|b| b.name == s.name))
        .collect();
    ensure!(
        new.len() == 1,
        "the write in life-1 made {} new sessions: {new:?}",
        new.len()
    );
    let life = new[0].clone();
    trace.say(format!(
        "session life-1 of caller-a is the actor {}",
        life.name
    ));
    // The driver's sweep runs every second; a margin for the runner.
    let margin = Duration::from_secs(45);
    let waited = wait_for(
        cluster,
        &api,
        trace,
        "life-1 is suspended",
        suspend_after + margin,
        |now| {
            now.iter()
                .any(|s| s.name == life.name && s.state == ate::ActorState::Suspended)
        },
    )
    .await?;
    trace.say(format!(
        "life-1 read SUSPENDED {:.1} s after its write's answer, found after {:.1} s of looking (suspendAfter {} s; the driver's sweep runs every second, the list here every 2 s)",
        written.elapsed().as_secs_f64(),
        waited.as_secs_f64(),
        suspend_after.as_secs()
    ));
    ensure!(
        written.elapsed() + Duration::from_secs(2) >= suspend_after,
        "life-1 was suspended {:.1} s after its last request, before suspendAfter",
        written.elapsed().as_secs_f64()
    );
    // The driver's expiry, after a restart or a change of leader, reads how
    // long a session has been quiet from its update_time: a suspend must
    // move it. Until a run shows it does, the driver counts no session
    // quiet for longer than its own term (the floor in the door's server).
    let suspended = sessions(cluster, &api, trace, "after life-1's idle suspend").await?;
    let now_life = suspended
        .iter()
        .find(|s| s.uid == life.uid)
        .context("life-1 is gone after its idle suspend")?;
    trace.say(format!(
        "UPDATE TIME: life-1's update_time read {} while it ran after the write, and {} after its idle suspend",
        said(life.updated),
        said(now_life.updated)
    ));
    ensure!(
        matches!((life.updated, now_life.updated), (Some(was), Some(is)) if is > was),
        "the idle suspend did not move life-1's update_time ({} before, {} after): the driver's expiry cannot count a session's quiet time from it",
        said(life.updated),
        said(now_life.updated)
    );
    let (read, resume) = patiently(
        &mut calls,
        "life-1",
        "caller-a reads its note after the idle suspend",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        read.status == 200,
        "caller-a's read after the suspend: {} {}",
        read.status,
        read.body
    );
    ensure!(
        notes_of(&read.body)? == [note],
        "after the idle suspend, life-1 read {:?}",
        read.body
    );
    let read_at = Instant::now();
    // The whole call, every try included, is what resumeWithin promises.
    let verdict = format!(
        "life-1 answered with its note {resume:.3} s after the read was sent, every try and kubectl exec included (curl's own time of the last try {:.3} s); the agent's resumeWithin is {} s: {}. Said, not failed: Tenir does not act on resumeWithin yet, and kind's runner does not judge the promise",
        read.seconds,
        resume_within.as_secs(),
        if Duration::from_secs_f64(resume) <= resume_within {
            "within it"
        } else {
            "OVER it"
        }
    );
    trace.say(format!("RESUME: {verdict}"));
    notice("agent-sessions resume", &verdict);

    // 2. sessions.max.
    // The first of the second caller's sessions opens now: none of them can be idle
    // for suspendAfter before this has.
    let max_began = Instant::now();
    let mut refused = None;
    for n in 1..=max + 1 {
        let session = format!("max-{n}");
        let (got, _) = patiently(
            &mut calls,
            &session,
            &format!("{second} opens session {session}"),
            &b,
            "GET",
            &format!("{base}/notes"),
            None,
        )?;
        match got.status {
            200 => continue,
            429 => {
                refused = Some((session, got));
                break;
            }
            other => anyhow::bail!("{second}'s session {session}: {other} {}", got.body),
        }
    }
    let (session, got) = refused.with_context(|| {
        format!(
            "{} new sessions and none refused, with sessions.max {max}",
            max + 1
        )
    })?;
    let at_refusal = sessions(cluster, &api, trace, "at the refusal for sessions.max").await?;
    // The list was read before this: no more than this had passed since
    // life-1's read when it was.
    let life_quiet = read_at.elapsed();
    ensure!(
        got.body.contains(&format!("has {max} sessions")),
        "the 429 does not give its reason: {}",
        got.body
    );
    ensure!(
        at_refusal.len() == max,
        "at the refusal Agent Substrate holds {} serving sessions of notes, not sessions.max {max}: {at_refusal:?}",
        at_refusal.len()
    );
    trace.say(format!(
        "MAX: {second}'s session {session} was refused 429 ({}), with {max} serving sessions in Agent Substrate",
        got.body.trim()
    ));
    let running = at_refusal
        .iter()
        .filter(|s| s.state == ate::ActorState::Running)
        .count();
    trace.say(format!(
        "atOnce {}: {running} of the {max} sessions read RUNNING at the refusal",
        settings.at_once
    ));
    ensure!(
        running <= at_once,
        "{running} sessions run, over atOnce {at_once}"
    );

    // 3. Room under atOnce: the second caller's sessions made room by suspending
    // life-1, the quietest; its read now makes room by suspending one of
    // theirs.
    let was = at_refusal
        .iter()
        .find(|s| s.uid == life.uid)
        .context("life-1 is gone before the room step")?;
    let running_before: Vec<&Session> = at_refusal
        .iter()
        .filter(|s| s.state == ate::ActorState::Running)
        .collect();
    // A suspend counts as room only if no idle suspend could have made it.
    ensure!(
        life_quiet < suspend_after,
        "the room step came {:.0} s after life-1's read, not under suspendAfter {} s: its suspend may be an idle one, and shows no room",
        life_quiet.as_secs_f64(),
        suspend_after.as_secs()
    );
    ensure!(
        was.state == ate::ActorState::Suspended && running_before.len() == at_once,
        "{second}'s sessions should have made room by suspending life-1, the quietest, within seconds of its read and well before suspendAfter: life-1 reads {}, and {} of atOnce {at_once} sessions run: {at_refusal:?}",
        was.state.as_str_name(),
        running_before.len()
    );
    trace.say(format!(
        "ROOM: with atOnce {at_once}, {second}'s sessions made room by suspending life-1 ({}), at most {:.0} s after its read, under suspendAfter {} s: no idle suspend",
        life.name,
        life_quiet.as_secs_f64(),
        suspend_after.as_secs()
    ));
    let (again_read, _) = patiently(
        &mut calls,
        "life-1",
        "caller-a reads its note again, which makes room",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        again_read.status == 200 && notes_of(&again_read.body)? == [note],
        "caller-a's read of life-1 that makes room: {} {}",
        again_read.status,
        again_read.body
    );
    let after_room = sessions(cluster, &api, trace, "after life-1 made room").await?;
    // No session of the second caller's had been quiet longer than this when the
    // list was read.
    let b_quiet = max_began.elapsed();
    ensure!(
        b_quiet < suspend_after,
        "life-1's read made room {:.0} s after {second}'s first session opened, not under suspendAfter {} s: a suspend of one of them may be an idle one, and shows no room",
        b_quiet.as_secs_f64(),
        suspend_after.as_secs()
    );
    let state_of = |uid: &str| after_room.iter().find(|s| s.uid == uid).map(|s| s.state);
    let made_room: Vec<&&Session> = running_before
        .iter()
        .filter(|s| state_of(&s.uid) == Some(ate::ActorState::Suspended))
        .collect();
    let running_after = after_room
        .iter()
        .filter(|s| s.state == ate::ActorState::Running)
        .count();
    ensure!(
        state_of(&life.uid) == Some(ate::ActorState::Running)
            && made_room.len() == 1
            && running_after <= at_once,
        "life-1's read should have suspended one of {:?} to make room, and life-1 run: {after_room:?}",
        running_before.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    trace.say(format!(
        "ROOM: life-1's read made room by suspending {}, at most {:.0} s after {second}'s first session opened, under suspendAfter {} s: no idle suspend; it read its note back; {running_after} of atOnce {at_once} sessions run",
        made_room[0].name,
        b_quiet.as_secs_f64(),
        suspend_after.as_secs()
    ));

    // 4. The caller ends its session; the name opens a new, empty one.
    let (ended, _) = patiently(
        &mut calls,
        "life-1",
        "caller-a ends session life-1",
        &a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    )?;
    ensure!(
        ended.status == 204,
        "caller-a's end of life-1: {} {}",
        ended.status,
        ended.body
    );
    wait_for(
        cluster,
        &api,
        trace,
        "life-1 is gone after its end",
        Duration::from_secs(30),
        |now| !now.iter().any(|s| s.uid == life.uid),
    )
    .await?;
    trace.say(format!(
        "END: DELETE {base}/_tenir/session answered 204, and the actor {} of uid {} is gone",
        life.name, life.uid
    ));
    let (fresh, _) = patiently(
        &mut calls,
        "life-1",
        "caller-a reads session life-1 again, after its end",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    // The new life-1's last request: its expiry counts from here.
    let last_request = Instant::now();
    ensure!(
        fresh.status == 200,
        "caller-a's read after the end: {} {}",
        fresh.status,
        fresh.body
    );
    ensure!(
        notes_of(&fresh.body)?.is_empty(),
        "the ended session's name opened a session with notes: {}",
        fresh.body
    );
    let reopened = sessions(cluster, &api, trace, "after life-1 was opened again").await?;
    let again = reopened
        .iter()
        .find(|s| s.name == life.name)
        .context("life-1's name opened no actor")?
        .clone();
    ensure!(
        again.uid != life.uid,
        "life-1's name reached the ended actor again"
    );
    trace.say(format!(
        "END: the same name opened a new, empty session: {} of uid {}",
        again.name, again.uid
    ));

    // 5. Expiry: idle is no request, so the new life-1
    // goes about expireAfter after its last request, suspended first.
    let early = Duration::from_secs(5);
    let late = Duration::from_secs(30);
    let suspended_at = std::cell::Cell::new(None::<Duration>);
    wait_for(
        cluster,
        &api,
        trace,
        "the new life-1 has expired",
        (expire_after + late).saturating_sub(last_request.elapsed()),
        |now| {
            if suspended_at.get().is_none()
                && now
                    .iter()
                    .any(|s| s.uid == again.uid && s.state == ate::ActorState::Suspended)
            {
                suspended_at.set(Some(last_request.elapsed()));
            }
            !now.iter().any(|s| s.uid == again.uid)
        },
    )
    .await?;
    let gone = last_request.elapsed();
    let suspended_at = suspended_at
        .get()
        .context("the new life-1 went without reading SUSPENDED in Agent Substrate first")?;
    trace.say(format!(
        "EXPIRY: the new life-1, left alone, read SUSPENDED {:.0} s and was gone from Agent Substrate {:.0} s after the answer to its last request, by this scenario's clock (the driver counts from that request's line in the door's log, a little earlier); expireAfter {} s, so between {} and {} s",
        suspended_at.as_secs_f64(),
        gone.as_secs_f64(),
        expire_after.as_secs(),
        expire_after.saturating_sub(early).as_secs(),
        (expire_after + late).as_secs()
    ));
    ensure!(
        gone + early >= expire_after,
        "the new life-1 was gone {:.0} s after its last request, before its expireAfter of {} s",
        gone.as_secs_f64(),
        expire_after.as_secs()
    );
    // 6. A scenario suspends its own candidate session.
    scenario_suspend(cluster, &api, trace, &mut calls, &a, &base, settings).await?;
    // 7. A change of the leading driver while a session exists.
    // The second caller's sessions of step 2 hold places of sessions.max:
    // it ends them, so that lead-1 opens.
    for n in 1..=max {
        let session = format!("max-{n}");
        let (ended, _) = patiently(
            &mut calls,
            &session,
            &format!("{second} ends session {session}"),
            &b,
            "DELETE",
            &format!("{base}/_tenir/session"),
            None,
        )?;
        ensure!(
            matches!(ended.status, 204 | 404),
            "{second}'s end of {session}: {} {}",
            ended.status,
            ended.body
        );
    }
    leader_change(
        cluster,
        trace,
        &mut calls,
        &a,
        &base,
        settings.at_once,
        "lead-1",
        "agent-sessions",
    )?;
    trace.say(format!(
        "agent-sessions took {:.0} s",
        began.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// The pod that plays a scenario's Job in step 6: the team's scenario
/// account, in the team's runs namespace.
const SCENARIO_POD: &str = "scenario-suspend";

/// Step 6: a pod running as the team's scenario account, as a scenario's
/// Job does, opens a candidate session of notes on the version new
/// sessions get, keeps a note, and sends `POST …/_tenir/suspend`: 204, and
/// Agent Substrate reads the actor `SUSPENDED` at once, with no wait; the
/// driver's own `Saved` Event says it saved that actor to storage for a
/// scenario; the next read resumes it and gives the note back. Caller-a's
/// suspend call on the serving route is refused, 501, in the driver's words
/// that say who may send it. The candidate session is ended at the end, and
/// the pod deleted with a bounded wait, whatever came before.
async fn scenario_suspend(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    settings: &SessionSettings,
) -> anyhow::Result<()> {
    use tenir_record::agent::SCENARIO_ACCOUNT;

    // The callers' own image, with curl and the trust bundle's path.
    let image = cluster.kubectl(&[
        "-n",
        CALLERS,
        "get",
        "pod",
        a.pod,
        "-o",
        "jsonpath={.spec.containers[0].image}",
    ])?;
    let manifest = format!(
        "apiVersion: v1
kind: Pod
metadata: {{ name: {SCENARIO_POD}, namespace: {RUNS}, labels: {{ app: door-caller }} }}
spec:
  serviceAccountName: {SCENARIO_ACCOUNT}
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 1
  securityContext: {{ runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: {{ type: RuntimeDefault }} }}
  containers:
  - name: caller
    image: {image}
    command: [sleep, \"3600\"]
    resources: {{ requests: {{ cpu: 10m, memory: 16Mi }}, limits: {{ memory: 32Mi }} }}
    securityContext: {{ allowPrivilegeEscalation: false, readOnlyRootFilesystem: false, capabilities: {{ drop: [ALL] }} }}
    volumeMounts: [{{ name: door, mountPath: /run/door, readOnly: true }}]
  volumes:
  - name: door
    projected:
      sources:
      - serviceAccountToken: {{ audience: \"{audience}\", expirationSeconds: 3600, path: token }}
      - clusterTrustBundle:
          signerName: {signer}
          labelSelector: {{ matchLabels: {{ podcert.ate.dev/canarying: live }} }}
          path: ca.pem
",
        image = image.trim(),
        audience = super::DOOR_AUDIENCE,
        signer = crate::substrate::SERVICEDNS_SIGNER,
    );
    trace.write("scenario-suspend/pod.yaml", &manifest);
    let job = Caller {
        cluster,
        namespace: RUNS,
        pod: SCENARIO_POD,
    };
    let outcome = async {
        cluster.kubectl_with(&super::APPLY, Some(manifest.as_bytes()))?;
        cluster.kubectl(&[
            "-n",
            RUNS,
            "wait",
            "--for=condition=Ready",
            "pod",
            SCENARIO_POD,
            "--timeout=3m",
        ])?;
        suspend_and_read(cluster, api, trace, calls, a, &job, base, settings).await
    }
    .await;
    // Gone before the next step: it holds a place of the namespace's quota,
    // which the leading driver's new pod needs, and the scenario account's
    // token. On a failure too.
    let deleted = cluster.kubectl(&[
        "-n",
        RUNS,
        "delete",
        "pod",
        SCENARIO_POD,
        "--ignore-not-found",
        "--wait=true",
        "--timeout=60s",
    ]);
    outcome?;
    deleted.context("the scenario account's pod was not gone within 60 s")?;
    Ok(())
}

/// How long the driver's `Saved` Event of a scenario's save may take to be
/// read after the suspend's 204: it is written at once, in a task of its
/// own; the rest is the API server and `kubectl`.
const SAVED_EVENT_WITHIN: Duration = Duration::from_secs(15);

/// Step 6, in the scenario account's pod `job`: the session, the suspend,
/// the driver's Event of the save, the read after it, caller-a's refused
/// call, and the session's end.
#[allow(clippy::too_many_arguments)]
async fn suspend_and_read(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    job: &Caller<'_>,
    base: &str,
    settings: &SessionSettings,
) -> anyhow::Result<()> {
    use tenir_record::agent::scenario_caller;
    use tenir_sessions::door::{RESERVED, SUSPEND_CALL, not_offered};
    use tenir_sessions::driver::{SuspendFor, saved_said};

    let candidate = format!("{base}/_candidate/{}", settings.new_sessions);
    let session = "suspend-1";
    let candidates = |listed: &[ate::Actor]| -> Vec<String> {
        listed
            .iter()
            .filter(|x| x.name().starts_with(&format!("{AGENT}--p")))
            .filter(|x| x.state() != ate::ActorState::Deleting)
            .map(|x| x.name().to_owned())
            .collect()
    };
    let before = candidates(&api.control(cluster).await?.list_actors(TEAM).await?);

    // No quote: the pods' call helper sends a body in single quotes.
    let note = "a note kept across the suspend its scenario asked";
    let (wrote, _) = patiently(
        calls,
        session,
        "the scenario account writes a note in its candidate session",
        job,
        "POST",
        &format!("{candidate}/notes"),
        Some(note),
    )?;
    ensure!(
        wrote.status == 201,
        "the scenario account's note in its candidate session: {} {}",
        wrote.status,
        wrote.body
    );
    let after = candidates(&api.control(cluster).await?.list_actors(TEAM).await?);
    let opened: Vec<&String> = after.iter().filter(|n| !before.contains(n)).collect();
    ensure!(
        opened.len() == 1,
        "the candidate session {session} made {} new candidate actors: {opened:?}",
        opened.len()
    );
    let actor = opened[0].clone();
    let control = api.control(cluster).await?;
    let running = control.get_actor(TEAM, &actor).await?;
    ensure!(
        running.state() == ate::ActorState::Running,
        "the candidate session {actor} reads {:?} after its write, not RUNNING",
        running.state()
    );

    // An Event's times are whole seconds: the call's, rounded down, is the
    // earliest a Saved Event of this suspend can say.
    let sent = jiff::Timestamp::now();
    let sent_second = jiff::Timestamp::from_second(sent.as_second())?;
    let (suspended, _) = calls.make_in(
        session,
        "the scenario account suspends its candidate session",
        job,
        "POST",
        &format!("{candidate}/{RESERVED}/{SUSPEND_CALL}"),
        None,
        true,
    )?;
    // At once: the 204 comes once the suspend is done.
    let read = control.get_actor(TEAM, &actor).await?;
    trace.write(
        "scenario-suspend/actor-after-the-204.txt",
        &format!("{read:#?}\n"),
    );
    ensure!(
        suspended.status == 204,
        "the scenario's suspend of {actor}: {} {} {}",
        suspended.status,
        suspended.headers,
        suspended.body
    );
    ensure!(
        read.state() == ate::ActorState::Suspended,
        "the scenario's suspend answered 204 and Agent Substrate then read {actor} {:?}, not SUSPENDED",
        read.state()
    );
    // The save in storage, as the driver says it: its own Saved Event of
    // that actor, for a scenario, last written no sooner than the call was
    // sent: a Saved Event of an earlier suspend of the session says nothing
    // of this one.
    let said = saved_said(&actor, SuspendFor::Scenario);
    let looked = Instant::now();
    let event = loop {
        let events: serde_json::Value =
            serde_json::from_str(&cluster.kubectl(&["-n", RUNS, "get", "events", "-o", "json"])?)?;
        let found = events["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| {
                e["reason"] == "Saved"
                    && e["message"].as_str() == Some(said.as_str())
                    && e["lastTimestamp"]
                        .as_str()
                        .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                        .is_some_and(|t| t >= sent_second)
            })
            .cloned();
        if let Some(found) = found {
            break found;
        }
        ensure!(
            looked.elapsed() < SAVED_EVENT_WITHIN,
            "no Saved Event of the driver's says {said:?}, written at or after {sent_second}, within {} s of the 204",
            SAVED_EVENT_WITHIN.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    trace.write(
        "scenario-suspend/saved-event.json",
        &format!("{}\n", serde_json::to_string_pretty(&event)?),
    );
    trace.say(format!(
        "SCENARIO SUSPEND: the driver's Saved Event on {}: {said:?}, last written {} (the call was sent at {sent}), read {:.1} s after the 204",
        event["involvedObject"]["name"].as_str().unwrap_or("?"),
        event["lastTimestamp"].as_str().unwrap_or("?"),
        looked.elapsed().as_secs_f64()
    ));
    let (back, resumed) = patiently(
        calls,
        session,
        "the scenario account reads its note after the suspend",
        job,
        "GET",
        &format!("{candidate}/notes"),
        None,
    )?;
    ensure!(
        back.status == 200 && notes_of(&back.body)? == [note],
        "after the scenario's suspend, the candidate session read {} {:?}",
        back.status,
        back.body
    );
    let now = control.get_actor(TEAM, &actor).await?;
    ensure!(
        now.state() == ate::ActorState::Running,
        "the read after the scenario's suspend left {actor} {:?}, not RUNNING",
        now.state()
    );

    // No listed caller suspends its session: the call is the scenario
    // account's, on the candidate route alone.
    let (refused, _) = calls.make_in(
        SESSION,
        "caller-a sends the suspend call on the serving route",
        a,
        "POST",
        &format!("{base}/{RESERVED}/{SUSPEND_CALL}"),
        None,
        true,
    )?;
    let scenario = scenario_caller(&tenir_record::Name::new(TEAM)?);
    let words = not_offered(TEAM, scenario.as_ref());
    ensure!(
        refused.status == 501 && refused.body.trim_end() == words,
        "caller-a's suspend call on the serving route: {} {:?}, not 501 {words:?}",
        refused.status,
        refused.body
    );

    let (ended, _) = patiently(
        calls,
        session,
        "the scenario account ends its candidate session",
        job,
        "DELETE",
        &format!("{candidate}/{RESERVED}/session"),
        None,
    )?;
    ensure!(
        ended.status == 204,
        "the scenario account's end of its candidate session: {} {}",
        ended.status,
        ended.body
    );
    let line = format!(
        "the scenario account's suspend of its candidate session {actor} answered 204 in {:.3} s (curl's time), Agent Substrate read the actor SUSPENDED at once after it, and the driver's Saved Event said it saved the actor to storage synchronously for a scenario; the next read gave the note back in {resumed:.3} s with its tries, the actor RUNNING again; caller-a's suspend call on the serving route read 501 with the driver's words",
        suspended.seconds
    );
    trace.say(format!("SCENARIO SUSPEND: {line}"));
    notice("agent-sessions scenario suspend", &line);
    Ok(())
}

/// How long the session may take to answer again after the leading
/// driver's pod is deleted: a stop hands the lease back and the other
/// replica takes it within a second or two, a crash leaves up to the
/// lease's 15 s, and the door uses a new leader within 2 s of its first
/// `SERVING`; the rest is the caller's own waits and
/// `kubectl exec`.
pub(super) const LEADER_CHANGE_WITHIN: Duration = Duration::from_secs(30);

/// The holder of the driver's lease, as the API server has it.
pub(super) fn lease_holder(cluster: &Cluster) -> anyhow::Result<String> {
    Ok(cluster
        .kubectl(&[
            "-n",
            RUNS,
            "get",
            "lease",
            LEASE,
            "-o",
            "jsonpath={.spec.holderIdentity}",
        ])?
        .trim()
        .to_owned())
}

/// Step 6: the leading driver's pod is deleted while caller-a's session
/// `session` exists. Every answer until the session answers again is 503
/// with `Retry-After` and a sentence; then the session reads its note.
/// `scenario` names the scenario in the job's notice. Gives the pod deleted
/// and the one that leads after, and when the pod was deleted.
#[allow(clippy::too_many_arguments)]
pub(super) fn leader_change(
    cluster: &Cluster,
    trace: &Trace,
    calls: &mut Calls<'_>,
    a: &Caller<'_>,
    base: &str,
    at_once: u32,
    session: &str,
    scenario: &str,
) -> anyhow::Result<(String, String, Instant)> {
    let note = "a note kept across a change of the leading driver";
    let (wrote, _) = patiently(
        calls,
        session,
        &format!("caller-a writes a note in session {session}"),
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
    let holder = lease_holder(cluster)?;
    ensure!(
        !holder.is_empty(),
        "the driver's lease {LEASE} has no holder"
    );
    cluster.kubectl(&["-n", RUNS, "delete", "pod", &holder, "--wait=false"])?;
    let deleted = Instant::now();
    trace.say(format!(
        "LEADER: deleted the pod {holder}, which held the lease {LEASE}"
    ));
    // Until the lease names another pod, an answer may still come from the
    // stopping leader, which serves until it is signalled: the session's
    // answer is the first 200 asked after the lease names another holder.
    let mut new_holder = None::<String>;
    let mut waits = Vec::new();
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    let answered = loop {
        ensure!(
            deleted.elapsed() < LEADER_CHANGE_WITHIN,
            "{session} did not answer within {} s of the delete of {holder}, the lease held by {}: {counts:?}, {waits:#?}",
            LEADER_CHANGE_WITHIN.as_secs(),
            new_holder.as_deref().unwrap_or("no other pod")
        );
        if new_holder.is_none() {
            let now = lease_holder(cluster)?;
            if !now.is_empty() && now != holder {
                trace.say(format!(
                    "LEADER: the lease {LEASE} names {now} {:.1} s after the delete",
                    deleted.elapsed().as_secs_f64()
                ));
                new_holder = Some(now);
            }
        }
        let (got, _) = calls.make_in(
            session,
            &format!("caller-a reads {session} while the leading driver changes"),
            a,
            "GET",
            &format!("{base}/notes"),
            None,
            true,
        )?;
        let at = deleted.elapsed();
        if got.status == 200 {
            if new_holder.is_some() {
                break got;
            }
            *counts
                .entry("200 before the lease named another pod")
                .or_default() += 1;
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let kind = try_later_of(&got, at_once).with_context(|| {
            format!(
                "while the leading driver changed, caller-a's read of {session} answered {} at {:.1} s with the headers {:?} and the body {:?}: only the door's or the driver's \"try later\" in full is right, never a bare 503 and never a 404",
                got.status,
                at.as_secs_f64(),
                got.headers,
                got.body
            )
        })?;
        *counts.entry(kind).or_default() += 1;
        let wait = retry_after(&got.headers).unwrap_or(1);
        waits.push(format!(
            "{:.1} s: 503, Retry-After {wait}, {kind}: {}",
            at.as_secs_f64(),
            got.body.trim()
        ));
        std::thread::sleep(Duration::from_secs(wait.min(5)));
    };
    let took = deleted.elapsed();
    ensure!(
        took < LEADER_CHANGE_WITHIN,
        "{session} answered {:.1} s after the delete of {holder}, past {} s",
        took.as_secs_f64(),
        LEADER_CHANGE_WITHIN.as_secs()
    );
    ensure!(
        notes_of(&answered.body)? == [note],
        "after the change of leader, {session} read {:?}",
        answered.body
    );
    let after = new_holder.unwrap_or_default();
    *counts.entry("200, the session's answer").or_default() += 1;
    let line = format!(
        "the session answered with its note {:.1} s after the delete of the leading driver's pod {holder} (at most {} s), once the lease named {after}; the answers by kind: {}; each 503 was a \"try later\" in full: {}",
        took.as_secs_f64(),
        LEADER_CHANGE_WITHIN.as_secs(),
        counts
            .iter()
            .map(|(kind, n)| format!("{n} {kind}"))
            .collect::<Vec<_>>()
            .join(", "),
        if waits.is_empty() {
            "none came".to_owned()
        } else {
            waits.join("; ")
        }
    );
    trace.say(format!("LEADER: {line}"));
    notice(&format!("{scenario} change of leader"), &line);
    Ok((holder, after, deleted))
}

/// The value of the response header `name`, if the answer has one.
fn header_of<'h>(headers: &'h str, name: &str) -> Option<&'h str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// Which "try later" an answer is, when it is one in full: the door's own
/// when it could not get the driver's answer (503, `Retry-After: 2`,
/// `tenir-door-refusal: no-driver` and its sentence with the request's
/// id), or the driver's (503, its `Retry-After`, no door's header, and one
/// of its sentences for a passing condition). Anything else, a bare 503 or
/// a 404 among them, is none.
pub(super) fn try_later_of(got: &super::Answer, at_once: u32) -> Option<&'static str> {
    use tenir_packs::render::door::{
        DRIVER_RETRY_AFTER_SECONDS, NO_DRIVER_SENTENCE, REFUSAL_HEADER, REFUSAL_NO_DRIVER,
    };
    use tenir_sessions::door::{AT_ONCE_RETRY_AFTER_SECONDS, RETRY_AFTER_SECONDS, Sentence};
    if got.status != 503 {
        return None;
    }
    let wait = retry_after(&got.headers)?;
    let body = got.body.strip_suffix('\n').unwrap_or(&got.body);
    if body.contains('\n') {
        return None;
    }
    let is_id = |id: &str| {
        id.len() == 36
            && id.chars().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == '-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    };
    let full = tenir_sessions::OpenError::AtOnce {
        agent: AGENT.to_owned(),
        at_once,
    };
    match header_of(&got.headers, REFUSAL_HEADER) {
        Some(REFUSAL_NO_DRIVER) => (wait == u64::from(DRIVER_RETRY_AFTER_SECONDS)
            && body.strip_prefix(NO_DRIVER_SENTENCE).is_some_and(is_id))
        .then_some("the door's try later"),
        Some(_) => None,
        None => {
            let id = body.rsplit(' ').next().unwrap_or_default();
            let sentence = |kind: Sentence| is_id(id) && body == kind.sentence(TEAM, id);
            if wait == RETRY_AFTER_SECONDS
                && body
                    == format!(
                        "this replica of {TEAM}'s session driver does not lead now: try again"
                    )
            {
                Some("the driver's try later: a replica that does not lead")
            } else if wait == RETRY_AFTER_SECONDS && sentence(Sentence::Later) {
                Some("the driver's try later")
            } else if wait == RETRY_AFTER_SECONDS && sentence(Sentence::NotRead) {
                Some("the driver's try later: an agent not read yet")
            } else if wait == AT_ONCE_RETRY_AFTER_SECONDS && body == full.to_string() {
                Some("the driver's try later: no place under atOnce")
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, headers: &str, body: &str) -> super::super::Answer {
        super::super::Answer {
            status,
            seconds: 0.1,
            headers: headers.to_owned(),
            body: body.to_owned(),
        }
    }

    const ID: &str = "0f8e9c1a-2b3d-4e5f-8a9b-0c1d2e3f4a5b";

    /// The step takes the door's and the
    /// driver's "try later" in full and nothing else.
    #[test]
    fn only_a_try_later_in_full_passes_while_the_leader_changes() {
        let door = format!("{}{ID}\n", tenir_packs::render::door::NO_DRIVER_SENTENCE);
        let driver = format!(
            "{}\n",
            tenir_sessions::door::Sentence::Later.sentence(TEAM, ID)
        );
        let not_leading =
            format!("this replica of {TEAM}'s session driver does not lead now: try again\n");
        let full = tenir_sessions::OpenError::AtOnce {
            agent: AGENT.to_owned(),
            at_once: 2,
        }
        .to_string();
        let door_headers =
            "content-type: text/plain\r\ntenir-door-refusal: no-driver\r\nretry-after: 2\r\n";
        for (what, got, kind) in [
            (
                "the door's",
                answer(503, door_headers, &door),
                Some("the door's try later"),
            ),
            (
                "the driver's",
                answer(503, "retry-after: 2\r\n", &driver),
                Some("the driver's try later"),
            ),
            (
                "a replica that does not lead",
                answer(503, "retry-after: 2\r\n", &not_leading),
                Some("the driver's try later: a replica that does not lead"),
            ),
            (
                "no place",
                answer(503, "retry-after: 5\r\n", &full),
                Some("the driver's try later: no place under atOnce"),
            ),
            ("a bare 503", answer(503, "", ""), None),
            (
                "a 503 with Retry-After and no sentence",
                answer(503, "retry-after: 2\r\n", "no healthy upstream"),
                None,
            ),
            ("a 404", answer(404, "retry-after: 2\r\n", &driver), None),
            (
                "the door's sentence without its header",
                answer(503, "retry-after: 2\r\n", &door),
                None,
            ),
            (
                "the door's header without Retry-After",
                answer(503, "tenir-door-refusal: no-driver\r\n", &door),
                None,
            ),
            (
                "the door's header with another value",
                answer(
                    503,
                    "tenir-door-refusal: team-full\r\nretry-after: 2\r\n",
                    &door,
                ),
                None,
            ),
            (
                "the door's sentence with no request id",
                answer(
                    503,
                    door_headers,
                    tenir_packs::render::door::NO_DRIVER_SENTENCE,
                ),
                None,
            ),
            (
                "the driver's sentence with the door's header",
                answer(503, door_headers, &driver),
                None,
            ),
            (
                "the driver's sentence with another wait",
                answer(503, "retry-after: 5\r\n", &driver),
                None,
            ),
        ] {
            assert_eq!(try_later_of(&got, 2), kind, "{what}");
        }
    }
}
