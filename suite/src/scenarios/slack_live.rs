// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir in a real Slack workspace, with a real model, on the suite's
//! cluster and its local Git host. It is not part of the suite's run of
//! every scenario: it needs a person in the channel, and the team's own
//! Slack app's two tokens and a model key in the environment
//! (`TENIR_SLACK_BOT_TOKEN`, `TENIR_SLACK_APP_TOKEN`, `ANTHROPIC_API_KEY`).
//!
//! It runs the keeper as the other scenarios do, serves its endpoints, and
//! starts `tenir agent` and `tenir slack` beside it. Then:
//!
//! 1. Someone mentions Tenir once in the channel Tenir should live in, and
//!    the channel's id is taken from that mention. A run that names the
//!    channel in `TENIR_SLACK_CHANNEL` waits for no mention, and for nobody
//!    in step 3.
//! 2. A workload calls a host outside its reach, as in conflict-reach: its
//!    run fails, and a decision opens for ops. Then ops add the channel to
//!    the charter, and the channel hears of it. `TENIR_SLACK_LEDGER_FROM`
//!    hands over the ledger of an earlier run: its message about the same
//!    matter is changed in place rather than posted again.
//! 3. People ask Tenir in the channel why nosy fails, and ask it for a run
//!    and for a change, until the file `slack-live/done` appears in the
//!    suite's work directory.
//! 4. What Tenir prepared on the local Git host for the channel is closed.
//!    Ops add the host to growth's reach, and growth names it in nosy's.
//!    Tenir places nosy again, a run keeps the promise, and the matter ends
//!    in the channel: its message shows the end, and one line says so.
//!    Then Tenir withdraws ops' decision, which no longer stands, and the
//!    message shows that too.
//! 5. With `TENIR_GITHUB_CLIENT_ID` and `TENIR_SLACK_REPOSITORY`, the
//!    address of a record repository on GitHub, ops then let Tenir act for
//!    people, and the person asks it for a declaration in their own name in
//!    that repository, until the file `slack-live/signed` appears.
//!
//! People change the record only while Tenir has nothing under way: the
//! local Git host judges a change against main as it is at that moment, so
//! a change merged beside one of Tenir's would leave Tenir's behind.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, ChangeStatus, Error, Files, GitHost, NewChange, Revision};
use tenir_record::layout::RecordPath;
use tokio::sync::Mutex;

use super::conflict_reach::{self, nosy};
use super::task::Setup;
use crate::cluster::Cluster;

/// The cause of nosy's decision for ops.
const CAUSE: &str = "reach/growth/nosy";

/// How long the scenario waits for each thing a person does.
const PATIENCE: Duration = Duration::from_secs(45 * 60);

/// The local Git host, with one lock that the keeper's ticks and the
/// endpoint that prepares changes share, so that two of them never work in
/// its working copy at once.
pub(super) struct Locked {
    pub(super) host: LocalHost,
    pub(super) lock: Arc<Mutex<()>>,
}

impl GitHost for Locked {
    async fn head(&self) -> Result<Revision, Error> {
        let _held = self.lock.lock().await;
        self.host.head().await
    }
    async fn open_change(&self, change: NewChange) -> Result<ChangeRef, Error> {
        let _held = self.lock.lock().await;
        self.host.open_change(change).await
    }
    async fn push_to_change(&self, change: &ChangeRef, files: Files) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.push_to_change(change, files).await
    }
    async fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.rebuild_change(on, head, change).await
    }
    async fn behind(&self, head: &Revision) -> Result<bool, Error> {
        let _held = self.lock.lock().await;
        self.host.behind(head).await
    }
    async fn made_on_main(&self, change: &ChangeStatus) -> Result<Option<bool>, Error> {
        let _held = self.lock.lock().await;
        self.host.made_on_main(change).await
    }
    async fn change(&self, change: &ChangeRef) -> Result<ChangeStatus, Error> {
        let _held = self.lock.lock().await;
        self.host.change(change).await
    }
    async fn find_change(&self, branch: &str) -> Result<Option<ChangeStatus>, Error> {
        let _held = self.lock.lock().await;
        self.host.find_change(branch).await
    }
    async fn has_branch(&self, branch: &str) -> Result<bool, Error> {
        let _held = self.lock.lock().await;
        self.host.has_branch(branch).await
    }
    async fn delete_branch(&self, branch: &str) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.delete_branch(branch).await
    }
    async fn open_changes(&self, under: &RecordPath) -> Result<Vec<ChangeStatus>, Error> {
        let _held = self.lock.lock().await;
        self.host.open_changes(under).await
    }
    async fn all_open_changes(&self) -> Result<Vec<ChangeStatus>, Error> {
        let _held = self.lock.lock().await;
        self.host.all_open_changes().await
    }
    async fn comments(&self, change: &ChangeRef) -> Result<Vec<tenir_githost::Comment>, Error> {
        let _held = self.lock.lock().await;
        self.host.comments(change).await
    }
    async fn merge(&self, change: &ChangeRef) -> Result<Revision, Error> {
        let _held = self.lock.lock().await;
        self.host.merge(change).await
    }
    async fn close_change(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.close_change(change).await
    }
    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.comment(change, body).await
    }
    async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.run_gate(change).await
    }
}

/// A child process that is stopped when the scenario ends.
pub(super) struct Running(pub(super) Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn needed(variable: &str) -> anyhow::Result<String> {
    std::env::var(variable)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("{variable} is not set: the live scenario needs it"))
}

/// A random token, as the pack's Job makes one.
pub(super) fn token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    let mut random = std::fs::File::open("/dev/urandom")?;
    std::io::Read::read_exact(&mut random, &mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(super) async fn serve(app: axum::Router) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

pub(super) fn spawn(
    binary: &str,
    args: &[&str],
    env: &[(&str, String)],
    log: &Path,
) -> anyhow::Result<Running> {
    let out = std::fs::File::create(log)?;
    let child = Command::new(binary)
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .with_context(|| format!("starting {binary} {}", args.join(" ")))?;
    Ok(Running(child))
}

/// The channel of the first mention where the charter names none, from the
/// Slack process's log.
fn mentioned_channel(log: &Path) -> Option<String> {
    let text = std::fs::read_to_string(log).ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("tenir slack: a mention in the channel ")?
            .split(',')
            .next()
            .map(str::to_owned)
    })
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let bot = needed("TENIR_SLACK_BOT_TOKEN")?;
    let app = needed("TENIR_SLACK_APP_TOKEN")?;
    let model_key = needed("ANTHROPIC_API_KEY")?;
    let tenir = needed("TENIR_SUITE_TENIR")?;
    let work = PathBuf::from(needed("TENIR_SUITE_WORK")?).join("slack-live");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("slack-tokens"))?;
    std::fs::create_dir_all(work.join("agent-tokens"))?;
    let done = work.join("done");
    let signed = work.join("signed");
    let people = match (
        std::env::var("TENIR_GITHUB_CLIENT_ID")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        std::env::var("TENIR_SLACK_REPOSITORY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
    ) {
        (Some(client), Some(repository)) => Some((client, repository)),
        (None, None) => None,
        _ => anyhow::bail!(
            "acting for people needs both TENIR_GITHUB_CLIENT_ID and TENIR_SLACK_REPOSITORY"
        ),
    };
    if let Ok(from) = std::env::var("TENIR_SLACK_LEDGER_FROM") {
        std::fs::copy(&from, work.join("ledger.json"))
            .with_context(|| format!("the ledger to hand over, {from}"))?;
    }
    let given = std::env::var("TENIR_SLACK_CHANNEL")
        .ok()
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());

    let mut setup = Setup::start(cluster).await?;
    let lock = Arc::new(Mutex::new(()));

    // The tokens the three processes know each other by.
    let agent_token = token()?;
    let door = token()?;
    let slack_token = token()?;
    std::fs::write(work.join("agent-tokens/token"), &agent_token)?;
    std::fs::write(work.join("agent-tokens/door"), &door)?;
    std::fs::write(work.join("slack-tokens/keeper-token"), &slack_token)?;
    std::fs::write(work.join("slack-tokens/agent-token"), &door)?;

    // The keeper's endpoints for the Slack process: its state, its runs, its
    // matters, and what Slack asks it to prepare, on a local Git host of its
    // own that shares the keeper's lock.
    let callers = tenir_keeper::callers::Callers::new(Some(&slack_token), None);
    let desk = Arc::new(tenir_keeper::asked::Desk {
        host: Locked {
            host: LocalHost::open(
                setup.dir.path(),
                "tenir[bot]",
                crate::record::identity(),
                crate::record::gate(),
            )?,
            lock: lock.clone(),
        },
        shared: setup.shared.clone(),
        record_url: None,
        callers: callers.clone(),
    });
    let keeper_url = serve(
        tenir_keeper::r#loop::app_with(
            setup.shared.clone(),
            Some(Arc::new(setup.runs.clone())),
            callers,
        )
        .merge(tenir_keeper::asked::router(desk)),
    )
    .await?;
    // And the agent's questions.
    let look_url = serve(tenir_keeper::look::router(tenir_keeper::look::Look {
        shared: setup.shared.clone(),
        client: Some(setup.reader.read_only_client()),
        runs: Some(Arc::new(setup.runs.clone())),
        token: Some(tenir_keeper::look::digest(&agent_token)),
    }))
    .await?;

    let agent_at = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.local_addr()?
    };
    let _agent = spawn(
        &tenir,
        &["agent"],
        &[
            ("TENIR_AGENT_LISTEN", agent_at.to_string()),
            ("TENIR_KEEPER", look_url.clone()),
            (
                "TENIR_AGENT_TOKEN_FILE",
                work.join("agent-tokens/token").display().to_string(),
            ),
            (
                "TENIR_AGENT_DOOR_FILE",
                work.join("agent-tokens/door").display().to_string(),
            ),
            ("TENIR_ENGINE_KEY", model_key),
            ("TENIR_ENGINE_PROVIDER", "anthropic".into()),
            ("TENIR_ENGINE_MODEL", "claude-haiku-5-5".into()),
        ],
        &work.join("agent.log"),
    )?;
    let slack_log = work.join("slack.log");
    let _slack = spawn(
        &tenir,
        &["slack"],
        &[
            ("TENIR_SLACK_BOT_TOKEN", bot),
            ("TENIR_SLACK_APP_TOKEN", app),
            ("TENIR_KEEPER", keeper_url.clone()),
            ("TENIR_AGENT", format!("http://{agent_at}")),
            (
                "TENIR_SLACK_TOKENS",
                work.join("slack-tokens").display().to_string(),
            ),
            (
                "TENIR_SLACK_LEDGER",
                work.join("ledger.json").display().to_string(),
            ),
            ("TENIR_SLACK_SECONDS", "5".into()),
        ]
        .into_iter()
        .chain(people.iter().flat_map(|(client, repository)| {
            [
                ("TENIR_GITHUB_CLIENT_ID", client.clone()),
                ("TENIR_REPOSITORY", repository.clone()),
            ]
        }))
        .collect::<Vec<_>>(),
        &slack_log,
    )?;
    println!("  the keeper's endpoints: {keeper_url}; the agent at {agent_at}");
    if given.is_none() {
        println!("  >>> Mention @tenir-dev once in the channel Tenir should live in.");
    }

    // The platform is built while the person mentions Tenir.
    let nosy = nosy()?;
    setup.accepted(&[("nosy", &nosy)]).await?;
    setup.check_runs();
    setup.placed("nosy").await?;

    // 1. The channel, from the mention.
    let started = Instant::now();
    let channel = loop {
        if let Some(channel) = given.clone().or_else(|| mentioned_channel(&slack_log)) {
            break channel;
        }
        ensure!(
            started.elapsed() < PATIENCE,
            "nobody mentioned Tenir in a channel; the Slack process said: {}",
            std::fs::read_to_string(&slack_log).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    println!("  the channel: {channel}");

    // 2. A run that calls a host outside its reach, and ops' decision.
    let first = setup.run_once("nosy").await?;
    println!(
        "  {} {}: exit {}",
        first["job"].as_str().unwrap_or_default(),
        first["state"].as_str().unwrap_or_default(),
        first["result"]["exitCode"]
    );
    setup
        .until(
            "ops' decision about nosy's reach",
            Duration::from_secs(900),
            |_| Ok(!setup.open_decisions(CAUSE)?.is_empty()),
        )
        .await?;
    // Ops add the channel to the charter, and the channel hears of nosy.
    let charter_path = "charter/lab.yaml";
    until_idle(&setup, &lock).await?;
    let mut charter = text_of(&setup.head()?, charter_path)?;
    if !charter.ends_with('\n') {
        charter.push('\n');
    }
    charter.push_str(&format!("slack:\n  channels: [{channel}]\n"));
    as_ops(&setup, &lock, "slack-channel", charter_path, charter).await?;
    tick(&setup, &lock).await?;

    // 3. People ask Tenir, until they say they are done.
    if given.is_none() {
        println!(
            "  >>> The channel has heard of nosy. Ask Tenir there why it fails, ask it for a run and for a change, then touch {}",
            done.display()
        );
    } else {
        std::fs::write(&done, "")?;
    }
    let started = Instant::now();
    while !done.exists() {
        ensure!(
            started.elapsed() < PATIENCE,
            "the channel never said it was done"
        );
        tick(&setup, &lock).await?;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }

    // 4. What Tenir prepared for the channel is closed first: a change of
    // ops' would leave it behind main.
    {
        let _held = lock.lock().await;
        for open in setup.keeper.host.all_open_changes().await? {
            if open.change.branch.starts_with("slack/") {
                setup.keeper.host.close(&open.change)?;
                println!("  closed #{}, {}", open.change.number, open.title);
            }
        }
    }
    let id = setup
        .head()?
        .decisions
        .iter()
        .find(|(_, d)| d.cause.starts_with(CAUSE) && d.is_open())
        .map(|(id, _)| id.clone())
        .context("nosy's decision is no longer open")?;

    // Ops add the host to growth's reach, and growth names it in nosy's: a
    // new version of nosy, which Tenir places.
    until_idle(&setup, &lock).await?;
    let widened = conflict_reach::with_growth_host(&text_of(&setup.head()?, charter_path)?)?;
    as_ops(
        &setup,
        &lock,
        "growth-reaches-example-com",
        charter_path,
        widened,
    )
    .await?;
    let workload_path = "workloads/growth/nosy/workload.yaml";
    until_idle(&setup, &lock).await?;
    let named = conflict_reach::with_nosy_host(&text_of(&setup.head()?, workload_path)?)?;
    as_person(
        &setup,
        &lock,
        "alice",
        "nosy-reaches-example-com",
        workload_path,
        named,
    )
    .await?;
    let started = Instant::now();
    while !conflict_reach::placed_with_host(&setup.head()?) {
        ensure!(
            started.elapsed() < Duration::from_secs(20 * 60),
            "Tenir did not place nosy with example.com in its reach within 20 minutes"
        );
        tick(&setup, &lock).await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    println!("  nosy is placed with example.com in its reach");

    // Runs on demand, until one keeps the promise.
    let started = Instant::now();
    loop {
        let run = setup.run_once("nosy").await?;
        println!(
            "  {}: exit {}",
            run["job"].as_str().unwrap_or_default(),
            run["result"]["exitCode"]
        );
        if run["result"]["exitCode"] == 0 {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20 * 60),
            "no run of nosy kept its promise within 20 minutes of its placement"
        );
        tokio::time::sleep(Duration::from_secs(20)).await;
    }

    // The keeper ends the matter, and the Slack process draws the end at
    // its next rounds: the message shows it, and one line says so.
    let ledger = work.join("ledger.json");
    let started = Instant::now();
    while !ended_in_channel(&ledger)? {
        ensure!(
            started.elapsed() < Duration::from_secs(5 * 60),
            "the channel did not hear of nosy's end within 5 minutes"
        );
        tick(&setup, &lock).await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    println!("  the channel heard that growth/nosy is kept again");

    // The question no longer stands: Tenir withdraws it, and the message
    // that ended shows it.
    let started = Instant::now();
    while setup.head()?.decisions[&id].withdrawn.is_none() || !shows_withdrawn(&ledger)? {
        ensure!(
            started.elapsed() < Duration::from_secs(10 * 60),
            "nosy's decision was not withdrawn, or its message does not show it, within 10 minutes"
        );
        tick(&setup, &lock).await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let why = setup.head()?.decisions[&id]
        .withdrawn
        .clone()
        .map(|w| w.why)
        .unwrap_or_default();
    println!("  Tenir withdrew {id}: {why}");

    // 5. Ops let Tenir act for people, and the person asks for a
    // declaration in their own name.
    if people.is_some() {
        until_idle(&setup, &lock).await?;
        let charter = text_of(&setup.head()?, charter_path)?;
        let named = format!("slack:\n  channels: [{channel}]\n");
        ensure!(
            charter.contains(&named),
            "the charter's slack entry: {charter}"
        );
        let on = charter.replace(&named, &format!("{named}  actForPeople: true\n"));
        as_ops(&setup, &lock, "slack-act-for-people", charter_path, on).await?;
        println!(
            "  >>> Tenir may act in your name. Ask it in the channel to declare an image in your name, sign in when it asks, close the pull request it opens, then touch {}",
            signed.display()
        );
        let started = Instant::now();
        while !signed.exists() {
            ensure!(
                started.elapsed() < PATIENCE,
                "nobody said the declaration was done"
            );
            tick(&setup, &lock).await?;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }
    std::fs::copy(
        work.join("ledger.json"),
        work.join("ledger-at-the-end.json"),
    )
    .ok();
    println!("  the evidence: {}", work.display());
    println!(
        "  the Slack process said: {}",
        std::fs::read_to_string(&slack_log)
            .unwrap_or_default()
            .trim()
    );
    println!(
        "  the agent said: {}",
        std::fs::read_to_string(work.join("agent.log"))
            .unwrap_or_default()
            .trim()
    );
    Ok(())
}

/// One tick of the keeper, under the lock, with the record it read kept for
/// the endpoints.
pub(super) async fn tick(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
) -> anyhow::Result<tenir_keeper::Status> {
    let _held = lock.lock().await;
    setup.tick().await
}

/// Ticks until the keeper has nothing under way, so that a person's change
/// does not merge beside one of Tenir's.
pub(super) async fn until_idle(setup: &Setup<'_>, lock: &Mutex<()>) -> anyhow::Result<()> {
    let started = Instant::now();
    loop {
        let status = tick(setup, lock).await?;
        if matches!(status, tenir_keeper::Status::Idle { .. }) {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(15 * 60),
            "the keeper still had something under way after 15 minutes: {status:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// A change of ops' to one file of the record, merged once the gate passes.
pub(super) async fn as_ops(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
    branch: &str,
    path: &str,
    text: String,
) -> anyhow::Result<()> {
    as_person(setup, lock, "avery", branch, path, text).await
}

/// A change of `login`'s to one file of the record, merged once the gate
/// passes; ops approve what waits for them.
pub(super) async fn as_person(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
    login: &str,
    branch: &str,
    path: &str,
    text: String,
) -> anyhow::Result<()> {
    let _held = lock.lock().await;
    let host = &setup.keeper.host;
    let change = host.open_change_as(
        NewChange {
            branch: branch.into(),
            title: branch.into(),
            body: String::new(),
            files: [(path.to_owned(), Some(text.into_bytes()))].into(),
        },
        login,
    )?;
    if host.change(&change).await?.gate == tenir_githost::Gate::Pending {
        host.approve(&change, "avery")?;
    }
    let gate = host.change(&change).await?.gate;
    ensure!(gate == tenir_githost::Gate::Passed, "{branch}: {gate:?}");
    host.merge(&change).await?;
    crate::record::publish(&setup.bare, setup.cluster)?;
    println!("  {login}'s {branch} merged as #{}", change.number);
    Ok(())
}

/// A file of the record, as text.
pub(super) fn text_of(record: &tenir_record::Snapshot, path: &str) -> anyhow::Result<String> {
    let bytes = record
        .files
        .get(path)
        .with_context(|| format!("the record has no {path}"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// Whether the Slack process's ledger shows nosy's ended matter with its
/// decision withdrawn.
fn shows_withdrawn(ledger: &Path) -> anyhow::Result<bool> {
    let Ok(text) = std::fs::read_to_string(ledger) else {
        return Ok(false);
    };
    let ledger: serde_json::Value = serde_json::from_str(&text)?;
    Ok(ledger["matters"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, entry)| {
            entry["matter"]["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("unmet/growth/nosy/"))
                && entry["matter"]["asked"]["withdrawn"].is_string()
        }))
}

/// Whether the Slack process's ledger shows nosy's matter kept again, with
/// the channel told.
fn ended_in_channel(ledger: &Path) -> anyhow::Result<bool> {
    let Ok(text) = std::fs::read_to_string(ledger) else {
        return Ok(false);
    };
    let ledger: serde_json::Value = serde_json::from_str(&text)?;
    Ok(ledger["matters"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, entry)| {
            entry["matter"]["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("unmet/growth/nosy/"))
                && entry["matter"]["ended"]["outcome"] == "kept-again"
                && entry["told"] == true
                && entry["endedAt"].is_string()
        }))
}
