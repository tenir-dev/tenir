// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A task's run calls an agent through the door, on a real Agent Substrate
//! with AX beside it. It runs on a two-node cluster of its own, in a job of
//! its own, as agent-upgrade does.
//!
//! 1. The notes sample is placed and let in by the product's own path, as
//!    agent-first places it (`place_notes`): the platform for agents
//!    (Agent Substrate, the worker pool, the door) and growth's session
//!    driver, and no AX.
//! 2. Ops let growth run tasks too: avery's change of the charter adds
//!    `{ type: task, sandbox: gvisor }` to `mayRun`, and ops approve it.
//! 3. alice lists `growth/caller` among notes' callers, and Tenir places
//!    notes again alone.
//! 4. alice declares the caller sample (`fixtures/agents/caller`), a task
//!    that asks `https://agents.tenir-door.svc/growth/notes/whoami` once and
//!    prints the status and the body, and adds `reach.agents: [growth/notes]`
//!    and `run.finishWithin: 5m` to her declaration; Tenir posts its card,
//!    and she accepts it. The keeper builds AX, which ops approve, wraps the
//!    image and places the task; once the keeper reaches AX it syncs the
//!    task's gateway there and proves the task by its scenario, whose runs
//!    call notes too. AX holds the gateway with the door's rule: a token
//!    for the calling actor, for the door's audience.
//! 5. A run on demand, a Job made from the task's CronJob as any run is:
//!    its result, as the run driver prints it, says the task succeeded and
//!    its lines say `status 200` and notes' `/whoami` answer; Agent
//!    Substrate holds a session of notes that it did not hold before.
//! 6. alice drops `growth/caller` from notes' callers, and Tenir places
//!    notes again: the next run's lines say `status 403` and the session
//!    driver's words for a caller the agent does not list, which name the
//!    task: the driver read the run's actor as the task.
//!
//! The room it asks of two nodes of the runner, from what is rendered: the
//! kind control plane's own pods 950m; Agent Substrate 2310m and 1824Mi
//! (`packs/agent-substrate/pack.yaml`); the door, two replicas of 100m and
//! 10m (`packs/door/templates/door.yaml`), 220m; growth's session driver,
//! two replicas of 100m and 128Mi, 200m; the worker pool, a worker for each
//! session or run that may run at once, at the largest limit, 250m each:
//! notes' two, the task's one and the draft's one, 1000m; AX, 200m and
//! 384Mi (`packs/ax/pack.yaml`); a run's driver, 50m and 64Mi. About
//! 4930m of the 8000m that two nodes' kubelets count (each counts the
//! runner's four CPUs), and under 5Gi of memory requested.
//!
//! Waits: the build and notes' placement as agent-first bounds them; each
//! placement of notes, 900 s at most; the card, `CARD_WITHIN`; the task's
//! build and placement, 5400 s; its proof, 1800 s; a run, its 5 minutes
//! and 2 more for the Job; the refusal, three runs at most.
//!
//! Its traces go under `agent-called-by-task/` in the suite's work
//! directory, checked for secrets as agent-first's are.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_ax::{AxApi, Credential};
use tenir_keeper::ax_sync::AxAt;
use tenir_keeper::checks::scenario::ClusterScenarios;
use tenir_keeper::run::PoolLogs;
use tenir_record::values::WorkloadRef;

use super::{
    AGENT, CARD_WITHIN, ONE_STATUS, Placed, RUNS, TEAM, Trace, common, lab, place_again,
    place_notes, stray_image_name,
};
use crate::cluster::Cluster;
use crate::keeper::tick_once;
use crate::scenarios::task::{image, root, tenir as command_tenir};
use crate::substrate::Api;

/// The task's name.
const TASK: &str = "caller";

/// How long a run may take, as alice's declaration says, and what the Job
/// is given beyond it.
const RUN_WITHIN: Duration = Duration::from_secs(300);
const JOB_MARGIN: Duration = Duration::from_secs(120);

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::at(cluster.work.join("agent-called-by-task"))?;
    let outcome = scenario(cluster, &trace).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    for namespace in ["ax-system", "tenir-workers"] {
        trace.kubectl(
            cluster,
            &format!("events/{namespace}.yaml"),
            &["-n", namespace, "get", "events", "-o", "yaml"],
        );
    }
    trace.kubectl(cluster, "cluster/nodes.txt", &["describe", "nodes"]);
    // The workers' own lines, where a task's output is read from.
    trace.kubectl(
        cluster,
        "logs/tenir-workers.txt",
        &[
            "-n",
            "tenir-workers",
            "logs",
            "-l",
            "ate.dev/worker-pool=tenir-workers",
            "--prefix",
            "--tail",
            "5000",
            "--max-log-requests",
            "10",
        ],
    );
    let clean = trace.check_secrets();
    outcome?;
    clean
}

#[allow(clippy::too_many_lines)]
async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    use tenir_githost::GitHost;

    let caller_image = image(TASK, &root().join("fixtures/agents/caller"), &[])?;
    trace.say(format!("the caller task's image: {caller_image}"));

    // 1. notes, placed and let in.
    let Placed {
        mut keeper,
        local,
        tenir,
        ..
    } = place_notes(cluster, trace, Ok).await?;
    let task = WorkloadRef::parse(&format!("{TEAM}/{TASK}")).map_err(|e| anyhow::anyhow!(e))?;

    // 2. Ops let growth run tasks.
    let charter_path = "charter/lab.yaml";
    let head = common::head_record(keeper.host.repository())?;
    let charter = String::from_utf8(
        head.files
            .get(charter_path)
            .cloned()
            .context("the charter")?,
    )?;
    let agents_only = "  - { type: agent, sandbox: gvisor }\n";
    ensure!(
        charter.matches(agents_only).count() == 1,
        "the charter does not say {agents_only:?} once"
    );
    let widened = charter.replacen(
        agents_only,
        &format!("{agents_only}  - {{ type: task, sandbox: gvisor }}\n"),
        1,
    );
    let change = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: "ops/growth-runs-tasks".into(),
            title: "lab: growth may run tasks".into(),
            body: "Ops let growth run tasks beside its agents.".into(),
            files: tenir_githost::Files::from([(
                charter_path.to_owned(),
                Some(widened.into_bytes()),
            )]),
        },
        "avery",
    )?;
    if keeper.host.change(&change).await?.gate == tenir_githost::Gate::Pending {
        keeper.host.approve(&change, "avery")?;
    }
    let gate = keeper.host.change(&change).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on ops' change that lets growth run tasks: {gate:?}"
    );
    keeper.host.merge(&change).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    trace.say("ops let growth run tasks: mayRun holds a task in gVisor beside the agent");

    // 3. notes lists the task.
    let notes_text = String::from_utf8(
        common::head_record(keeper.host.repository())?
            .files
            .get(&format!("workloads/{TEAM}/{AGENT}/workload.yaml"))
            .cloned()
            .context("notes' file")?,
    )?;
    let last = format!("- {}", super::DECLARED_CALLERS[1]);
    let indent: String = notes_text
        .lines()
        .find(|l| l.trim_start() == last)
        .map(|l| l[..l.len() - l.trim_start().len()].to_owned())
        .with_context(|| format!("notes' file does not say {last:?} on a line of its own"))?;
    let lists_task = format!("\n{indent}- {task}");
    place_again(
        cluster,
        trace,
        &keeper,
        (last.as_str(), format!("{last}{lists_task}").as_str()),
        "growth/notes-lists-caller",
        "notes: let the task caller call it",
        "Growth lists its task caller among notes' callers.",
        "alice's change that lists the task caller among notes' callers",
    )
    .await?;

    // 4. alice declares the task, which reaches notes, and accepts its card.
    let said = command_tenir(&[
        "declare",
        &caller_image,
        "--team",
        TEAM,
        "--name",
        TASK,
        "--local",
        &local,
        "--as",
        "alice",
    ])?;
    trace.say(format!(
        "alice: tenir declare the caller task: {}",
        said.trim()
    ));
    let path = format!("workloads/{TEAM}/{TASK}/workload.yaml");
    let declaration = keeper
        .host
        .all_open_changes()
        .await?
        .iter()
        .find(|c| c.paths.contains(&path))
        .map(|c| c.change.clone())
        .context("alice's declaration of the task is not open")?;
    let opened = keeper.host.change(&declaration).await?;
    let (declared, _) = tenir_record::Snapshot::from_git(keeper.host.repository(), &opened.head.0)?;
    let text = String::from_utf8(
        declared
            .files
            .get(&path)
            .cloned()
            .context("the declaration")?,
    )?;
    trace.write("declare/caller-declared-by-tenir-declare.yaml", &text);
    let mut file: Value = serde_saphyr::from_str(&text)?;
    file["reach"]["agents"] = serde_json::json!([task_agent()]);
    file["run"]["finishWithin"] = serde_json::json!(format!("{}m", RUN_WITHIN.as_secs() / 60));
    let text = serde_saphyr::to_string(&file)?;
    trace.write("declare/caller-declared.yaml", &text);
    keeper.host.push_to_change_as(
        &declaration,
        tenir_githost::Files::from([(path.clone(), Some(text.into_bytes()))]),
        "alice",
    )?;
    trace.say(format!(
        "alice names growth/notes in her declaration #{}'s reach.agents, and a run's limit of {} minutes",
        declaration.number,
        RUN_WITHIN.as_secs() / 60
    ));
    let started = Instant::now();
    let card = loop {
        let (status, _) = tick_once(&keeper, cluster, "avery").await?;
        let comments = keeper.host.comments(&declaration).await?;
        if let Some(card) = comments
            .iter()
            .find(|c| c.body.contains(tenir_keeper::draft::DRAFTED))
        {
            break card.body.clone();
        }
        ensure!(
            started.elapsed() < CARD_WITHIN,
            "no card on the task's declaration within {} s; the keeper: {status:?}; said: {:?}",
            CARD_WITHIN.as_secs(),
            comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    trace.write("declare/caller-card.md", &card);
    let said = command_tenir(&[
        "accept",
        &task.to_string(),
        "--local",
        &local,
        "--as",
        "alice",
    ])?;
    trace.say(format!("alice: tenir accept {task}: {}", said.trim()));
    let accepted = common::head_record(keeper.host.repository())?;
    let reaches = accepted
        .workloads
        .get(&task)
        .map(|w| w.workload.reach.agents.clone())
        .context("the task is not in the record once accepted")?;
    ensure!(
        reaches == [notes_ref()?],
        "the accepted task reaches {reaches:?}, not notes"
    );

    // The build of AX and the task's placement; ops approve what is theirs.
    let built = Instant::now();
    // AX's pods, the wrap's Job and the run driver name the checkout's image
    // as the release's tag it is loaded under: a pod that names it by the
    // repository it was built into fails the scenario here, with its name.
    let build = crate::keeper::drive_until(
        &keeper,
        cluster,
        "avery",
        Duration::from_secs(5400),
        Some(ONE_STATUS),
        &|_| false,
        true,
    );
    let opened = tokio::select! {
        done = build => done?.0,
        stray = stray_image_name(cluster, &tenir) => return Err(stray),
    };
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    let head = common::head_record(keeper.host.repository())?;
    let platform = head.platforms.get(&lab()).context("no platform")?;
    ensure!(
        platform.components.iter().any(|c| c.pack.as_str() == "ax"),
        "the keeper built no AX for the task: {opened:?}"
    );
    ensure!(
        platform.workloads.iter().any(|p| p.workload == task),
        "the task is not placed: {opened:?}"
    );
    // This step's own approvals: the settings changes that a first task
    // brings, AX's install steps but its end, and the task's first
    // placement, which brings its runs' objects, wait for ops.
    crate::keeper::waited_for_ops(&|title| {
        (title.starts_with("Change ") && title.ends_with("'s settings on lab"))
            || (title.starts_with("Install ax ") && !title.ends_with(": done"))
            || title == format!("Place {task} on lab")
    })?;
    trace.say(format!(
        "AX built and the task placed {} s after alice's acceptance (the runner's clock)",
        built.elapsed().as_secs()
    ));

    // The keeper reaches AX, syncs the task's gateway and proves the task.
    let forward = cluster.port_forward("ax-system", "svc/ax-server", 8080)?;
    let ax_url = format!("http://127.0.0.1:{}", forward.port);
    let exit = keeper
        .packs
        .get("ax")
        .and_then(|p| p.exit_record.clone())
        .context("the AX pack's exit record")?;
    keeper.scenarios = Some(std::sync::Arc::new(ClusterScenarios {
        ax: ax_url.clone(),
        logs: PoolLogs {
            client: cluster.keeper_reader().await?.read_only_client(),
            namespace: "tenir-workers".into(),
            pool: "tenir-workers".into(),
        },
        exit,
        router: None,
        now: jiff::Timestamp::now,
    }));
    keeper.ax = Some(std::sync::Arc::new(AxAt(ax_url.clone())));
    let proved = crate::keeper::drive_until(
        &keeper,
        cluster,
        "avery",
        Duration::from_secs(1800),
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?
    .0;
    for title in &proved {
        trace.say(format!("the keeper opened: {title}"));
    }
    let head = common::head_record(keeper.host.repository())?;
    // The proof runs the task's scenario, whose runs call notes too: it
    // passes only if they did, since the task exits 0 on notes' 2xx alone.
    let proof = head
        .changelog
        .iter()
        .find(|((c, id), _)| {
            c == &lab() && id.as_str().starts_with(&format!("prove-{TEAM}-{TASK}-"))
        })
        .map(|(_, e)| e)
        .context("no proof of the task in the changelog")?;
    trace.say(format!(
        "the task's proof: {:?}: {:?}",
        proof.outcome,
        proof.steps.iter().map(|s| &s.summary).collect::<Vec<_>>()
    ));
    ensure!(
        proof.outcome == Some(tenir_record::changelog::Outcome::Done),
        "the task's proof, whose runs call notes: {:?}",
        proof.outcome
    );
    // The proof is Tenir's alone.
    crate::keeper::waited_for_ops(&|_| false)?;
    let ax = tenir_ax::Ax::connect(&ax_url).await?;
    let gateway = ax
        .gateway(TEAM, TASK)
        .await?
        .context("AX holds no gateway of the task")?;
    trace.write("ax/caller-gateway.txt", &format!("{gateway:#?}\n"));
    let token = Credential::ActorToken {
        audiences: vec![tenir_packs::render::door::AUDIENCE.to_owned()],
        expiration_seconds: i64::from(tenir_packs::render::door::ACTOR_TOKEN_SECONDS),
    };
    ensure!(
        gateway
            .injected
            .iter()
            .any(|i| i.host == tenir_packs::render::door::HOST && i.credential == token),
        "AX's gateway of the task holds no token for the door: {gateway:?}"
    );
    trace.say("AX holds the task's gateway with the door's rule: a token for the calling actor, for the door's audience");

    // 5. A run on demand calls notes.
    let before = notes_sessions(cluster, trace, "before the run").await?;
    let first = run_once(cluster, trace, "caller-calls-1").await?;
    // The task prints the status on a line of its own, then notes' answer
    // after "body: ": /whoami's `id` and `starts`. A line that is JSON alone
    // would read as a record of the worker's, not as the task's output.
    ensure!(
        first.outcome == Some(tenir_keeper::run::Outcome::Exited)
            && first.exit_code == Some(0)
            && first.lines.lines().any(|l| l == "status 200")
            && first.lines.lines().any(|l| l.starts_with("body: {")
                && l.contains("\"id\":\"")
                && l.contains("\"starts\":")),
        "the task's run {}: {:?} with exit code {:?}, its lines: {}",
        first.job,
        first.outcome,
        first.exit_code,
        first.lines
    );
    let after = notes_sessions(cluster, trace, "after the run").await?;
    let new: Vec<&String> = after.iter().filter(|n| !before.contains(n)).collect();
    trace.say(format!(
        "the task's run {} called notes through the door: status 200 and notes' /whoami; notes' sessions before {before:?}, after {after:?}",
        first.job
    ));
    ensure!(
        new.len() == 1,
        "Agent Substrate holds {} new sessions of notes after the task's run, not the one it opened: before {before:?}, after {after:?}",
        new.len()
    );

    // 6. notes drops the task: the next run is refused in the driver's words.
    let (merged, _) = place_again(
        cluster,
        trace,
        &keeper,
        (lists_task.as_str(), ""),
        "growth/notes-drops-caller",
        "notes: stop letting the task caller call it",
        "Growth drops its task caller from notes' callers.",
        "alice's change that drops the task caller from notes' callers",
    )
    .await?;
    let says = tenir_sessions::ask::Refusal::NotACaller {
        agent: AGENT.to_owned(),
        caller: task.to_string(),
    }
    .to_string();
    let mut tries = Vec::new();
    for n in 1..=3 {
        let refused = run_once(cluster, trace, &format!("caller-calls-dropped-{n}")).await?;
        let done = refused.lines.contains("status 403") && refused.lines.contains(&says);
        tries.push(format!(
            "{}: {}",
            refused.job,
            refused.lines.lines().next().unwrap_or_default()
        ));
        if done {
            trace.say(format!(
                "once notes no longer lists the task, its run {} read 403 with {says:?}, {} s after the merge (the runner's clock)",
                refused.job,
                merged.elapsed().as_secs()
            ));
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    anyhow::bail!("no run of the task read 403 with {says:?} after notes dropped it: {tries:?}")
}

/// notes, as a task reaches it.
fn task_agent() -> String {
    format!("{TEAM}/{AGENT}")
}

fn notes_ref() -> anyhow::Result<WorkloadRef> {
    WorkloadRef::parse(&task_agent()).map_err(|e| anyhow::anyhow!(e))
}

/// A run's end, as its driver printed it.
struct Ran {
    job: String,
    outcome: Option<tenir_keeper::run::Outcome>,
    exit_code: Option<i64>,
    /// The task's last lines.
    lines: String,
}

/// A run on demand: a Job made from the task's CronJob, as the keeper's
/// own run on demand is, waited for until it completes or fails
/// (`RUN_WITHIN` and `JOB_MARGIN` at most), and the result its driver
/// printed, kept in the trace.
async fn run_once(cluster: &Cluster, trace: &Trace, job: &str) -> anyhow::Result<Ran> {
    cluster.kubectl(&[
        "-n",
        RUNS,
        "create",
        "job",
        job,
        &format!("--from=cronjob/{TASK}"),
    ])?;
    let started = Instant::now();
    loop {
        let conditions = cluster.kubectl(&[
            "-n",
            RUNS,
            "get",
            "job",
            job,
            "-o",
            "jsonpath={range .status.conditions[*]}{.type}={.status} {end}",
        ])?;
        if conditions.contains("Complete=True") || conditions.contains("Failed=True") {
            break;
        }
        ensure!(
            started.elapsed() < RUN_WITHIN + JOB_MARGIN,
            "the run {job} did not end within {} s: {conditions}",
            (RUN_WITHIN + JOB_MARGIN).as_secs()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let log = cluster.kubectl(&["-n", RUNS, "logs", &format!("job/{job}")])?;
    trace.write(&format!("runs/{job}.log"), &log);
    let result: Value = log
        .lines()
        .find_map(|l| {
            serde_json::from_str::<Value>(l)
                .ok()
                .filter(|v| v.get("outcome").is_some())
        })
        .with_context(|| format!("the run {job} printed no result: {log}"))?;
    let outcome: Option<tenir_keeper::run::Outcome> =
        serde_json::from_value(result["outcome"].clone()).ok();
    let lines = result["logTail"].as_str().unwrap_or_default().to_owned();
    let exit_code = result["exitCode"].as_i64();
    trace.say(format!(
        "the run {job}: {outcome:?}, exit code {exit_code:?}, {} s after it was made",
        started.elapsed().as_secs()
    ));
    Ok(Ran {
        job: job.to_owned(),
        outcome,
        exit_code,
        lines,
    })
}

/// The serving sessions of notes that Agent Substrate holds, kept in the
/// trace under `when`.
async fn notes_sessions(
    cluster: &Cluster,
    trace: &Trace,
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
            n.strip_prefix(AGENT)
                .and_then(|rest| rest.strip_prefix("--"))
                .is_some_and(tenir_record::actor::is_session_hash)
        })
        .collect();
    names.sort();
    trace.write(
        &format!(
            "substrate/notes-sessions-{}.txt",
            when.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ),
        &format!("{when}: the serving sessions of notes\n{names:#?}\n"),
    );
    Ok(names)
}
