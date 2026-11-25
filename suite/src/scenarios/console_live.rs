// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's console with GitHub's real sign-in and a real model, on the
//! suite's cluster and its local Git host, for a person at a browser: the
//! console's live run, as slack-live is Slack's. It is not part of a full
//! run. It needs a person, and in the environment:
//!
//! - `TENIR_GITHUB_CLIENT_ID` and `TENIR_CONSOLE_CLIENT_SECRET`: the
//!   client ID of the team's own `tenir` GitHub App and a client secret of
//!   it. One of the app's callback addresses is
//!   `http://127.0.0.1:8070/github/callback`.
//! - `TENIR_CONSOLE_REPOSITORY`: the record repository on GitHub that the
//!   app is installed on, such as `https://github.com/acme/record-lab`.
//!   Only someone who can read it gets a session, and what a person does
//!   in their own name is a pull request there.
//! - `TENIR_CONSOLE_PERSON`: the person's GitHub login, whom the charter
//!   of the suite's record names in ops and in growth.
//! - `ANTHROPIC_API_KEY`: the model's key. The agent asks Claude Haiku 5.5.
//!
//! With `TENIR_CONSOLE_LIVE_STANDINS=1` it rehearses instead, with the
//! stand-ins of GitHub's sign-in and of the model, and needs none of those:
//! the machine's Chrome, headless, takes the person's steps.
//!
//! It runs the keeper as the other scenarios do, serves its endpoints, and
//! starts `tenir agent` and `tenir console` beside it, the console at
//! `http://127.0.0.1:8070`. It builds a platform with echo, which runs, and
//! nosy, whose run calls a host outside its reach, so that a decision
//! waits for ops. Then each step waits until a file of its name appears in
//! the suite's work directory, under `console-live/`:
//!
//! 1. `desktop`: on this machine's browser, the person signs in, reads the
//!    home page, asks why nosy waits, starts a run of echo, and has Tenir
//!    prepare a new image of echo, which the scenario builds and names.
//! 2. `own-name`: ops let people act in their own name, and the console
//!    restarts. The person signs in again and holds Tenir in their own
//!    name: a pull request in the record repository on GitHub, which they
//!    close unmerged. A decision of the suite's record cannot be answered
//!    there, since the record repository on GitHub does not hold it.
//! 3. `refused`: someone who cannot read the record repository signs in,
//!    from a private window, and is refused.
//! 4. `phone`: in Safari in the iOS Simulator on this machine, which reaches
//!    its address, the person signs in and reads the home page and echo's
//!    page.
//!
//! What Tenir prepares on the local Git host is closed after each step.
//! The console's and the agent's logs are checked at the end: neither may
//! hold the client secret, the model key or a GitHub token.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_githost::GitHost;
use tenir_githost::local::LocalHost;
use tokio::sync::Mutex;

use super::conflict_reach::nosy;
use super::console::{model, tab_to, until_text};
use super::slack_live::{
    Locked, Running, as_ops, needed, serve, spawn, text_of, tick, token, until_idle,
};
use super::task::{Setup, echo, image_from};
use crate::browser::Browser;
use crate::cluster::Cluster;
use crate::standin_github;

/// Where people open the console, and where GitHub sends them back.
const ADDRESS: &str = "http://127.0.0.1:8070";
const LISTEN: &str = "127.0.0.1:8070";
/// The cause of nosy's decision for ops.
const CAUSE: &str = "reach/growth/nosy";
/// How long the scenario waits for each thing a person does.
const PATIENCE: Duration = Duration::from_secs(45 * 60);
/// The record repository and the app's client ID, as the stand-in of
/// GitHub knows them in a rehearsal.
const STANDIN_REPOSITORY: &str = "https://github.com/acme/record";
const STANDIN_CLIENT_ID: &str = "Iv1.suite-console-live";
/// The person in a rehearsal, and someone who cannot read the record.
const STANDIN_PERSON: &str = "casey";
const OUTSIDER: &str = "mallory";

/// What the run is given: the real things, or the stand-ins.
struct Given {
    client_id: String,
    client_secret: String,
    repository: String,
    person: String,
    model_key: String,
    standins: Option<Standins>,
}

/// GitHub's sign-in and the model, stood in for a rehearsal.
struct Standins {
    github: standin_github::GitHub,
    github_url: String,
    model_url: String,
}

impl Given {
    async fn read() -> anyhow::Result<Self> {
        if std::env::var("TENIR_CONSOLE_LIVE_STANDINS").is_ok_and(|v| v == "1") {
            let client_secret = token()?;
            let (github, github_url) = standin_github::start(&client_secret).await?;
            github.readers(&[STANDIN_PERSON]);
            github.sign_in_as(STANDIN_PERSON);
            let (model_url, _script) = model().await?;
            return Ok(Self {
                client_id: STANDIN_CLIENT_ID.into(),
                client_secret,
                repository: STANDIN_REPOSITORY.into(),
                person: STANDIN_PERSON.into(),
                model_key: "sk-ant-suite-standin".into(),
                standins: Some(Standins {
                    github,
                    github_url,
                    model_url,
                }),
            });
        }
        Ok(Self {
            client_id: needed("TENIR_GITHUB_CLIENT_ID")?,
            client_secret: needed("TENIR_CONSOLE_CLIENT_SECRET")?,
            repository: needed("TENIR_CONSOLE_REPOSITORY")?,
            person: needed("TENIR_CONSOLE_PERSON")?,
            model_key: needed("ANTHROPIC_API_KEY")?,
            standins: None,
        })
    }

    /// The model the agent asks: Anthropic's own, or the stand-in.
    fn engine(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("TENIR_ENGINE_KEY", self.model_key.clone()),
            ("TENIR_ENGINE_PROVIDER", "anthropic".to_owned()),
            ("TENIR_ENGINE_MODEL", "claude-haiku-5-5".to_owned()),
        ];
        if let Some(s) = &self.standins {
            env.push(("TENIR_ENGINE_URL", s.model_url.clone()));
        }
        env
    }

    /// GitHub, where people sign in: GitHub's own, or the stand-in.
    fn github(&self) -> Vec<(&'static str, String)> {
        match &self.standins {
            Some(s) => vec![
                ("TENIR_GITHUB", s.github_url.clone()),
                ("TENIR_GITHUB_API", s.github_url.clone()),
            ],
            None => Vec::new(),
        }
    }
}

/// The charter with the person in ops and in growth.
fn with_person(charter: &str, person: &str) -> anyhow::Result<String> {
    for named in ["  ops: [avery]\n", "    growth: [alice, bob]\n"] {
        ensure!(
            charter.contains(named),
            "the charter does not name {named:?}: {charter}"
        );
    }
    Ok(charter
        .replace("  ops: [avery]\n", &format!("  ops: [avery, {person}]\n"))
        .replace(
            "    growth: [alice, bob]\n",
            &format!("    growth: [alice, bob, {person}]\n"),
        ))
}

/// The charter with the console at its address, with acting in a person's
/// own name on or off.
fn with_console(charter: &str, act_for_people: bool) -> String {
    let without = charter
        .split_once("\nconsole:\n")
        .map_or(charter.to_owned(), |(before, _)| format!("{before}\n"));
    let mut charter = without;
    if !charter.ends_with('\n') {
        charter.push('\n');
    }
    charter.push_str(&format!("console:\n  address: {ADDRESS}\n"));
    if act_for_people {
        charter.push_str("  actForPeople: true\n");
    }
    charter
}

/// Waits until the person says a step is done, the keeper ticking.
async fn until_done(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
    marker: &Path,
    what: &str,
) -> anyhow::Result<()> {
    println!("  >>> {what} Then touch {}", marker.display());
    let started = Instant::now();
    while !marker.exists() {
        ensure!(
            started.elapsed() < PATIENCE,
            "nobody said this was done: {what}"
        );
        tick(setup, lock).await?;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    Ok(())
}

/// Closes what Tenir prepared on the local Git host for the console, so
/// that the keeper goes on.
async fn close_prepared(setup: &Setup<'_>, lock: &Mutex<()>) -> anyhow::Result<()> {
    let _held = lock.lock().await;
    for open in setup.keeper.host.all_open_changes().await? {
        if open.change.branch.starts_with("asked/") {
            setup.keeper.host.close(&open.change)?;
            println!("  closed #{}, {}", open.change.number, open.title);
        }
    }
    Ok(())
}

/// Starts the console, and waits until it answers.
fn console(
    tenir: &str,
    given: &Given,
    keeper_url: &str,
    agent_at: &str,
    work: &Path,
    act_for_people: bool,
) -> anyhow::Result<Running> {
    let log = work.join(if act_for_people {
        "console-acting.log"
    } else {
        "console.log"
    });
    let mut env = vec![
        ("TENIR_CONSOLE_LISTEN", LISTEN.to_owned()),
        ("TENIR_CONSOLE_ADDRESS", ADDRESS.to_owned()),
        ("TENIR_CONSOLE_ACT_FOR_PEOPLE", act_for_people.to_string()),
        ("TENIR_CLUSTER", "lab".to_owned()),
        ("TENIR_REPOSITORY", given.repository.clone()),
        ("TENIR_KEEPER", keeper_url.to_owned()),
        ("TENIR_AGENT", format!("http://{agent_at}")),
        (
            "TENIR_CONSOLE_TOKENS",
            work.join("console-tokens").display().to_string(),
        ),
        ("TENIR_CONSOLE_CLIENT_SECRET", given.client_secret.clone()),
        ("TENIR_GITHUB_CLIENT_ID", given.client_id.clone()),
    ];
    env.extend(given.github());
    spawn(tenir, &["console"], &env, &log)
}

async fn answering() -> anyhow::Result<()> {
    let started = Instant::now();
    while reqwest::get(format!("{ADDRESS}/healthz")).await.is_err() {
        ensure!(
            started.elapsed() < Duration::from_secs(60),
            "the console did not answer at {ADDRESS} within a minute"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

/// Signs the browser in, through whichever GitHub the console names.
async fn sign_in(browser: &mut Browser) -> anyhow::Result<()> {
    browser.open(&format!("{ADDRESS}/")).await?;
    tab_to(browser, "Sign in with GitHub").await?;
    browser.press("Enter", false).await?;
    until_text(browser, "Workloads").await
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let tenir = needed("TENIR_SUITE_TENIR")?;
    let given = Given::read().await?;
    let rehearsal = given.standins.is_some();
    if rehearsal {
        crate::browser::chrome()?;
    }
    std::net::TcpListener::bind(LISTEN)
        .with_context(|| format!("{LISTEN} is taken: the console's callback address needs it"))?;
    let work = PathBuf::from(needed("TENIR_SUITE_WORK")?).join("console-live");
    let _ = std::fs::remove_dir_all(&work);
    for dir in ["console-tokens", "agent-tokens"] {
        std::fs::create_dir_all(work.join(dir))?;
    }

    let mut setup = Setup::start(cluster).await?;
    let lock = Arc::new(Mutex::new(()));

    // The tokens the console, the agent and the keeper know each other by.
    // The client secret goes to the console in its environment only.
    let console_keeper = token()?;
    let console_agent = token()?;
    let agent_token = token()?;
    std::fs::write(work.join("console-tokens/keeper-token"), &console_keeper)?;
    std::fs::write(work.join("console-tokens/agent-token"), &console_agent)?;
    std::fs::write(work.join("agent-tokens/token"), &agent_token)?;
    std::fs::write(work.join("agent-tokens/console-door"), &console_agent)?;

    // The keeper's endpoints for the console, with what it asks to prepare
    // on a local Git host that shares the keeper's lock.
    let callers = tenir_keeper::callers::Callers::new(None, Some(&console_keeper));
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
    let look_url = serve(tenir_keeper::look::router(tenir_keeper::look::Look {
        shared: setup.shared.clone(),
        client: Some(setup.reader.read_only_client()),
        runs: Some(Arc::new(setup.runs.clone())),
        token: Some(tenir_keeper::look::digest(&agent_token)),
    }))
    .await?;

    // The agent, with Claude Haiku 5.5 or the model's stand-in.
    let agent_at = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.local_addr()?.to_string()
    };
    let mut agent_env = vec![
        ("TENIR_AGENT_LISTEN", agent_at.clone()),
        ("TENIR_KEEPER", look_url),
        (
            "TENIR_AGENT_TOKEN_FILE",
            work.join("agent-tokens/token").display().to_string(),
        ),
        (
            "TENIR_AGENT_DOOR_FILE",
            work.join("agent-tokens/no-slack").display().to_string(),
        ),
        (
            "TENIR_AGENT_CONSOLE_DOOR_FILE",
            work.join("agent-tokens/console-door").display().to_string(),
        ),
    ];
    agent_env.extend(given.engine());
    let _agent = spawn(&tenir, &["agent"], &agent_env, &work.join("agent.log"))?;

    // The platform: echo, which runs, and nosy, whose run is refused a host.
    let echo_image = echo()?;
    let nosy_image = nosy()?;
    setup
        .accepted(&[("echo", &echo_image), ("nosy", &nosy_image)])
        .await?;
    setup.check_runs();
    setup.placed("echo").await?;
    setup.placed("nosy").await?;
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

    // Ops name the person in ops and in growth, and the console at its
    // address, with acting in a person's own name off.
    let charter_path = "charter/lab.yaml";
    until_idle(&setup, &lock).await?;
    let charter = with_person(&text_of(&setup.head()?, charter_path)?, &given.person)?;
    as_ops(&setup, &lock, "console-person", charter_path, charter).await?;
    until_idle(&setup, &lock).await?;
    let charter = with_console(&text_of(&setup.head()?, charter_path)?, false);
    as_ops(&setup, &lock, "console", charter_path, charter).await?;
    tick(&setup, &lock).await?;
    let running = console(&tenir, &given, &keeper_url, &agent_at, &work, false)?;
    answering().await?;
    println!(
        "  the console at {ADDRESS}, for {} on {}; the keeper's endpoints at {keeper_url}",
        given.person, given.repository
    );

    let mut browser = if rehearsal {
        Some(Browser::start(1280, 900).await?)
    } else {
        None
    };

    // 1. On a desktop. The new image of echo is made for the person too,
    // who has no image of their own to give.
    let desktop = work.join("desktop");
    let next = image_from(
        "echo-live",
        &echo_image,
        "LABEL dev.tenir.suite=console-live",
    )?;
    if let Some(browser) = browser.as_mut() {
        sign_in(browser).await?;
        let home = browser.text().await?;
        ensure!(
            home.contains("Waiting for you") && home.contains("nosy"),
            "nosy's decision waits for the person: {home}"
        );
        browser
            .open(&format!("{ADDRESS}/workloads/growth/echo"))
            .await?;
        tab_to(browser, "Run now").await?;
        browser.press("Enter", false).await?;
        until_text(browser, "Sent. The run ").await?;
        browser
            .open(&format!("{ADDRESS}/workloads/growth/echo"))
            .await?;
        tab_to(browser, "Change its image").await?;
        browser.press("Enter", false).await?;
        tab_to(browser, "The new image").await?;
        browser.type_text(&next).await?;
        tab_to(browser, "Have Tenir prepare the change").await?;
        browser.press("Enter", false).await?;
        until_text(browser, "in its own name").await?;
        std::fs::write(&desktop, "")?;
    }
    until_done(
        &setup,
        &lock,
        &desktop,
        &format!(
            "On this machine's browser, open {ADDRESS} and sign in with GitHub. Read the home page, \
             ask Tenir why nosy waits, start a run of echo from echo's page or from the answer, and \
             have Tenir prepare a new image of echo: under Change its image, give it {next}."
        ),
    )
    .await?;
    close_prepared(&setup, &lock).await?;

    // 2. Ops let people act in their own name, and the console restarts.
    until_idle(&setup, &lock).await?;
    let charter = with_console(&text_of(&setup.head()?, charter_path)?, true);
    as_ops(
        &setup,
        &lock,
        "console-act-for-people",
        charter_path,
        charter,
    )
    .await?;
    tick(&setup, &lock).await?;
    drop(running);
    let running = console(&tenir, &given, &keeper_url, &agent_at, &work, true)?;
    answering().await?;
    println!("  the console restarted, with acting in a person's own name on");
    let own_name = work.join("own-name");
    if let Some(browser) = browser.as_mut() {
        // The stand-in of GitHub signs people in and no more: what is
        // done in a person's name is proven by the console's own tests.
        sign_in(browser).await?;
        browser.open(&format!("{ADDRESS}/platform")).await?;
        let platform = browser.text().await?;
        ensure!(
            platform.contains("Hold Tenir"),
            "with the switch on, ops may hold Tenir from the platform's page: {platform}"
        );
        std::fs::write(&own_name, "")?;
    }
    until_done(
        &setup,
        &lock,
        &own_name,
        &format!(
            "The console restarted: sign in again. On the Platform page, hold Tenir in your own \
             name, as the page asks once more. It opens a pull request in {}: close it unmerged.",
            given.repository
        ),
    )
    .await?;

    // 3. Someone who cannot read the record.
    let refused = work.join("refused");
    if let (Some(browser), Some(standins)) = (browser.as_mut(), given.standins.as_ref()) {
        browser.open(&format!("{ADDRESS}/")).await?;
        tab_to(browser, "Sign out").await?;
        browser.press("Enter", false).await?;
        until_text(browser, "Sign in with GitHub").await?;
        standins.github.sign_in_as(OUTSIDER);
        tab_to(browser, "Sign in with GitHub").await?;
        browser.press("Enter", false).await?;
        until_text(browser, "cannot read").await?;
        standins.github.sign_in_as(STANDIN_PERSON);
        std::fs::write(&refused, "")?;
    }
    until_done(
        &setup,
        &lock,
        &refused,
        &format!(
            "In a private window, sign in with a GitHub account that cannot read {}. The console \
             refuses it and names the repository.",
            given.repository
        ),
    )
    .await?;

    // 4. On a phone.
    let phone = work.join("phone");
    if let Some(browser) = browser.as_mut() {
        browser.size(390, 844).await?;
        sign_in(browser).await?;
        browser
            .open(&format!("{ADDRESS}/workloads/growth/echo"))
            .await?;
        until_text(browser, "growth/echo").await?;
        let sideways = browser
            .eval("document.scrollingElement.scrollWidth > document.scrollingElement.clientWidth")
            .await?;
        ensure!(
            sideways.as_bool() == Some(false),
            "echo's page scrolls sideways at 390 px"
        );
        std::fs::write(&phone, "")?;
    }
    until_done(
        &setup,
        &lock,
        &phone,
        &format!(
            "In the iOS Simulator on this machine, open Safari at {ADDRESS}, sign in, and read \
             the home page and echo's page."
        ),
    )
    .await?;
    close_prepared(&setup, &lock).await?;
    drop(running);

    // What the console and the agent said hold no secret.
    let mut leaks = Vec::new();
    for log in ["console.log", "console-acting.log", "agent.log"] {
        let text = std::fs::read_to_string(work.join(log)).unwrap_or_default();
        for (what, secret) in [
            ("the client secret", given.client_secret.as_str()),
            ("the model key", given.model_key.as_str()),
        ] {
            if text.contains(secret) {
                leaks.push(format!("{log} holds {what}"));
            }
        }
        for prefix in ["ghu_", "gho_", "ghp_", "github_pat_"] {
            if text.contains(prefix) {
                leaks.push(format!("{log} holds a GitHub token ({prefix})"));
            }
        }
    }
    ensure!(leaks.is_empty(), "{}", leaks.join("; "));
    println!("  the evidence: {}", work.display());
    Ok(())
}
