// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A new version of an agent that serves, on a real Agent Substrate. It builds
//! a platform of its own ([`platform`]), as agent-first does, with an expiry
//! of 2 minutes and with notes proven by the scenario agent-first gives it:
//! the notes sample, which keeps its notes in a kept directory, its team's
//! session driver, and caller-a, which notes lists. The keeper that built it
//! stops there. The steps below run another, on a copy of the record's host
//! ([`keep`]), as a keeper that restarts takes up its record.
//!
//! Each new version is a resize inside the allocation, a version that
//! differs only in its memory limit: the image stays the sample's, which the
//! charter's registry already holds, so no image is built or staged on the
//! runner, and a lower memory limit leaves the worker pool's size as it is,
//! so no settings change waits for ops. A version is a new template all the
//! same, and goes through the whole flow.
//!
//! What it shows, from caller-a's pod through the door, from the record and
//! from Agent Substrate's own lists:
//!
//! 0. alice's change gives notes an hour of `expireAfter`, which the keeper
//!    places again: its sessions live through every wait below. The
//!    scenario gives notes back the expiry it found at its end, whatever
//!    came of its steps.
//! 1. caller-a writes a note in session `ver-old`; Agent Substrate holds its
//!    actor on the template of the version notes' file gives new sessions,
//!    v1.
//! 2. alice's change of notes' memory, 256Mi to 240Mi, merges. The keeper
//!    places it beside v1, as its next version, tries it through its
//!    candidate route, and gives it to new sessions by a change of its own;
//!    it opens exactly those two changes and reads as idle on no tick
//!    between them (the run of ticks ends only on two idle ticks in a row).
//!    Between the merge of the first and the second, once notes' ConfigMap
//!    names both templates and the driver has had a pass, a new session,
//!    `ver-between`, runs on v1's template, as Agent Substrate lists it.
//!    The record then holds v2 as the version new sessions get and v1 among
//!    the earlier ones, and the agent's file names both templates. caller-a
//!    reads its note in `ver-old`, whose actor is still on v1's template,
//!    and a new session, `ver-new`, runs on v2's.
//! 3. Both sessions are left to the driver's idle suspend (`suspendAfter`
//!    and 45 s at most). Then alice's change to 224Mi, marked "move
//!    everyone", with the same kept directory, merges and goes through the
//!    same flow, v3. Up to the switch's change, the keeper drops neither v1
//!    nor v2, each with its session on it, a line the scenario judges
//!    (HELD). The driver's sweep moves each suspended session to v3: both
//!    actors read v3's template within two of the driver's passes and a
//!    margin, each said with its time. A session's version can be dropped
//!    as soon as the session has moved off it: each drop the keeper opens
//!    meanwhile is judged at once, failing if that version's session is
//!    still on its template, and merged; any other change fails. While the
//!    moves are due, caller-a opens a session and ends
//!    it, again and again: each open's time is printed, the longest among
//!    them, which is how long an open waits behind moves on the agent's
//!    lock. caller-a then reads its note in `ver-old`, from v3: the kept
//!    files moved with the session.
//! 4. No actor is left on v1 and v2: the keeper drops each from the record
//!    in a change of its own, if it has not yet, and the driver deletes their templates, which
//!    Agent Substrate no longer lists within two of the driver's passes and
//!    a margin.
//!
//! notes has a scenario on this platform, so
//! each new version is proven before new sessions get it: once its trial
//! passed, while it is still beside, a Job of three runs and a resume
//! check, each run a candidate session of the new version, then a change of
//! Tenir's that writes the verdict under the new version's own stem, which
//! Tenir merges alone, and only then the switch. The scenario judges it as
//! each switch opens (PROVEN BESIDE): one proof's change came before the
//! switch, main holds a passing verdict under the new version's stem, not
//! the stem of the version that serves, naming the template it ran on, and
//! the keeper's words said the version's proof ran while it was beside.
//! Once the keeper is idle after the switch, no proof followed it, the one
//! verdict stands, and the keeper says notes is kept (NO SECOND PROOF).
//! A proof's sessions are candidates: they do not count towards
//! `sessions.max`, take room from `atOnce` (2) one at a time beside the
//! callers' sessions of the version that serves, are never moved, and hold
//! a drop back only on the version they prove; each step that reads or
//! opens a session of the scenario's comes after the keeper is idle, or,
//! while the moves are due, opens one session beside at most one proof's,
//! which `atOnce` holds. It adds four proofs to the scenario, about two
//! minutes each on a runner: one after each of alice's changes of notes'
//! expiry, which place it again, and one of each new version beside.
//!
//! A new version whose proof fails is not shown here. The keeper's tests show
//! it, with a proof that decides nothing.
//!
//! What two resizes do not show: a new image, with its version named by
//! its digest, its staging and its first pull on a worker inside the
//! wakeup probe's time; a changed ready path; a refusal; going back to an
//! earlier version. The keeper's tests show those against an in-process
//! stand-in of the cluster.
//!
//! Each wait is bounded by the product's own times and said in the trace,
//! under `agent-version`, with the keeper's words for each
//! agent, the record's entry at each step and Agent Substrate's lists. It
//! takes about eleven minutes once the platform stands: two trials, two idle suspends, and
//! the keeper's waits for the door and the driver after each change.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_cluster::Scope;
use tenir_keeper::trial::{ClusterTrials, TrialSettings};
use tenir_record::agent::AgentFile;
use tenir_record::platform::PlacedAgent;
use tenir_substrate::control::{ActorExt, ate};

use super::sessions::patiently;
use super::{
    AGENT, CALLERS, Caller, Calls, NOTES_PROOF, ONE_STATUS, RUNS, TEAM, Trace, ended, expires_soon,
    in_cluster_registry, notes_of, place_notes, proven,
};
use crate::cluster::Cluster;
use crate::keeper::drive_until;
use crate::scenarios::substrate_upgrade::take_substrate_away;
use crate::substrate::Api;

/// Where the record's host is kept for the second keeper, outside the
/// artifact.
fn kept_record(cluster: &Cluster) -> PathBuf {
    cluster.work.join("agent-version-record")
}

/// Where the first keeper leaves the keeper's settings for trials: Tenir's image
/// as the nodes hold it, and the registry's address on the cluster's
/// network.
fn kept_settings(cluster: &Cluster) -> PathBuf {
    cluster.work.join("agent-version-settings.json")
}

/// The platform with notes placed, short-lived and proven, and what the steps
/// need of it kept.
async fn platform(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    take_substrate_away(cluster).await?;
    let placed = place_notes(cluster, trace, expires_soon).await?;
    proven(cluster, trace, &placed.keeper, AGENT, NOTES_PROOF, true).await?;
    keep(cluster, trace, &placed.tenir, &in_cluster_registry()?)?;
    // The steps go on from the copy: the first host's changes would no longer
    // be the whole record.
    *trace.record.lock().unwrap_or_else(|p| p.into_inner()) = None;
    Ok(())
}

/// Keeps the record and the keeper's settings for trials: a copy of the
/// record's host, and a small file.
fn keep(cluster: &Cluster, trace: &Trace, tenir: &str, in_cluster: &str) -> anyhow::Result<()> {
    let record = trace.record.lock().unwrap_or_else(|p| p.into_inner());
    let (_, dir) = record.as_ref().context("the trace holds no record")?;
    let to = kept_record(cluster);
    let _ = std::fs::remove_dir_all(&to);
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .arg(dir.path())
        .arg(&to)
        .status()?;
    ensure!(
        copied.success(),
        "the record's host was not copied to {}",
        to.display()
    );
    // The host's working clone names the bare repository it was cloned from,
    // in the first keeper's temporary directory, which goes with it: without
    // it, the host opened on the copy clones the copy's own.
    std::fs::remove_dir_all(to.join("work"))
        .with_context(|| format!("the working clone under {}", to.display()))?;
    std::fs::write(
        kept_settings(cluster),
        serde_json::json!({ "tenir": tenir, "inCluster": in_cluster }).to_string(),
    )?;
    trace.say(format!(
        "kept the record and the keeper's settings under {}",
        cluster.work.display()
    ));
    Ok(())
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "agent-version")?;
    let outcome = async {
        platform(cluster, &trace).await?;
        let outcome = scenario(cluster, &trace).await;
        leave(cluster, &trace);
        outcome
    }
    .await;
    ended(cluster, &trace, outcome)
}

/// Leaves the platform without this scenario's sessions, whatever came of its
/// steps: caller-a ends every session the
/// scenario may have opened (204, or 404 for one it never opened), and the
/// copy of the record goes, so that no keeper of the suite's can act on the
/// cluster from here. A version beside or an earlier one that a failed run
/// leaves stays: only the keeper moves versions, and none runs after this.
fn leave(cluster: &Cluster, trace: &Trace) {
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let mut calls = Calls { trace, n: 1000 };
    let base = format!("/{TEAM}/{AGENT}/_tenir/session");
    let names = ["ver-old", "ver-new", "ver-between"]
        .into_iter()
        .map(str::to_owned)
        .chain((1..=OPENS_MAX).map(|n| format!("ver-open-{n}")));
    for name in names {
        if let Ok((answer, _)) = patiently(
            &mut calls,
            &name,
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
    let _ = std::fs::remove_dir_all(kept_record(cluster));
}

/// The most sessions caller-a opens while the moves are due.
const OPENS_MAX: usize = 30;

/// The note caller-a writes in `ver-old` on v1, and reads on v2's day and
/// after its move to v3.
const NOTE: &str = "a note kept across new versions";

/// How long the keeper may take from an owner's merge to two idle ticks in
/// a row: the door's and the driver's waits after the placement beside, the
/// trial's Job (its own deadline), the same waits after the switch. Twice
/// what agent-first's placement again allows.
const FLOW_WITHIN: Duration = Duration::from_secs(1800);

/// Two of the session driver's passes, with a margin for the clocks: a
/// move of a suspended session and a template's delete each come at the
/// driver's next pass once it has read the file.
const DRIVER_PASSES: Duration =
    Duration::from_secs(2 * tenir_packs::render::session_driver::PASS_SECONDS + 30);

/// notes' entry in the record at main's head.
fn entry(keeper_repo: &std::path::Path) -> anyhow::Result<PlacedAgent> {
    let head = super::common::head_record(keeper_repo)?;
    head.platforms
        .get(&super::common::lab())
        .and_then(|p| {
            p.agents
                .iter()
                .find(|a| a.workload.to_string() == format!("{TEAM}/{AGENT}"))
        })
        .cloned()
        .context("notes is not placed in the record")
}

/// notes' file as its ConfigMap holds it.
fn file(cluster: &Cluster) -> anyhow::Result<AgentFile> {
    let text = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "configmap",
        AGENT,
        "-o",
        "jsonpath={.data.agent\\.yaml}",
    ])?;
    AgentFile::read(&text).map_err(|e| anyhow::anyhow!("notes' file: {e:?}"))
}

/// The template of `version` in notes' file as the record renders it.
fn template_in(keeper_repo: &std::path::Path, version: &str) -> anyhow::Result<String> {
    let head = super::common::head_record(keeper_repo)?;
    let text = std::str::from_utf8(
        head.files
            .get(&format!("platform/lab/apps/{TEAM}/{AGENT}.yaml"))
            .context("notes' file in the record")?,
    )?
    .to_owned();
    let documents: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text)?;
    let data = documents
        .iter()
        .find_map(|d| d["data"]["agent.yaml"].as_str())
        .context("notes' ConfigMap")?;
    let file = AgentFile::read(data).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    file.templates
        .iter()
        .find(|t| t.version.as_str() == version)
        .map(|t| t.name.clone())
        .with_context(|| format!("notes' file names no template of {version}"))
}

/// The actor of `name` and its template: the newest serving session of
/// notes that was not there before `known`.
async fn actor_of(
    cluster: &Cluster,
    api: &Api,
    known: &[String],
) -> anyhow::Result<(String, String)> {
    let control = api.control(cluster).await?;
    let actor = control
        .list_actors(TEAM)
        .await?
        .into_iter()
        .filter(|a| a.name().starts_with(&format!("{AGENT}--")))
        .filter(|a| !a.name().starts_with(&format!("{AGENT}--p")))
        .filter(|a| !known.iter().any(|k| k == a.name()))
        .max_by_key(|a| {
            a.metadata
                .as_ref()
                .and_then(|m| m.create_time.as_ref())
                .map_or(0, |t| t.seconds)
        })
        .context("no new session of notes in Agent Substrate")?;
    Ok((actor.name().to_owned(), actor.template().to_owned()))
}

/// Every actor of the team, with its template and state, kept in the trace.
async fn actors(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    when: &str,
) -> anyhow::Result<Vec<(String, String, ate::ActorState)>> {
    let control = api.control(cluster).await?;
    let listed: Vec<(String, String, ate::ActorState)> = control
        .list_actors(TEAM)
        .await?
        .iter()
        .map(|a| (a.name().to_owned(), a.template().to_owned(), a.state()))
        .collect();
    trace.write(
        &format!("substrate/actors-{when}.txt"),
        &listed
            .iter()
            .map(|(n, t, s)| format!("{n} {t} {s:?}\n"))
            .collect::<String>(),
    );
    Ok(listed)
}

/// The template of the actor `name`, and its state.
async fn template_of(
    cluster: &Cluster,
    api: &Api,
    name: &str,
) -> anyhow::Result<(String, ate::ActorState)> {
    let control = api.control(cluster).await?;
    let actor = control.get_actor(TEAM, name).await?;
    Ok((actor.template().to_owned(), actor.state()))
}

/// alice's change of notes' file, as `edit` makes it from main's, through
/// the gate, merged and published: when it merged.
async fn owner_change(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &super::common::SuiteKeeper<'_, '_>,
    branch: &str,
    title: &str,
    edit: impl Fn(&mut tenir_record::workload::Workload) -> anyhow::Result<()>,
) -> anyhow::Result<Instant> {
    use tenir_githost::GitHost;
    let path = format!("workloads/{TEAM}/{AGENT}/workload.yaml");
    let head = super::common::head_record(keeper.host.repository())?;
    let text = String::from_utf8(head.files.get(&path).cloned().context("notes' file")?)?;
    let mut workload: tenir_record::workload::Workload =
        tenir_record::from_yaml(&text).map_err(|e| anyhow::anyhow!("notes' file: {e:?}"))?;
    edit(&mut workload)?;
    let changed = serde_saphyr::to_string(&workload)?;
    ensure!(
        changed != text,
        "{title}: the edit changes nothing in {text}"
    );
    trace.write(&format!("record/{branch}.yaml"), &changed);
    let owners = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: format!("growth/{branch}"),
            title: title.into(),
            body: String::new(),
            files: tenir_githost::Files::from([(path, Some(changed.into_bytes()))]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&owners).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on {title}: {gate:?}"
    );
    keeper.host.merge(&owners).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    trace.say(format!("{title}: passed the gate and merged"));
    Ok(Instant::now())
}

/// Drives the keeper from an owner's merge until it reads as idle on two
/// ticks in a row, within [`FLOW_WITHIN`]: the titles it opened, which must
/// be `want`, and what it said of notes on its last tick.
async fn flow(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &super::common::SuiteKeeper<'_, '_>,
    merged: Instant,
    want: &[String],
    what: &str,
) -> anyhow::Result<Vec<String>> {
    let (opened, _) = drive_until(
        keeper,
        cluster,
        "avery",
        FLOW_WITHIN,
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?;
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    if let Some(said) = keeper.agents_said().get(
        &tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{AGENT}"))
            .map_err(anyhow::Error::msg)?,
    ) {
        trace.say(format!("the keeper says of notes: {said}"));
    }
    // A proof's change is set apart: notes has a scenario, so each
    // placement of it, and each switch, is proven, by a change Tenir merges
    // alone; the steps judge the proofs they need.
    let (proofs, rest): (Vec<String>, Vec<String>) = opened.into_iter().partition(|t| is_proof(t));
    ensure!(
        rest == want,
        "after {what}, the keeper opened {rest:?} besides its proofs' changes {proofs:?}, not {want:?}"
    );
    trace.say(format!(
        "{what}: from the merge to the keeper idle on two ticks in a row, {:.0} s (the runner's clock), {} proof's change(s) among them",
        merged.elapsed().as_secs_f64(),
        proofs.len()
    ));
    Ok(proofs)
}

/// Whether `title` is the change that writes a proof of notes.
fn is_proof(title: &str) -> bool {
    title == format!("{TEAM}/{AGENT} passes its scenarios on lab")
        || title == format!("{TEAM}/{AGENT} fails its scenarios on lab")
}

/// Ticks the keeper from a version placed beside, or about to be, until it
/// opens the switch to `version`, within [`FLOW_WITHIN`] and never idle:
/// the changes it opened, besides its proofs' changes, which come apart,
/// and the keeper's words of notes while the version's proof ran beside.
async fn up_to_switch(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &super::common::SuiteKeeper<'_, '_>,
    w: &tenir_record::values::WorkloadRef,
    switch: &str,
    version: &str,
) -> anyhow::Result<(Vec<String>, Vec<String>, Option<String>)> {
    let ticking = Instant::now();
    let (mut opened, mut proofs, mut proving) = (Vec::new(), Vec::new(), None);
    loop {
        let (status, _) = crate::keeper::tick_once(keeper, cluster, "avery").await?;
        let said = keeper.agents_said().get(w).cloned().unwrap_or_default();
        if proving.is_none()
            && said.contains(tenir_keeper::serving_trial::PROVEN_FIRST)
            && said.contains(tenir_keeper::proving::PROVING)
        {
            trace.say(format!(
                "{:.0} s on, the keeper says of notes: {said}",
                ticking.elapsed().as_secs_f64()
            ));
            proving = Some(said);
        }
        match &status {
            tenir_keeper::Status::Opened { title, .. } if title == switch => break,
            tenir_keeper::Status::Opened { title, .. } if is_proof(title) => {
                trace.say(format!(
                    "the keeper opened {title} {:.0} s on, before the switch to {version}",
                    ticking.elapsed().as_secs_f64()
                ));
                proofs.push(title.clone());
            }
            tenir_keeper::Status::Opened { title, .. } => {
                trace.say(format!("the keeper opened: {title}"));
                opened.push(title.clone());
            }
            tenir_keeper::Status::Idle { .. } => {
                anyhow::bail!("the keeper went idle before the switch to {version}")
            }
            _ => {}
        }
        ensure!(
            ticking.elapsed() < FLOW_WITHIN,
            "{version} was not given to new sessions within {} s",
            FLOW_WITHIN.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Ok((opened, proofs, proving))
}

/// The proof of `version`, `next`, judged as the switch to it opens: one
/// proof's change came before the switch, main holds its verdict under the
/// version's own stem, which `before`, the stem of the version that
/// serves, is not, the verdict passed and names the template it ran on,
/// and the keeper said the version's proof ran while it was beside.
fn proven_beside(
    trace: &Trace,
    repo: &std::path::Path,
    version: &str,
    next: &PlacedAgent,
    before: &str,
    proving: Option<String>,
    proofs: &[String],
) -> anyhow::Result<()> {
    let head = super::common::head_record(repo)?;
    let lab = super::common::lab();
    let now = head
        .platforms
        .get(&lab)
        .and_then(|p| {
            p.agents
                .iter()
                .find(|a| a.workload.to_string() == format!("{TEAM}/{AGENT}"))
        })
        .context("notes is not placed")?;
    ensure!(
        now.next
            .as_deref()
            .is_some_and(|n| n.version_name().is_ok_and(|v| v.as_str() == version)),
        "as the switch to {version} opened, notes' entry no longer holds it beside: {now:?}"
    );
    ensure!(
        proofs.len() == 1,
        "before the switch to {version}, the keeper opened {proofs:?}, not one proof's change"
    );
    let stem = tenir_keeper::agent_proof::stem(next);
    ensure!(
        stem != before,
        "notes' version {version} is proven under the stem {stem} of the version that serves"
    );
    let proof = tenir_keeper::agent_proof::proof(&head, &lab, next).with_context(|| {
        format!("no verdict of notes' version {version} under its own stem {stem} on main as its switch opened")
    })?;
    trace.write(
        &format!("keeper/proof-of-{version}.json"),
        &serde_json::to_string_pretty(proof).unwrap_or_default(),
    );
    let words = tenir_keeper::agent_proof::proof_words(proof);
    ensure!(
        proof.outcome == Some(tenir_record::changelog::Outcome::Done),
        "the proof of notes' version {version} did not pass: {words}"
    );
    let template = tenir_keeper::agent_proof::proven_template(proof)
        .with_context(|| format!("the verdict names no template: {}", proof.reason))?;
    // The template its runs met is the new version's, as the agent's file
    // on main names it, not the template of the version that serves.
    let next_template = template_in(repo, version)?;
    ensure!(
        template == next_template,
        "the verdict of notes' version {version} names the template {template}, and the agent's file names {next_template} for {version}"
    );
    let said = proving.with_context(|| {
        format!(
            "the keeper never said that {} while {version} was beside",
            tenir_keeper::serving_trial::PROVEN_FIRST
        )
    })?;
    trace.say(format!(
        "PROVEN BESIDE: notes' version {version} was proven while beside, after its trial and before its switch, under its own stem {stem} on its template {template}: {words}; the keeper said: {said}"
    ));
    Ok(())
}

/// After the switch to `version`, judged once the keeper is idle: no
/// proof's change followed it (`proofs`, the ones it opened), main holds
/// one verdict under the version's own stem, the count of verdicts under
/// `before`'s stem, the version that served until the switch, is what it
/// was before the new version's trial, and the keeper says notes is kept
/// by it.
fn no_second_proof(
    trace: &Trace,
    keeper: &super::common::SuiteKeeper<'_, '_>,
    repo: &std::path::Path,
    version: &str,
    proofs: &[String],
    before: (&str, usize),
) -> anyhow::Result<()> {
    ensure!(
        proofs.is_empty(),
        "a proof followed the switch to {version}, which was proven beside: {proofs:?}"
    );
    let head = super::common::head_record(repo)?;
    let lab = super::common::lab();
    let serving = head
        .platforms
        .get(&lab)
        .and_then(|p| {
            p.agents
                .iter()
                .find(|a| a.workload.to_string() == format!("{TEAM}/{AGENT}"))
        })
        .cloned()
        .context("notes is not placed")?;
    let serves = serving.version_name().map_err(anyhow::Error::msg)?;
    ensure!(
        serves.as_str() == version && serving.next.is_none(),
        "notes serves {serves} after the switch to {version}: {serving:?}"
    );
    let (before_stem, before_count) = before;
    let under_before = stems_count(&head, &lab, before_stem);
    ensure!(
        under_before == before_count,
        "a verdict was written under {before_stem}, the stem of the version that served before {version}, across its switch: {before_count} entries before its trial, {under_before} now"
    );
    let stem = tenir_keeper::agent_proof::stem(&serving);
    let under = stems_count(&head, &lab, &stem);
    ensure!(
        under == 1,
        "{under} verdicts under {stem}, the stem of {version}, after its switch: one is its proof beside"
    );
    let view = keeper
        .last_views()
        .and_then(|v| {
            v.workloads
                .into_iter()
                .find(|v| v.workload == format!("{TEAM}/{AGENT}"))
        })
        .context("the keeper's views say nothing of notes")?;
    ensure!(
        view.state == tenir_keeper::state::WorkloadState::Kept
            && view.because.contains(tenir_keeper::agent_proof::PASSED),
        "the keeper says notes is {:?} after the switch to {version}: {}",
        view.state,
        view.because
    );
    trace.say(format!(
        "NO SECOND PROOF: after the switch to {version}, no proof ran, its one verdict under {stem} stands, no verdict was written under {before_stem} across the switch ({before_count} before and after), and the keeper says notes is {:?}: {}",
        view.state, view.because
    ));
    Ok(())
}

/// How many proof entries of `cluster`'s changelog are under `stem`.
fn stems_count(head: &tenir_record::Snapshot, cluster: &tenir_record::Name, stem: &str) -> usize {
    head.changelog
        .keys()
        .filter(|(c, id)| {
            c == cluster
                && id
                    .as_str()
                    .strip_prefix(stem)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
        .count()
}

/// notes' file with the memory limit `to`, marked "move everyone" when
/// `mark`, and not marked otherwise.
fn memory(w: &mut tenir_record::workload::Workload, to: &str, mark: bool) -> anyhow::Result<()> {
    w.allocation
        .as_mut()
        .context("notes has no allocation")?
        .memory = tenir_record::values::Quantity::parse(to).map_err(anyhow::Error::msg)?;
    w.serve
        .as_mut()
        .context("notes does not serve")?
        .move_everyone = mark;
    Ok(())
}

/// How long notes keeps an idle session while agent-version runs.
const LONG_EXPIRY: &str = "1h";

/// notes' file keeping an idle session `after`.
fn expiry(w: &mut tenir_record::workload::Workload, after: &str) -> anyhow::Result<()> {
    let serve = w.serve.as_mut().context("notes does not serve")?;
    serve
        .sessions
        .get_or_insert_with(Default::default)
        .expire_after =
        Some(tenir_record::values::Duration::parse(after).map_err(anyhow::Error::msg)?);
    Ok(())
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let began = Instant::now();
    let record = kept_record(cluster);
    ensure!(
        record.join("record.git").exists(),
        "the platform's record was not kept: {} is not there",
        record.display()
    );
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(kept_settings(cluster))?)?;
    let tenir = settings["tenir"]
        .as_str()
        .context("Tenir's image")?
        .to_owned();
    let in_cluster = settings["inCluster"]
        .as_str()
        .context("the registry's address")?
        .to_owned();
    let host = tenir_githost::local::LocalHost::open(
        &record,
        "tenir[bot]",
        crate::record::identity(),
        crate::record::gate(),
    )?;
    let reader: &'static tenir_cluster::Reader =
        Box::leak(Box::new(cluster.keeper_reader().await?));
    let mut keeper = super::common::keeper_on(cluster, reader, host, super::common::inputs()?)?;
    let mut trial = TrialSettings::new(tenir.clone(), "http://ax-server.ax-system.svc:8080");
    trial.job_endpoints = [
        format!("{}=http://kind-registry:5000", crate::images::registry()),
        format!("{in_cluster}=http://{in_cluster}"),
    ]
    .iter()
    .map(|e| e.parse().map_err(|e| anyhow::anyhow!("{e}")))
    .collect::<anyhow::Result<_>>()?;
    trial.endpoints = vec![
        crate::images::host_endpoint()?
            .parse()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    ];
    keeper.trials = Some(Arc::new(ClusterTrials {
        reader: reader.clone(),
        writer: cluster.keeper_writer(Scope::tenir()).await?,
        settings: trial,
    }));
    let repo = keeper.host.repository().to_owned();
    let w = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{AGENT}"))
        .map_err(anyhow::Error::msg)?;
    let lab = super::common::lab();

    // 0. notes serves on one version.
    let first = entry(&repo)?;
    ensure!(
        !first.trying && first.next.is_none() && first.earlier.is_empty(),
        "notes is not placed and serving on one version: {first:?}"
    );
    let v1 = first
        .version_name()
        .map_err(anyhow::Error::msg)?
        .to_string();
    let file1 = file(cluster)?;
    let suspend_after = Duration::from_secs(file1.settings.suspend_after.seconds());
    ensure!(
        file1.settings.new_sessions.as_str() == v1,
        "notes' file gives new sessions {}, and its entry is {v1}",
        file1.settings.new_sessions
    );
    trace.say(format!(
        "notes serves on its version {v1}, memory {}, suspendAfter {} s",
        first.allocation.memory.as_str(),
        suspend_after.as_secs()
    ));
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let api = Api::default();
    let mut calls = Calls { trace, n: 0 };
    let base = format!("/{TEAM}/{AGENT}");
    for name in ["ver-old", "ver-new"] {
        let _ = patiently(
            &mut calls,
            name,
            &format!("caller-a ends any session {name} left"),
            &a,
            "DELETE",
            &format!("{base}/_tenir/session"),
            None,
        );
    }

    // Room for its three sessions: sessions the scenarios before left
    // count towards sessions.max until they expire.
    let max = usize::try_from(file1.settings.sessions.max)?;
    let expire = Duration::from_secs(file1.settings.sessions.expire_after.seconds());
    let room_from = Instant::now();
    loop {
        let others: Vec<(String, String, ate::ActorState)> = actors(cluster, &api, trace, "room")
            .await?
            .into_iter()
            .filter(|(n, _, s)| {
                n.starts_with(&format!("{AGENT}--"))
                    && !n.starts_with(&format!("{AGENT}--p"))
                    && *s != ate::ActorState::Deleting
            })
            .collect();
        if others.len() + 3 <= max {
            break;
        }
        ensure!(
            room_from.elapsed() < expire + Duration::from_secs(60),
            "sessions the scenarios before left still fill sessions.max {max} after expireAfter and a minute: {others:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    trace.say(format!(
        "room for three sessions under sessions.max {max} after {:.0} s",
        room_from.elapsed().as_secs_f64()
    ));

    // Its sessions must live through every wait: from ver-old's last
    // request to its read after the switch, one run of the keeper's flow
    // (FLOW_WITHIN); from both sessions' idle suspend to the moves, another
    // and the moves' bound. notes is placed with an expiry of
    // 2 minutes, which a placement beside, the driver's passes, a trial and
    // a switch outlast on a runner (a first run: ver-old was ended,
    // expired, 121 s after its note, before the keeper looked for actors on
    // v1). So a change of alice's gives notes an hour first, no new version
    // and one placement again, and the scenario gives it back its expiry at
    // its end, whatever came of its steps.
    let placed_again = format!("Place {w} again on {lab}");
    let merged = owner_change(
        cluster,
        trace,
        &keeper,
        "notes-version-expiry",
        "notes: keep an idle session an hour",
        |w| expiry(w, LONG_EXPIRY),
    )
    .await?;
    flow(
        cluster,
        trace,
        &keeper,
        merged,
        std::slice::from_ref(&placed_again),
        "alice's change of notes' expiry to an hour",
    )
    .await?;
    let outcome = async {
    // 1. A session on v1, with a note.
    let before: Vec<String> = actors(cluster, &api, trace, "before")
        .await?
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    let (wrote, _) = patiently(
        &mut calls,
        "ver-old",
        "caller-a writes a note in ver-old",
        &a,
        "POST",
        &format!("{base}/notes"),
        Some(NOTE),
    )?;
    ensure!(
        wrote.status == 201,
        "caller-a's note in ver-old got {} {}",
        wrote.status,
        wrote.body
    );
    let (old, old_template) = actor_of(cluster, &api, &before).await?;
    let t1 = template_in(&repo, &v1)?;
    ensure!(
        old_template == t1,
        "ver-old's actor {old} is on {old_template}, not on v1's template {t1}"
    );
    trace.say(format!("ver-old is the actor {old}, on v1's template {t1}"));

    // 2. A resize, placed beside, tried, given to new sessions.
    let merged = owner_change(
        cluster,
        trace,
        &keeper,
        "notes-version-2",
        "notes: 240Mi a session",
        |w| memory(w, "240Mi", false),
    )
    .await?;
    let v2 = entry(&repo)?
        .without_next()
        .new_version_name(&super::common::head_record(&repo)?.workloads[&w].workload)
        .map_err(anyhow::Error::msg)?
        .to_string();
    // Up to the beside change, with no idle tick, then until it merges.
    let beside = tenir_keeper::materialise::beside_title(&w, &lab);
    let (opened, met) = drive_until(
        &keeper,
        cluster,
        "avery",
        FLOW_WITHIN,
        Some(ONE_STATUS),
        &|s| matches!(s, tenir_keeper::Status::Opened { title, .. } if *title == beside),
        false,
    )
    .await?;
    ensure!(
        met && opened == [beside.clone()],
        "after alice's resize to 240Mi, the keeper opened {opened:?} and {} the change that places it beside",
        if met { "opened" } else { "went idle before" }
    );
    let ticking = Instant::now();
    loop {
        let (status, _) = crate::keeper::tick_once(&keeper, cluster, "avery").await?;
        ensure!(
            !matches!(
                status,
                tenir_keeper::Status::Opened { .. } | tenir_keeper::Status::Idle { .. }
            ),
            "between the change that places v2 beside and its merge: {status:?}"
        );
        if matches!(status, tenir_keeper::Status::Merged { .. }) {
            break;
        }
        ensure!(
            ticking.elapsed() < ONE_STATUS,
            "the change that places v2 beside did not merge within {} s",
            ONE_STATUS.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    // Once notes' ConfigMap names both templates, and the driver has had a
    // pass to read it, a new session still runs on v1's template.
    let named = Instant::now();
    while file(cluster)?.templates.len() != 2 {
        ensure!(
            named.elapsed() < ONE_STATUS,
            "notes' ConfigMap does not name two templates {} s after the merge",
            ONE_STATUS.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    tokio::time::sleep(Duration::from_secs(
        tenir_packs::render::session_driver::PASS_SECONDS + 5,
    ))
    .await;
    let known: Vec<String> = actors(cluster, &api, trace, "beside")
        .await?
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    let (opened_between, _) = patiently(
        &mut calls,
        "ver-between",
        "caller-a opens ver-between while v2 is beside",
        &a,
        "POST",
        &format!("{base}/notes"),
        Some("a note while v2 is beside"),
    )?;
    ensure!(
        opened_between.status == 201,
        "ver-between: {} {}",
        opened_between.status,
        opened_between.body
    );
    let (between, between_template) = actor_of(cluster, &api, &known).await?;
    ensure!(
        between_template == t1,
        "ver-between's actor {between} is on {between_template}, and new sessions get v1's template {t1} while v2 is beside"
    );
    trace.say(format!(
        "while v2 is beside, the new session ver-between runs on v1's template {t1}"
    ));
    let _ = patiently(
        &mut calls,
        "ver-between",
        "caller-a ends ver-between",
        &a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    );
    // Up to the switch's change: the trial runs, then the proof of v2,
    // while v2 is beside, and its verdict merges before the switch opens.
    let switch2 = tenir_keeper::serving_trial::switch_title(&w, &v2, &lab);
    let next2 = entry(&repo)?
        .next
        .map(|n| *n)
        .context("v2 is not beside v1")?;
    let stem1 = tenir_keeper::agent_proof::stem(&entry(&repo)?.without_next());
    let under_stem1 = stems_count(&super::common::head_record(&repo)?, &lab, &stem1);
    let (others, proofs, proving) =
        up_to_switch(cluster, trace, &keeper, &w, &switch2, &v2).await?;
    ensure!(
        others.is_empty(),
        "while v2 is beside, the keeper opened {others:?}"
    );
    proven_beside(trace, &repo, &v2, &next2, &stem1, proving, &proofs)?;
    let proofs = flow(
        cluster,
        trace,
        &keeper,
        merged,
        &[],
        "the switch to v2",
    )
    .await?;
    no_second_proof(trace, &keeper, &repo, &v2, &proofs, (&stem1, under_stem1))?;
    let second = entry(&repo)?;
    trace.write(
        "record/entry-after-v2.json",
        &serde_json::to_string_pretty(&second)?,
    );
    ensure!(
        second.version_name().map_err(anyhow::Error::msg)?.as_str() == v2
            && second.earlier.iter().any(|e| e.name.as_str() == v1)
            && second.next.is_none(),
        "notes' entry after the switch: {second:?}"
    );
    let file2 = file(cluster)?;
    ensure!(
        file2.settings.new_sessions.as_str() == v2 && file2.templates.len() == 2,
        "notes' file after the switch gives new sessions {} and names {} templates",
        file2.settings.new_sessions,
        file2.templates.len()
    );
    let t2 = template_in(&repo, &v2)?;
    let (read, _) = patiently(
        &mut calls,
        "ver-old",
        "caller-a reads ver-old after v2 serves new sessions",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        read.status == 200 && notes_of(&read.body)?.iter().any(|n| n == NOTE),
        "ver-old after the switch: {} {}",
        read.status,
        read.body
    );
    let (still, _) = template_of(cluster, &api, &old).await?;
    ensure!(still == t1, "ver-old's actor moved to {still} with no mark");
    trace.say(format!(
        "ver-old still runs on v1's template {t1}, and reads its note"
    ));
    let known: Vec<String> = actors(cluster, &api, trace, "after-v2")
        .await?
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    let (opened, _) = patiently(
        &mut calls,
        "ver-new",
        "caller-a opens ver-new",
        &a,
        "POST",
        &format!("{base}/notes"),
        Some("a note on the second version"),
    )?;
    ensure!(
        opened.status == 201,
        "ver-new: {} {}",
        opened.status,
        opened.body
    );
    let (new, new_template) = actor_of(cluster, &api, &known).await?;
    ensure!(
        new_template == t2,
        "ver-new's actor {new} is on {new_template}, not on v2's template {t2}"
    );
    trace.say(format!("ver-new is the actor {new}, on v2's template {t2}"));

    // 3. Both suspended by the driver, then a version marked move everyone.
    let waited = Instant::now();
    loop {
        let s_old = template_of(cluster, &api, &old).await?.1;
        let s_new = template_of(cluster, &api, &new).await?.1;
        if s_old == ate::ActorState::Suspended && s_new == ate::ActorState::Suspended {
            trace.say(format!(
                "both sessions read SUSPENDED {:.0} s after the last request, by the driver's idle suspend",
                waited.elapsed().as_secs_f64()
            ));
            break;
        }
        ensure!(
            waited.elapsed() < suspend_after + Duration::from_secs(45),
            "the sessions were not suspended within suspendAfter and 45 s: {s_old:?} {s_new:?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let merged = owner_change(
        cluster,
        trace,
        &keeper,
        "notes-version-3",
        "notes: 224Mi a session, and move everyone",
        |w| memory(w, "224Mi", true),
    )
    .await?;
    let v3 = entry(&repo)?
        .without_next()
        .new_version_name(&super::common::head_record(&repo)?.workloads[&w].workload)
        .map_err(anyhow::Error::msg)?
        .to_string();
    // Up to the switch's change, with no idle tick: the placement beside,
    // the trial, and the proof of v3 while it is beside, whose verdict
    // merges before the switch opens.
    let switch3 = tenir_keeper::serving_trial::switch_title(&w, &v3, &lab);
    let stem2 = tenir_keeper::agent_proof::stem(&entry(&repo)?.without_next());
    let under_stem2 = stems_count(&super::common::head_record(&repo)?, &lab, &stem2);
    let (opened, proofs, proving) =
        up_to_switch(cluster, trace, &keeper, &w, &switch3, &v3).await?;
    ensure!(
        opened == [tenir_keeper::materialise::beside_title(&w, &lab)],
        "after alice's resize to 224Mi, marked move everyone, the keeper opened {opened:?} besides the proof's change before its switch"
    );
    let next3 = entry(&repo)?
        .next
        .map(|n| *n)
        .context("v3 is not beside v2")?;
    proven_beside(trace, &repo, &v3, &next3, &stem2, proving, &proofs)?;
    trace.say(format!(
        "alice's resize to 224Mi, marked move everyone: from the merge to the switch's change, {:.0} s",
        merged.elapsed().as_secs_f64()
    ));
    let t3 = template_in(&repo, &v3)?;
    // A drop is held back while a session is on its version: the keeper
    // ticked through the placement beside, the trial and the switch's
    // opening with ver-old on v1's template and ver-new on v2's, and the
    // record still holds both versions.
    let held = entry(&repo)?;
    let (t_old, _) = template_of(cluster, &api, &old).await?;
    let (t_new, _) = template_of(cluster, &api, &new).await?;
    ensure!(
        held.earlier.iter().any(|e| e.name.as_str() == v1)
            && held.version_name().map_err(anyhow::Error::msg)?.as_str() == v2
            && t_old == t1
            && t_new == t2,
        "before the switch to v3, the record holds {held:?} with ver-old on {t_old} and ver-new on {t_new}: v1 and v2 are live, each with its session on it"
    );
    trace.say(format!(
        "HELD: through the placement beside, the trial and the switch's opening, the keeper dropped neither v1, with ver-old on its template {t1}, nor v2, with ver-new on its template {t2}"
    ));
    // From the switch's merge, the keeper ticks on, and between its ticks
    // caller-a opens a session and ends it, again and again, until both
    // sessions are on v3: the opens that the driver's moves hold behind
    // the agent's lock take longer.
    let mut proofs3: Vec<String> = Vec::new();
    let moving = Instant::now();
    let mut opens: Vec<f64> = Vec::new();
    let mut n = 0;
    // The drops due once the sessions move: each version, the session that
    // was on it, and that version's template.
    let drops = [
        (
            v1.clone(),
            tenir_keeper::versions::drop_title(&w, &v1, &lab),
            old.clone(),
            "ver-old",
            t1.clone(),
        ),
        (
            v2.clone(),
            tenir_keeper::versions::drop_title(&w, &v2, &lab),
            new.clone(),
            "ver-new",
            t2.clone(),
        ),
    ];
    let mut dropped: Vec<String> = Vec::new();
    // A drop the keeper opens is judged at once: the session that was on
    // that version must have moved off its template.
    let judge_drop = |title: &str| {
        let title = title.to_owned();
        let drops = drops.clone();
        let api = &api;
        let moving = &moving;
        async move {
            let Some((version, _, actor, session, template)) =
                drops.iter().find(|(_, t, ..)| *t == title)
            else {
                anyhow::bail!("the keeper opened another change while the moves were due: {title}");
            };
            let (on, _) = template_of(cluster, api, actor).await?;
            ensure!(
                on != *template,
                "the keeper opened the drop of {version} while {session} ({actor}) is still on its template {template}: a version a session is on is dropped"
            );
            trace.say(format!(
                "DROP: the keeper opened the drop of {version} {:.1} s after the switch's change opened, with {session} already off its template {template}, on {on}",
                moving.elapsed().as_secs_f64()
            ));
            Ok(version.clone())
        }
    };
    let mut moved_old = None;
    let mut moved_new = None;
    loop {
        let (status, _) = crate::keeper::tick_once(&keeper, cluster, "avery").await?;
        if let tenir_keeper::Status::Opened { title, .. } = &status {
            if is_proof(title) {
                trace.say(format!(
                    "the keeper opened a proof's change {:.1} s after the switch's change opened: {title}",
                    moving.elapsed().as_secs_f64()
                ));
                proofs3.push(title.clone());
            } else {
                dropped.push(judge_drop(title).await?);
            }
        }
        let (t_old, _) = template_of(cluster, &api, &old).await?;
        let (t_new, _) = template_of(cluster, &api, &new).await?;
        for (seen, now, name) in [
            (&mut moved_old, &t_old, "ver-old"),
            (&mut moved_new, &t_new, "ver-new"),
        ] {
            if seen.is_none() && *now == t3 {
                *seen = Some(moving.elapsed());
                trace.say(format!(
                    "{name} reads v3's template {t3} {:.1} s after the switch's change opened",
                    moving.elapsed().as_secs_f64()
                ));
            }
        }
        if moved_old.is_some() && moved_new.is_some() {
            trace.say(format!(
                "MOVED: ver-old and ver-new read v3's template {t3} {:.1} s after the switch's change opened",
                moving.elapsed().as_secs_f64()
            ));
            break;
        }
        ensure!(
            moving.elapsed() < ONE_STATUS + DRIVER_PASSES,
            "the sessions did not move to v3 within {} s of the switch's change: ver-old on {t_old}, ver-new on {t_new}",
            (ONE_STATUS + DRIVER_PASSES).as_secs()
        );
        if n >= OPENS_MAX {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        n += 1;
        let name = format!("ver-open-{n}");
        let (answer, took) = patiently(
            &mut calls,
            &name,
            &format!("caller-a opens {name} while the moves are due"),
            &a,
            "GET",
            &format!("{base}/notes"),
            None,
        )?;
        if answer.status == 200 {
            opens.push(took);
        }
        trace.say(format!(
            "an open while the moves are due: {} in {took:.3} s",
            answer.status
        ));
        let _ = patiently(
            &mut calls,
            &name,
            &format!("caller-a ends {name}"),
            &a,
            "DELETE",
            &format!("{base}/_tenir/session"),
            None,
        );
    }
    // Until the keeper is idle: nothing but the drops not seen yet, each
    // judged as above. v3 was proven while beside: no proof follows its
    // switch, and a proof's Job would keep the keeper from idling.
    let (opened, _) = drive_until(
        &keeper,
        cluster,
        "avery",
        FLOW_WITHIN,
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?;
    for title in &opened {
        if is_proof(title) {
            proofs3.push(title.clone());
        } else {
            dropped.push(judge_drop(title).await?);
        }
    }
    no_second_proof(trace, &keeper, &repo, &v3, &proofs3, (&stem2, under_stem2))?;
    let file3 = file(cluster)?;
    ensure!(
        file3.settings.move_everyone.as_ref().map(|m| m.as_str()) == Some(v3.as_str()),
        "notes' file marks {:?} move everyone, not {v3}",
        file3.settings.move_everyone
    );
    let longest = opens.iter().copied().fold(0.0_f64, f64::max);
    let line = format!(
        "an open behind the moves on the agent's lock: {} opens while the moves were due, the longest {longest:.3} s (kubectl exec included)",
        opens.len()
    );
    trace.say(line.clone());
    super::sessions::notice("agent-version", &line);
    let (read, _) = patiently(
        &mut calls,
        "ver-old",
        "caller-a reads ver-old on v3",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
    )?;
    ensure!(
        read.status == 200 && notes_of(&read.body)?.iter().any(|n| n == NOTE),
        "ver-old after its move: {} {}",
        read.status,
        read.body
    );
    trace.say("ver-old reads its note on v3: the kept files moved with the session");

    // 4. v1 and v2 dropped, and their templates gone. Sessions left by the
    // scenarios before move too, at their idle suspend; a candidate
    // session a trial did not end goes after 10 idle minutes.
    let off = Instant::now();
    loop {
        let on: Vec<(String, String, ate::ActorState)> =
            actors(cluster, &api, trace, "before-the-drops")
                .await?
                .into_iter()
                .filter(|(_, t, s)| (*t == t1 || *t == t2) && *s != ate::ActorState::Deleting)
                .collect();
        if on.is_empty() {
            trace.say(format!(
                "no actor is left on v1 or v2 {:.0} s after the moves",
                off.elapsed().as_secs_f64()
            ));
            break;
        }
        ensure!(
            off.elapsed() < suspend_after + Duration::from_secs(45) + DRIVER_PASSES,
            "actors are still on v1 or v2: {on:?}"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let merged = Instant::now();
    let left: Vec<String> = drops
        .iter()
        .filter(|(version, ..)| !dropped.contains(version))
        .map(|(_, title, ..)| title.clone())
        .collect();
    flow(
        cluster,
        trace,
        &keeper,
        merged,
        &left,
        "no actor left on v1 and v2",
    )
    .await?;
    let last = entry(&repo)?;
    ensure!(
        last.earlier.is_empty(),
        "notes keeps earlier versions: {last:?}"
    );
    let gone_from = Instant::now();
    loop {
        let control = api.control(cluster).await?;
        let templates: Vec<String> = control
            .list_templates(TEAM)
            .await?
            .iter()
            .filter_map(|t| t.metadata.as_ref().map(|m| m.name.clone()))
            .collect();
        if !templates.contains(&t1) && !templates.contains(&t2) {
            trace.write("substrate/templates-at-the-end.txt", &templates.join("\n"));
            trace.say(format!(
                "GONE: v1's and v2's templates are no longer in Agent Substrate {:.0} s after the keeper went idle",
                gone_from.elapsed().as_secs_f64()
            ));
            break;
        }
        ensure!(
            gone_from.elapsed() < DRIVER_PASSES,
            "v1's or v2's template is still in Agent Substrate after {} s: {templates:?}",
            DRIVER_PASSES.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let _ = patiently(
        &mut calls,
        "ver-old",
        "caller-a ends ver-old",
        &a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    );
    let _ = patiently(
        &mut calls,
        "ver-new",
        "caller-a ends ver-new",
        &a,
        "DELETE",
        &format!("{base}/_tenir/session"),
        None,
    );
    Ok::<(), anyhow::Error>(())
    }
    .await;
    // notes' expiry back, whatever came of the steps.
    let back = format!("{}s", expire.as_secs());
    let restored = async {
        let merged = owner_change(
            cluster,
            trace,
            &keeper,
            "notes-version-expiry-back",
            "notes: keep an idle session as long as before",
            |w| expiry(w, &back),
        )
        .await?;
        let (opened, _) = drive_until(
            &keeper,
            cluster,
            "avery",
            FLOW_WITHIN,
            Some(ONE_STATUS),
            &|_| false,
            true,
        )
        .await?;
        for title in &opened {
            trace.say(format!("the keeper opened: {title}"));
        }
        let now = file(cluster)?.settings.sessions.expire_after.seconds();
        ensure!(
            now == expire.as_secs(),
            "notes' file keeps an idle session {now} s after the expiry was given back, not {} s",
            expire.as_secs()
        );
        trace.say(format!(
            "notes keeps an idle session {now} s again, {:.0} s after the change merged",
            merged.elapsed().as_secs_f64()
        ));
        Ok::<(), anyhow::Error>(())
    }
    .await;
    trace.say(format!(
        "agent-version took {:.0} s",
        began.elapsed().as_secs_f64()
    ));
    outcome.and(restored)
}
