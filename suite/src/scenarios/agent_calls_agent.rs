// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An agent calls an agent through the door. notes is placed as agent-first
//! places it, caller-a and caller-b each keep a note in a session of it, and
//! notes-8080, the notes sample again, is placed beside it and let in.
//! notes-8080 calls notes: the suite's image of the sample is built with
//! `CALL_PATH`, whose path `/call/<team>/<agent>/<path>?session=
//! <name>` asks another agent through the door, at
//! `https://agents.tenir-door.svc`, sending `Authorization` with a
//! placeholder that the egress gateway replaces with a token for the calling
//! session, and answers `{"status","body"}` with the other's answer.
//!
//! 1. caller-b ends its session of notes (204): notes runs two at once, and
//!    caller-a's stays.
//! 2. alice lists `growth/notes-8080` among notes' callers, and Tenir places
//!    notes again alone; then she names `growth/notes` in notes-8080's
//!    `reach.agents`, and Tenir places notes-8080 again alone. Its file, as
//!    the session driver reads it from the cluster, holds the door's rule,
//!    and its templates are the ones it had: a reach is no new version.
//! 3. caller-a asks notes-8080, in a new session, to read notes' notes
//!    in the session `from-notes-8080`: notes answers 200, an empty list,
//!    within `CHANGE_HOLDS_WITHIN`, each try kept. It writes a note there
//!    through notes-8080 (201) and reads it back; caller-a's own session of
//!    notes does not hold it. Agent Substrate holds one session of notes
//!    more, the one notes-8080's session opened, and the egress policy of
//!    notes-8080's new session holds the door's rule as Tenir rendered it.
//!    notes-8080 then ends that session of notes (204), and Agent Substrate
//!    no longer holds it.
//! 4. alice drops notes-8080 from notes' callers, and Tenir places notes
//!    again: notes-8080's next call is refused 403 by notes' session driver,
//!    in the driver's words for a caller the agent does not list, within
//!    `CHANGE_HOLDS_WITHIN`.
//! 5. Whatever came of the steps, the platform is put back as they found
//!    it, for agent-sessions, which runs next on it: notes-8080 ends its session of notes and
//!    notes drops it, when that is still to do, alice takes notes from
//!    notes-8080's reach, which Tenir places again alone, and caller-a ends
//!    its own session of notes-8080, last. Each part is tried whatever came
//!    of the one before.
//! 6. Growth's change of notes' `expireAfter` from the fixture's hour to
//!    2 minutes, which agent-sessions needs, is placed again. Until then no
//!    session here can expire, however long the steps take.
//!
//! Waits: each placement, 900 s at most for the keeper to go idle (in
//! practice a minute or two); each change to hold at the door,
//! `CHANGE_HOLDS_WITHIN`, trying every 5 s. The calls take about
//! five minutes.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_record::agent::AgentFile;
use tenir_record::agent::egress::EgressRule;
use tenir_record::values::WorkloadRef;

use super::{
    AGENT, Answer, CALLERS, CHANGE_HOLDS_WITHIN, Caller, Calls, ELSEWHERE, ONE_STATUS, RUNS, TEAM,
    Trace, common, ended, lab, notes_of, place_again, place_notes, serve_elsewhere, short_expiry,
};
use crate::cluster::Cluster;
use crate::scenarios::substrate_upgrade::take_substrate_away;
use crate::substrate::Api;

/// The prefix of the notes sample's path that calls another agent, which
/// the suite's image of it is built with.
pub(super) const CALL_PATH: &str = "/call/";

/// The session that notes-8080's session opens on notes.
const CALLED: &str = "from-notes-8080";

/// caller-a's session of notes-8080 for the calls: a new one, whose egress
/// policy the driver makes from the file as placed now.
const CALLING: &str = "calls-notes";

/// The note notes-8080 writes in notes.
const NOTE: &str = "kept by notes for notes-8080";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "agent-calls-agent")?;
    let outcome = scenario(cluster, &trace).await;
    ended(cluster, &trace, outcome)
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    take_substrate_away(cluster).await?;
    let placed = place_notes(cluster, trace, Ok).await?;
    let caller = |pod| Caller {
        cluster,
        namespace: CALLERS,
        pod,
    };
    let (a, b) = (caller("caller-a"), caller("caller-b"));
    // The calls go on being numbered after those place_notes made.
    let mut calls = Calls {
        trace,
        n: placed.calls,
    };
    let keeper = &placed.keeper;
    serve_elsewhere(cluster, trace, keeper, &placed.staged).await?;
    for caller in [&a, &b] {
        let (wrote, _) = calls.make(
            &format!("{} writes a note", caller.pod),
            caller,
            "POST",
            &format!("/{TEAM}/{AGENT}/notes"),
            Some(&format!("a note of {}", caller.pod)),
            true,
        )?;
        ensure!(
            wrote.status == 201,
            "{}'s note: {} {}",
            caller.pod,
            wrote.status,
            wrote.body
        );
    }
    through_the_door(cluster, trace, keeper, (&a, &b), &mut calls).await?;
    short_expiry(cluster, trace, keeper).await
}

/// The other agent's answer that notes-8080's call path passes on: its
/// status and body, when the answer is the call path's own.
fn relayed(answer: &Answer) -> Option<(u64, String)> {
    if answer.status != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(&answer.body).ok()?;
    Some((v["status"].as_u64()?, v["body"].as_str()?.to_owned()))
}

/// The serving sessions of `agent` that Agent Substrate holds in growth's
/// atespace, by name, kept in the trace under `when`.
async fn sessions_of(
    cluster: &Cluster,
    trace: &Trace,
    agent: &str,
    when: &str,
) -> anyhow::Result<Vec<String>> {
    // The client's port-forward lives as long as `api`.
    let api = Api::default();
    let control = api.control(cluster).await?;
    let listed = control
        .list_actors(TEAM)
        .await
        .with_context(|| format!("listing {TEAM}'s actors at {}", api.address()))?;
    let mut names: Vec<String> = listed
        .iter()
        .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone()))
        .filter(|n| {
            n.strip_prefix(agent)
                .and_then(|rest| rest.strip_prefix("--"))
                .is_some_and(tenir_record::actor::is_session_hash)
        })
        .collect();
    names.sort();
    trace.write(
        &format!(
            "agent-calls-agent/sessions-of-{agent}-{}.txt",
            when.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ),
        &format!("{when}: the serving sessions of {agent}\n{names:#?}\n"),
    );
    Ok(names)
}

/// notes-8080's file as its ConfigMap holds it for the session driver, kept
/// in the trace under `when`.
fn held_file(cluster: &Cluster, trace: &Trace, when: &str) -> anyhow::Result<AgentFile> {
    let text = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "configmap",
        ELSEWHERE,
        "-o",
        "jsonpath={.data.agent\\.yaml}",
    ])?;
    trace.write(
        &format!("agent-calls-agent/notes-8080-agent-file-{when}.yaml"),
        &text,
    );
    AgentFile::read(&text).map_err(|e| anyhow::anyhow!("notes-8080's file {when}: {e:?}"))
}

/// The calls, then the platform put back as they found it, whatever
/// came of the step: notes lists notes-8080 no more and holds no session
/// for it, and notes-8080 names no agent.
async fn through_the_door<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    (a, b): (&Caller<'_>, &Caller<'_>),
    calls: &mut Calls<'_>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    let outcome = steps(cluster, trace, keeper, (a, b), calls).await;
    let restored = restore(cluster, trace, keeper, a, calls).await;
    if let Err(e) = &restored {
        trace.say(format!(
            "FAILED, putting the platform back after notes-8080's calls: {e:#}"
        ));
    }
    outcome.and(restored)
}

/// Puts back what the step changed, each part only when it is still there,
/// trying every part whatever came of the one before, and fails at the end
/// with each part that failed. While notes-8080 still reaches notes and notes
/// still lists it, notes-8080 ends its session of notes (204, or 404 when
/// there is none); then notes drops it; then notes-8080's reach.agents
/// goes, and Tenir places it again; last, caller-a ends its own session of
/// notes-8080 (204, or 404 when there is none), which opens nothing.
async fn restore<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    a: &Caller<'_>,
    calls: &mut Calls<'_>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    let caller =
        WorkloadRef::parse(&format!("{TEAM}/{ELSEWHERE}")).map_err(|e| anyhow::anyhow!(e))?;
    let head = common::head_record(keeper.host.repository())?;
    let mut failed: Vec<String> = Vec::new();
    let reaches = head
        .workloads
        .get(&caller)
        .is_some_and(|d| !d.workload.reach.agents.is_empty());
    let notes_text = head
        .files
        .get(&format!("workloads/{TEAM}/{AGENT}/workload.yaml"))
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let listed = format!("- {caller}");
    if let Some(line) = notes_text.lines().find(|l| l.trim_start() == listed) {
        if reaches {
            match calls.make_in(
                CALLING,
                "notes-8080 ends its session of notes, putting back",
                a,
                "DELETE",
                &end_path(),
                None,
                true,
            ) {
                Ok((ended, _)) => trace.say(format!(
                    "putting back: notes-8080's end of its session of notes: {} {}",
                    ended.status, ended.body
                )),
                Err(e) => failed.push(format!("notes-8080's end of its session of notes: {e:#}")),
            }
        }
        let line = format!("\n{line}");
        if let Err(e) = place_again(
            cluster,
            trace,
            keeper,
            (line.as_str(), ""),
            "growth/notes-drops-notes-8080-back",
            "notes: stop letting notes-8080 call it",
            "Growth drops notes-8080 from notes' callers.",
            "alice's change that drops notes-8080 from notes' callers, putting back",
        )
        .await
        {
            failed.push(format!("dropping notes-8080 from notes' callers: {e:#}"));
        }
    }
    if reaches && let Err(e) = reach_nothing(cluster, trace, keeper, &caller).await {
        failed.push(format!("taking notes from notes-8080's reach: {e:#}"));
    }
    match calls.make_in(
        CALLING,
        "caller-a ends its session of notes-8080, putting back",
        a,
        "DELETE",
        &format!("/{TEAM}/{ELSEWHERE}/_tenir/session"),
        None,
        true,
    ) {
        Ok((ended, _)) if matches!(ended.status, 204 | 404) => trace.say(format!(
            "putting back: caller-a's end of its session {CALLING} of notes-8080: {}",
            ended.status
        )),
        Ok((ended, _)) => failed.push(format!(
            "caller-a's end of its session of notes-8080: {} {}",
            ended.status, ended.body
        )),
        Err(e) => failed.push(format!(
            "caller-a's end of its session of notes-8080: {e:#}"
        )),
    }
    ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// alice takes every agent from `caller`'s reach, and Tenir places it again
/// alone.
async fn reach_nothing<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    caller: &WorkloadRef,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;

    let mut file = common::head_record(keeper.host.repository())?
        .workloads
        .get(caller)
        .context("notes-8080's file")?
        .workload
        .clone();
    file.reach.agents.clear();
    let change = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: "growth/notes-8080-reaches-nothing".into(),
            title: "notes-8080: call no agent".into(),
            body: "Growth takes notes from notes-8080's reach.".into(),
            files: tenir_githost::Files::from([(
                format!("workloads/{TEAM}/{ELSEWHERE}/workload.yaml"),
                Some(serde_saphyr::to_string(&file)?.into_bytes()),
            )]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&change).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's change that takes notes from notes-8080's reach: {gate:?}"
    );
    keeper.host.merge(&change).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let opened = crate::keeper::drive_watched(
        keeper,
        cluster,
        "avery",
        Duration::from_secs(900),
        Some(ONE_STATUS),
    )
    .await?;
    ensure!(
        opened == [format!("Place {caller} again on lab")],
        "the keeper did not place notes-8080 again, alone, once it reached no agent: {opened:?}"
    );
    trace.say("putting back: notes-8080 names no agent, and Tenir placed it again");
    Ok(())
}

/// The call path's request that ends notes-8080's session of notes.
fn end_path() -> String {
    format!("/{TEAM}/{ELSEWHERE}{CALL_PATH}{TEAM}/{AGENT}/_tenir/session?session={CALLED}")
}

#[allow(clippy::too_many_lines)]
async fn steps<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    (a, b): (&Caller<'_>, &Caller<'_>),
    calls: &mut Calls<'_>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;

    let notes = WorkloadRef::parse(&format!("{TEAM}/{AGENT}")).map_err(|e| anyhow::anyhow!(e))?;
    let caller =
        WorkloadRef::parse(&format!("{TEAM}/{ELSEWHERE}")).map_err(|e| anyhow::anyhow!(e))?;
    let head = common::head_record(keeper.host.repository())?;
    let served = head
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|e| e.workload == caller))
        .context("not run: notes-8080 is not placed")?;
    ensure!(
        !served.trying,
        "not run: notes-8080 is placed and serves nobody yet"
    );

    // 1. Room for notes-8080's session of notes.
    let (ended, _) = calls.make(
        "caller-b ends its session of notes, for room",
        b,
        "DELETE",
        &format!("/{TEAM}/{AGENT}/_tenir/session"),
        None,
        true,
    )?;
    ensure!(
        ended.status == 204,
        "caller-b's end of its session of notes: {} {}",
        ended.status,
        ended.body
    );

    // 2. notes lists notes-8080, and notes-8080 names notes.
    let notes_text = String::from_utf8(
        head.files
            .get(&format!("workloads/{TEAM}/{AGENT}/workload.yaml"))
            .cloned()
            .context("notes' file")?,
    )?;
    let listed = "- pod:agent-callers/caller-b";
    let indent: String = notes_text
        .lines()
        .find(|l| l.trim_start() == listed)
        .map(|l| l[..l.len() - l.trim_start().len()].to_owned())
        .context("notes' file does not list caller-b on a line of its own")?;
    let lists_caller = format!("\n{indent}- {caller}");
    place_again(
        cluster,
        trace,
        keeper,
        (listed, format!("{listed}{lists_caller}").as_str()),
        "growth/notes-lists-notes-8080",
        "notes: let notes-8080 call it",
        "Growth lists its agent notes-8080 among notes' callers.",
        "alice's change that lists notes-8080 among notes' callers",
    )
    .await?;

    let templates_before = held_file(cluster, trace, "before")?.templates;
    let path = format!("workloads/{TEAM}/{ELSEWHERE}/workload.yaml");
    let mut file = common::head_record(keeper.host.repository())?
        .workloads
        .get(&caller)
        .context("notes-8080's file")?
        .workload
        .clone();
    ensure!(
        file.reach.agents.is_empty(),
        "notes-8080 reaches {:?} already",
        file.reach.agents
    );
    file.reach.agents = vec![notes.clone()];
    let text = serde_saphyr::to_string(&file)?;
    trace.write("agent-calls-agent/notes-8080-reaches-notes.yaml", &text);
    let change = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: "growth/notes-8080-reaches-notes".into(),
            title: "notes-8080: call notes".into(),
            body: "Growth lets notes-8080 call notes through the door.".into(),
            files: tenir_githost::Files::from([(path.clone(), Some(text.into_bytes()))]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&change).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's change that names notes in notes-8080's reach.agents: {gate:?}"
    );
    keeper.host.merge(&change).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let merged = Instant::now();
    let opened = crate::keeper::drive_watched(
        keeper,
        cluster,
        "avery",
        Duration::from_secs(900),
        Some(ONE_STATUS),
    )
    .await?;
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    ensure!(
        opened == [format!("Place {caller} again on lab")],
        "the keeper did not place notes-8080 again, alone, after alice named notes in its reach: {opened:?}"
    );
    crate::keeper::waited_for_ops(&|_| false)?;
    trace.say(format!(
        "alice named notes in notes-8080's reach.agents; the keeper placed notes-8080 again and went idle {:.0} s after the merge (the runner's clock)",
        merged.elapsed().as_secs_f64()
    ));

    // Its file, as the session driver reads it from the cluster.
    // The keeper goes idle once the door serves the agent; the ConfigMap is
    // read until it holds the door's rule, `CHANGE_HOLDS_WITHIN` at most.
    let door: EgressRule = serde_json::from_value(tenir_packs::render::door::egress_rule())
        .context("the door's rule")?;
    let started = Instant::now();
    let held = loop {
        let held = held_file(cluster, trace, "after")?;
        if held.egress.contains(&door) {
            break held;
        }
        ensure!(
            started.elapsed() < CHANGE_HOLDS_WITHIN,
            "notes-8080's file holds no door's rule {} s after the keeper went idle: {:?}",
            CHANGE_HOLDS_WITHIN.as_secs(),
            held.egress
        );
        std::thread::sleep(Duration::from_secs(5));
    };
    ensure!(
        held.templates == templates_before,
        "notes-8080's templates changed with its reach, which is no new version"
    );

    // 3. notes-8080 calls notes, in a session of its own.
    let notes_before = sessions_of(cluster, trace, AGENT, "before notes-8080 calls").await?;
    let callers_before = sessions_of(cluster, trace, ELSEWHERE, "before notes-8080 calls").await?;
    let via = format!("/{TEAM}/{ELSEWHERE}{CALL_PATH}{TEAM}/{AGENT}/notes?session={CALLED}");
    let started = Instant::now();
    let first = loop {
        let (answer, _) = calls.make_in(
            CALLING,
            "caller-a asks notes-8080 to read notes' notes",
            a,
            "GET",
            &via,
            None,
            true,
        )?;
        let inner = relayed(&answer);
        if matches!(inner, Some((200, _))) || started.elapsed() > CHANGE_HOLDS_WITHIN {
            break (answer, inner);
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    let (answer, inner) = first;
    let (_, read) = inner.filter(|(s, _)| *s == 200).with_context(|| {
        format!(
            "notes-8080's call of notes, {} s after the keeper went idle: {} {}",
            CHANGE_HOLDS_WITHIN.as_secs(),
            answer.status,
            answer.body
        )
    })?;
    ensure!(
        notes_of(&read)?.is_empty(),
        "notes' new session for notes-8080 holds notes already: {read}"
    );
    let first_at = started.elapsed().as_secs_f64();
    let (wrote, _) = calls.make_in(
        CALLING,
        "notes-8080 writes a note in notes",
        a,
        "POST",
        &via,
        Some(NOTE),
        true,
    )?;
    let wrote = relayed(&wrote).context("notes-8080's write: not its call path's answer")?;
    ensure!(
        wrote.0 == 201,
        "notes answered notes-8080's write {} {}",
        wrote.0,
        wrote.1
    );
    let (again, _) = calls.make_in(
        CALLING,
        "notes-8080 reads its note back from notes",
        a,
        "GET",
        &via,
        None,
        true,
    )?;
    let again = relayed(&again).context("notes-8080's read: not its call path's answer")?;
    ensure!(
        again.0 == 200 && notes_of(&again.1)? == [NOTE],
        "notes-8080 read back from notes: {} {}",
        again.0,
        again.1
    );
    let (own, _) = calls.make(
        "caller-a reads its own session of notes",
        a,
        "GET",
        &format!("/{TEAM}/{AGENT}/notes"),
        None,
        true,
    )?;
    ensure!(
        own.status == 200 && !notes_of(&own.body)?.contains(&NOTE.to_owned()),
        "caller-a's own session of notes: {} {}",
        own.status,
        own.body
    );
    let notes_after = sessions_of(cluster, trace, AGENT, "after notes-8080 called").await?;
    let opened: Vec<&String> = notes_after
        .iter()
        .filter(|n| !notes_before.contains(n))
        .collect();
    ensure!(
        opened.len() == 1,
        "notes' sessions before {notes_before:?}, after {notes_after:?}: not one more, the one notes-8080's session opened"
    );
    let callers_after = sessions_of(cluster, trace, ELSEWHERE, "after notes-8080 called").await?;
    let calling: Vec<&String> = callers_after
        .iter()
        .filter(|n| !callers_before.contains(n))
        .collect();
    ensure!(
        calling.len() == 1,
        "notes-8080's sessions before {callers_before:?}, after {callers_after:?}: not one more, caller-a's {CALLING}"
    );
    // The client's port-forward lives as long as `api`.
    let api = Api::default();
    let control = api.control(cluster).await?;
    let policy = control
        .get_egress_policy(TEAM, calling[0])
        .await
        .with_context(|| format!("the egress policy of {} at {}", calling[0], api.address()))?;
    trace.write(
        "agent-calls-agent/notes-8080-session-egress-policy.txt",
        &format!("{policy:#?}\n"),
    );
    let holds_door = policy.rules.iter().any(|r| {
        r.https.as_ref().is_some_and(|h| {
            h.hostnames
                .iter()
                .any(|n| n == tenir_packs::render::door::HOST)
                && h.effects.as_ref().is_some_and(|e| {
                    e.replace_headers.iter().any(|c| {
                        c.actor_jwt
                            .as_ref()
                            .is_some_and(|j| j.audiences == [tenir_packs::render::door::AUDIENCE])
                    })
                })
        })
    });
    ensure!(
        holds_door,
        "the egress policy of notes-8080's session {} holds no rule that puts a token for the door into its calls",
        calling[0]
    );
    trace.say(format!(
        "notes-8080's session {} called notes through the door: notes opened its session {} for it, answered 200 {:.0} s after the keeper went idle, kept its note and gave it back, and caller-a's own session of notes does not hold it",
        calling[0], opened[0], first_at
    ));

    // notes-8080 ends the session it opened, so that notes has its room
    // under sessions.max back.
    let (ended, _) = calls.make_in(
        CALLING,
        "notes-8080 ends its session of notes",
        a,
        "DELETE",
        &end_path(),
        None,
        true,
    )?;
    let ended =
        relayed(&ended).context("notes-8080's end of its session: not its call path's answer")?;
    ensure!(
        ended.0 == 204,
        "notes answered notes-8080's end of its session {} {}",
        ended.0,
        ended.1
    );
    let notes_ended =
        sessions_of(cluster, trace, AGENT, "after notes-8080 ended its session").await?;
    ensure!(
        !notes_ended.contains(opened[0]),
        "notes-8080's session of notes {} is still there once it ended it: {notes_ended:?}",
        opened[0]
    );

    // 4. notes drops notes-8080: its next call is refused in the driver's words.
    let (merged, _) = place_again(
        cluster,
        trace,
        keeper,
        (lists_caller.as_str(), ""),
        "growth/notes-drops-notes-8080",
        "notes: stop letting notes-8080 call it",
        "Growth drops notes-8080 from notes' callers.",
        "alice's change that drops notes-8080 from notes' callers",
    )
    .await?;
    let says = tenir_sessions::ask::Refusal::NotACaller {
        agent: AGENT.to_owned(),
        caller: caller.to_string(),
    }
    .to_string();
    let started = Instant::now();
    loop {
        let (answer, _) = calls.make_in(
            CALLING,
            "notes-8080, dropped, calls notes",
            a,
            "GET",
            &via,
            None,
            true,
        )?;
        let inner = relayed(&answer);
        if let Some((403, body)) = &inner {
            ensure!(
                body.contains(&says),
                "notes-8080's call of notes, dropped: 403, but not in the driver's words {says:?}: {body}"
            );
            break;
        }
        ensure!(
            started.elapsed() < CHANGE_HOLDS_WITHIN,
            "notes-8080's call of notes, dropped: {} {} after {} s, still not 403",
            answer.status,
            answer.body,
            CHANGE_HOLDS_WITHIN.as_secs()
        );
        std::thread::sleep(Duration::from_secs(5));
    }
    trace.say(format!(
        "once notes no longer lists notes-8080, its call was refused 403 with {says:?}, {:.0} s after the merge (the runner's clock)",
        merged.elapsed().as_secs_f64()
    ));
    Ok(())
}
