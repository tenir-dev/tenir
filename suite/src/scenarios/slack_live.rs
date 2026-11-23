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
//! 1. Someone mentions Tenir once in the channel Tenir should live in; the
//!    channel's id is taken from that mention, and ops add it to the
//!    charter.
//! 2. A workload calls a host outside its reach, as in conflict-reach: its
//!    run fails, the channel hears it, and a decision opens for ops.
//! 3. People ask Tenir in the channel, until the file `slack-live/done`
//!    appears in the suite's work directory.
//! 4. Ops answer the decision, the next run passes, and the matter ends in
//!    the channel.
//!
//! What Tenir said is read back from Slack at the end, as the evidence.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, ChangeStatus, Error, Files, GitHost, NewChange, Revision};
use tenir_record::layout::RecordPath;
use tokio::sync::Mutex;

use super::conflict_reach::nosy;
use super::task::Setup;
use crate::cluster::Cluster;

/// The cause of nosy's decision for ops.
const CAUSE: &str = "reach/growth/nosy";

/// How long the scenario waits for each thing a person does.
const PATIENCE: Duration = Duration::from_secs(45 * 60);

/// The local Git host, with one lock that the keeper's ticks and the
/// endpoint that prepares changes share, so that two of them never work in
/// its working copy at once.
struct Locked {
    host: LocalHost,
    lock: Arc<Mutex<()>>,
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
    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        let _held = self.lock.lock().await;
        self.host.comment(change, body).await
    }
}

/// A child process that is stopped when the scenario ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn needed(variable: &str) -> anyhow::Result<String> {
    std::env::var(variable)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("{variable} is not set: the live scenario needs it"))
}

/// A random token, as the pack's Job makes one.
fn token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    let mut random = std::fs::File::open("/dev/urandom")?;
    std::io::Read::read_exact(&mut random, &mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn serve(app: axum::Router) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

fn spawn(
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

    // The keeper's endpoints for the Slack process: its state, its runs, and
    // what Slack asks it to prepare, on a local Git host of its own that
    // shares the keeper's lock.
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
        token: Some(tenir_keeper::look::digest(&slack_token)),
    });
    let keeper_url = serve(
        tenir_keeper::r#loop::app(setup.shared.clone(), Some(Arc::new(setup.runs.clone())))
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
        ],
        &slack_log,
    )?;
    println!("  the keeper's endpoints: {keeper_url}; the agent at {agent_at}");
    println!("  >>> Mention @tenir-dev once in the channel Tenir should live in.");

    // The platform is built while the person mentions Tenir.
    let nosy = nosy()?;
    setup.accepted(&[("nosy", &nosy)]).await?;
    setup.check_runs();
    setup.placed("nosy").await?;

    // 1. The channel, from the mention, into the charter as ops would.
    let started = Instant::now();
    let channel = loop {
        if let Some(channel) = mentioned_channel(&slack_log) {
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
    let record = setup.head()?;
    let charter_path = "charter/lab.yaml";
    let charter = record
        .files
        .get(charter_path)
        .context("the record has no charter for lab")?;
    let mut charter = String::from_utf8_lossy(charter).into_owned();
    if !charter.ends_with('\n') {
        charter.push('\n');
    }
    charter.push_str(&format!("slack:\n  channels: [{channel}]\n"));
    as_ops(&setup, &lock, "slack-channel", charter_path, charter).await?;
    tick(&setup, &lock).await?;

    // 2. A run that calls a host outside its reach.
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
    println!(
        "  >>> The channel has heard of nosy. Ask Tenir there, then touch {}",
        done.display()
    );

    // 3. People ask Tenir, until they say they are done.
    let started = Instant::now();
    while !done.exists() {
        ensure!(
            started.elapsed() < PATIENCE,
            "the channel never said it was done"
        );
        tick(&setup, &lock).await?;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }

    // 4. Ops answer the decision; the next run passes; the matter ends.
    let record = setup.head()?;
    let (id, decision) = record
        .decisions
        .iter()
        .find(|(_, d)| d.cause.starts_with(CAUSE) && d.answer.is_none())
        .context("nosy's decision is no longer open")?;
    let option = decision
        .options
        .iter()
        .find(|o| o.id.as_str().contains("allow"))
        .or_else(|| decision.options.first())
        .context("the decision has no option")?
        .id
        .clone();
    let path = RecordPath::Decision { id: id.clone() }.to_string();
    let text = String::from_utf8_lossy(record.files.get(&path).context("the decision's file")?)
        .into_owned();
    let answered = format!(
        "{}\nanswer: {{ option: {option}, by: aymensegni, at: {} }}\n",
        text.trim_end(),
        tenir_record::values::Timestamp::now()
    );
    as_ops(&setup, &lock, "answer-nosy", &path, answered).await?;
    println!("  ops answered {id}: {option}");
    let started = Instant::now();
    loop {
        tick(&setup, &lock).await?;
        let kept = setup.shared.report().await.workloads.iter().any(|w| {
            w.workload == "growth/nosy" && w.state == tenir_keeper::state::WorkloadState::Kept
        });
        if kept {
            break;
        }
        if started.elapsed() > Duration::from_secs(20 * 60) {
            bail!("growth/nosy is not kept again 20 minutes after ops answered");
        }
        // A run on demand, once the reach has changed, keeps it again.
        let run = setup.run_once("nosy").await?;
        println!(
            "  a run after the answer: exit {}",
            run["result"]["exitCode"]
        );
        if run["result"]["exitCode"] == 0 {
            for _ in 0..6 {
                tick(&setup, &lock).await?;
            }
            break;
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    // The Slack process draws the end at its next rounds.
    tokio::time::sleep(Duration::from_secs(30)).await;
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
async fn tick(setup: &Setup<'_>, lock: &Mutex<()>) -> anyhow::Result<()> {
    let _held = lock.lock().await;
    setup.tick().await?;
    Ok(())
}

/// A change of ops' to one file of the record, merged once the gate passes.
async fn as_ops(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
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
        "aymensegni",
    )?;
    let gate = host.change(&change).await?.gate;
    ensure!(gate == tenir_githost::Gate::Passed, "{branch}: {gate:?}");
    host.merge(&change).await?;
    crate::record::publish(&setup.bare, setup.cluster)?;
    println!("  ops' {branch} merged as #{}", change.number);
    Ok(())
}
