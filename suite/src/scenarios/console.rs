// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's console on the suite's cluster, set up as its guide says, with
//! stand-ins where the guide names GitHub and a model. The charter names
//! the console at an address on this machine, as a port-forward gives one.
//! The keeper runs as the other scenarios run it and serves its endpoints,
//! `tenir agent` answers with the engine's stand-in of Anthropic's API, and
//! `tenir console` signs people in through a stand-in of GitHub's sign-in.
//! The Chrome of this machine, headless, is the person at the browser
//! (`TENIR_SUITE_CHROME` names another):
//!
//! 1. alice signs in by keyboard before anything is built. Every page is
//!    walked by keyboard while it is empty, and again once echo has a run
//!    and a change: the skip link first, every stop named and on screen,
//!    and no trap. Each
//!    page's accessibility tree names every control and image, has one
//!    main landmark, and its headings start at 1 and skip no level. At 390
//!    px wide, and there at twice the text size, no page scrolls sideways.
//! 2. On echo's page she asks Tenir about it, in the panel beside the
//!    page, which covers none of it. The answer says where its facts come
//!    from and offers a run, which she starts from its button; the run
//!    ends, and its log opens.
//! 3. She has Tenir prepare a new image of echo. The page that follows the
//!    pull request takes its address and says that it is open.
//! 4. She signs out. mallory, who cannot read the record, is refused, and
//!    the page names the repository.
//! 5. Ops remove the console from the charter and it stops. A run goes on
//!    without it, and the CLI works.
//!
//! Each page's text and a picture of it at each width stay in the suite's
//! work directory, under `console/`, for the review by eye that a scan and
//! a keyboard walk cannot do.
//!
//! A full run of the suite leaves it out, since it needs Chrome. A
//! release's acceptance run names it after the live tests.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tenir_engine::standin::{Script, Turn};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, GitHost};
use tokio::sync::Mutex;

use super::slack_live::{Locked, as_ops, needed, serve, spawn, text_of, tick, token, until_idle};
use super::task::{Setup, echo, image_from, tenir};
use crate::browser::Browser;
use crate::cluster::Cluster;
use crate::standin_github;

/// The record repository, as the console names it to GitHub's stand-in.
const REPOSITORY: &str = "https://github.com/acme/record";
/// The `tenir` app's client ID, as the stand-in knows it.
const CLIENT_ID: &str = "Iv1.suite-console";
/// How long a page has to show what it should.
const PATIENCE: Duration = Duration::from_secs(60);
/// The widths the pages are read at: a desktop's, and a phone's.
const WIDE: (u32, u32) = (1280, 900);
const NARROW: (u32, u32) = (390, 844);

/// The model's stand-in, as Anthropic's Messages API: a look at the
/// keeper's state, then an answer that offers a run of echo.
pub(super) async fn model() -> anyhow::Result<(String, Script)> {
    let script = Script {
        turns: vec![
            Turn::Tool {
                name: "state".into(),
                input: json!({}),
            },
            Turn::Text(
                json!({
                    "text": "echo runs when someone asks for a run; nothing of it waits now. A run shows how it ends.",
                    "sources": ["the keeper's state"],
                    "request": { "kind": "run", "workload": "growth/echo" },
                })
                .to_string(),
            ),
        ],
        ..Script::default()
    };
    let answering = script.clone();
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(move |body: axum::Json<Value>| {
            let script = answering.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    script.answer(&body.0),
                )
            }
        }),
    );
    Ok((serve(app).await?, script))
}

/// A port on this machine that nothing listens on now.
fn free_port() -> anyhow::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

/// What has the focus: its tag, its name as a person hears it, whether it
/// is on screen, and where a link leads.
async fn focused(browser: &mut Browser) -> anyhow::Result<Value> {
    browser
        .eval(
            r#"(() => {
  const e = document.activeElement;
  if (!e || e === document.body || e === document.documentElement) return null;
  const by = e.getAttribute("aria-labelledby");
  const labelled = by ? by.split(" ").map((id) => (document.getElementById(id) || {}).innerText || "").join(" ") : "";
  const label = e.labels && e.labels[0] ? e.labels[0].innerText : "";
  const name = (e.getAttribute("aria-label") || labelled || label || e.innerText || e.value || e.getAttribute("title") || "").trim().replace(/\s+/g, " ");
  const r = e.getBoundingClientRect();
  return { tag: e.tagName.toLowerCase(), name, seen: r.width > 0 && r.height > 0, href: e.getAttribute("href") || "" };
})()"#,
        )
        .await
}

/// The stops of a page just opened, in the order Tab reaches them, until
/// the focus leaves the page or comes back to the first.
async fn walk(browser: &mut Browser) -> anyhow::Result<Vec<Value>> {
    let mut stops: Vec<Value> = Vec::new();
    for _ in 0..400 {
        browser.press("Tab", false).await?;
        let here = focused(browser).await?;
        if here.is_null() || stops.first() == Some(&here) {
            return Ok(stops);
        }
        stops.push(here);
    }
    bail!("Tab went on past 400 stops: a trap")
}

/// What a keyboard walk finds wrong on a page.
fn walked_faults(page: &str, stops: &[Value]) -> Vec<String> {
    let mut faults = Vec::new();
    match stops.first() {
        Some(first) if first["name"] == "Skip to the page" => {}
        Some(first) => faults.push(format!(
            "{page}: the first stop is {first}, not the skip link"
        )),
        None => faults.push(format!("{page}: Tab reaches nothing")),
    }
    for stop in stops {
        if stop["name"].as_str().unwrap_or_default().is_empty() {
            faults.push(format!("{page}: a stop with no name: {stop}"));
        }
        if stop["seen"] != true {
            faults.push(format!("{page}: a stop that is not on screen: {stop}"));
        }
    }
    faults
}

/// What the accessibility tree of the page shows wrong: a control or an
/// image with no name, not one main landmark, headings that do not start
/// at 1 or skip a level, and a page with no language or title.
async fn scanned_faults(browser: &mut Browser, page: &str) -> anyhow::Result<Vec<String>> {
    const NAMED: &[&str] = &[
        "button",
        "link",
        "textbox",
        "searchbox",
        "combobox",
        "checkbox",
        "radio",
        "img",
        "image",
        "listbox",
        "slider",
        "switch",
        "tab",
        "menuitem",
        "dialog",
    ];
    let mut faults = Vec::new();
    let mut mains = 0;
    let mut levels = Vec::new();
    for node in browser.tree().await? {
        if node["ignored"] == true {
            continue;
        }
        let role = node["role"]["value"].as_str().unwrap_or_default();
        let name = node["name"]["value"].as_str().unwrap_or_default().trim();
        if NAMED.contains(&role) && name.is_empty() {
            faults.push(format!("{page}: a {role} with no name"));
        }
        if role == "main" {
            mains += 1;
        }
        if role == "heading" {
            let level = node["properties"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == "level")
                .and_then(|p| p["value"]["value"].as_u64())
                .unwrap_or(0);
            levels.push(level);
        }
    }
    if mains != 1 {
        faults.push(format!("{page}: {mains} main landmarks"));
    }
    if levels.first().is_some_and(|l| *l != 1) {
        faults.push(format!(
            "{page}: the first heading is of level {}",
            levels[0]
        ));
    }
    for pair in levels.windows(2) {
        if pair[1] > pair[0] + 1 {
            faults.push(format!(
                "{page}: a heading of level {} after one of level {}",
                pair[1], pair[0]
            ));
        }
    }
    let lang = browser.eval("document.documentElement.lang").await?;
    if lang.as_str().unwrap_or_default().is_empty() {
        faults.push(format!("{page}: no language"));
    }
    let title = browser.eval("document.title").await?;
    if title.as_str().unwrap_or_default().trim().is_empty() {
        faults.push(format!("{page}: no title"));
    }
    Ok(faults)
}

/// Whether the page scrolls sideways.
async fn sideways(browser: &mut Browser) -> anyhow::Result<bool> {
    Ok(browser
        .eval("document.documentElement.scrollWidth > document.documentElement.clientWidth + 1")
        .await?
        == json!(true))
}

/// Tabs on from where the focus is to the control whose name starts with
/// `name`, as a person reaches it by keyboard.
pub(super) async fn tab_to(browser: &mut Browser, name: &str) -> anyhow::Result<()> {
    for _ in 0..400 {
        browser.press("Tab", false).await?;
        let here = focused(browser).await?;
        if here["name"].as_str().is_some_and(|n| n.starts_with(name)) {
            return Ok(());
        }
    }
    bail!("Tab never reached a control named {name:?}")
}

/// Waits until the page shows `text`.
pub(super) async fn until_text(browser: &mut Browser, text: &str) -> anyhow::Result<()> {
    let expression = format!(
        "document.readyState === 'complete' && document.body.innerText.includes({})",
        json!(text)
    );
    let what = format!("the page to say {text:?}");
    if browser.until(&what, &expression, PATIENCE).await.is_ok() {
        return Ok(());
    }
    let now = browser.text().await.unwrap_or_default();
    bail!(
        "{what}: not within {}s; at {}, it says: {now}",
        PATIENCE.as_secs(),
        path(browser).await.unwrap_or_default()
    )
}

/// Where the browser is.
async fn path(browser: &mut Browser) -> anyhow::Result<String> {
    Ok(browser
        .eval("window.location.pathname + window.location.search")
        .await?
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

/// The evidence of one page at one width: its text and its picture.
async fn keep(browser: &mut Browser, dir: &Path, name: &str) -> anyhow::Result<()> {
    std::fs::write(dir.join(format!("{name}.txt")), browser.text().await?)?;
    browser.shot(&dir.join(format!("{name}.png"))).await
}

/// A file name for a page's path.
fn named(page: &str) -> String {
    let name: String = page
        .trim_start_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if name.is_empty() { "home".into() } else { name }
}

/// How a page is read: its window's width and height, the default text
/// size, and a name for its evidence.
type Reading = (u32, u32, u32, &'static str);

const EVERY_WAY: &[Reading] = &[
    (WIDE.0, WIDE.1, 16, "wide"),
    (NARROW.0, NARROW.1, 16, "narrow"),
    (NARROW.0, NARROW.1, 32, "narrow-twice-the-text"),
];

/// The pages, each walked and scanned in each way; what it found wrong.
/// Their evidence is named after `when`.
async fn read_pages(
    browser: &mut Browser,
    console: &str,
    pages: &[String],
    evidence: &Path,
    when: &str,
) -> anyhow::Result<Vec<String>> {
    let mut faults = Vec::new();
    for (width, height, text, how) in EVERY_WAY.iter().copied() {
        browser.size(width, height).await?;
        browser.text_size(text).await?;
        for page in pages {
            browser.open(&format!("{console}{page}")).await?;
            let at = format!("{page} ({when}, {how})");
            let stops = walk(browser).await?;
            faults.extend(walked_faults(&at, &stops));
            browser.open(&format!("{console}{page}")).await?;
            faults.extend(scanned_faults(browser, &at).await?);
            if sideways(browser).await? {
                faults.push(format!("{at}: the page scrolls sideways"));
            }
            keep(browser, evidence, &format!("{when}-{}-{how}", named(page))).await?;
            println!("  {at}: {} stops", stops.len());
        }
    }
    browser.size(WIDE.0, WIDE.1).await?;
    browser.text_size(16).await?;
    Ok(faults)
}

/// Ticks under the lock until the run `job` of echo has ended.
async fn ended(
    setup: &Setup<'_>,
    lock: &Mutex<()>,
    job: &str,
) -> anyhow::Result<serde_json::Value> {
    let started = Instant::now();
    loop {
        tick(setup, lock).await?;
        if let Some(run) = setup
            .runs_of("growth/echo")?
            .into_iter()
            .find(|r| r["job"] == job && r["state"] != "running" && !r["result"].is_null())
        {
            return Ok(run);
        }
        ensure!(
            started.elapsed() < Duration::from_secs(900),
            "the run {job} did not end within 15 minutes"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// The first link on the page whose address starts with `prefix`.
async fn first_link(browser: &mut Browser, prefix: &str) -> anyhow::Result<Option<String>> {
    let expression = format!(
        "(() => {{ const a = document.querySelector('main a[href^=\"' + {} + '\"]'); return a ? a.getAttribute('href') : null; }})()",
        json!(prefix)
    );
    Ok(browser.eval(&expression).await?.as_str().map(str::to_owned))
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let tenir_binary = needed("TENIR_SUITE_TENIR")?;
    crate::browser::chrome()?;
    let work = PathBuf::from(needed("TENIR_SUITE_WORK")?).join("console");
    let _ = std::fs::remove_dir_all(&work);
    let evidence = work.join("pages");
    for dir in ["console-tokens", "agent-tokens", "pages"] {
        std::fs::create_dir_all(work.join(dir))?;
    }

    let mut setup = Setup::start(cluster).await?;
    let lock = Arc::new(Mutex::new(()));

    // The tokens the console, the agent and the keeper know each other by,
    // as the Job tenir-chat-tokens makes them, and the app's client secret,
    // as ops put it into the Secret tenir-console.
    let client_secret = token()?;
    let console_keeper = token()?;
    let console_agent = token()?;
    let agent_token = token()?;
    std::fs::write(work.join("console-tokens/client-secret"), &client_secret)?;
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

    // The agent, with the model's stand-in.
    let (model_url, script) = model().await?;
    let agent_at = format!("127.0.0.1:{}", free_port()?);
    let _agent = spawn(
        &tenir_binary,
        &["agent"],
        &[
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
            ("TENIR_ENGINE_KEY", "sk-ant-suite-standin".into()),
            ("TENIR_ENGINE_PROVIDER", "anthropic".into()),
            ("TENIR_ENGINE_URL", model_url),
            ("TENIR_ENGINE_MODEL", "claude-haiku-5-5".into()),
        ],
        &work.join("agent.log"),
    )?;

    // GitHub's sign-in, where alice and avery can read the record and
    // mallory cannot.
    let (github, github_url) = standin_github::start(&client_secret).await?;
    github.readers(&["alice", "avery"]);
    github.sign_in_as("alice");

    // 1. Ops name the console in the charter, at this machine's address.
    let port = free_port()?;
    let console = format!("http://127.0.0.1:{port}");
    let charter_path = "charter/lab.yaml";
    until_idle(&setup, &lock).await?;
    let without = text_of(&setup.head()?, charter_path)?;
    let mut charter = without.clone();
    if !charter.ends_with('\n') {
        charter.push('\n');
    }
    charter.push_str(&format!("console:\n  address: {console}\n"));
    as_ops(&setup, &lock, "console", charter_path, charter).await?;
    tick(&setup, &lock).await?;
    let console_log = work.join("console.log");
    let running = spawn(
        &tenir_binary,
        &["console"],
        &[
            ("TENIR_CONSOLE_LISTEN", format!("127.0.0.1:{port}")),
            ("TENIR_CONSOLE_ADDRESS", console.clone()),
            ("TENIR_CONSOLE_ACT_FOR_PEOPLE", "false".into()),
            ("TENIR_CLUSTER", "lab".into()),
            ("TENIR_REPOSITORY", REPOSITORY.into()),
            ("TENIR_KEEPER", keeper_url.clone()),
            ("TENIR_AGENT", format!("http://{agent_at}")),
            (
                "TENIR_CONSOLE_TOKENS",
                work.join("console-tokens").display().to_string(),
            ),
            ("TENIR_GITHUB_CLIENT_ID", CLIENT_ID.into()),
            ("TENIR_GITHUB", github_url.clone()),
            ("TENIR_GITHUB_API", github_url),
        ],
        &console_log,
    )?;
    let started = Instant::now();
    while reqwest::get(format!("{console}/healthz")).await.is_err() {
        ensure!(
            started.elapsed() < PATIENCE,
            "the console did not answer within a minute: {}",
            std::fs::read_to_string(&console_log).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!("  the console at {console}; the keeper's endpoints at {keeper_url}");

    // alice signs in, by keyboard.
    let mut browser = Browser::start(WIDE.0, WIDE.1).await?;
    browser.open(&format!("{console}/")).await?;
    ensure!(
        path(&mut browser).await?.starts_with("/sign-in"),
        "a page without a session leads to the sign-in"
    );
    tab_to(&mut browser, "Sign in with GitHub").await?;
    browser.press("Enter", false).await?;
    until_text(&mut browser, "Workloads").await?;
    ensure!(path(&mut browser).await? == "/", "signed in, at home");

    // The pages with nothing on them yet: no workload, no run, no decision.
    let empty: Vec<String> = [
        "/",
        "/platform",
        "/decisions",
        "/changelog",
        "/search?q=echo",
    ]
    .iter()
    .map(|p| (*p).to_owned())
    .collect();
    let mut faults = read_pages(&mut browser, &console, &empty, &evidence, "empty").await?;

    // The platform, with echo accepted and placed, while the console runs.
    let echo_image = echo()?;
    setup.accepted(&[("echo", &echo_image)]).await?;
    setup.check_runs();
    setup.placed("echo").await?;

    // 2. On echo's page, alice asks about it, and starts the run the answer
    // offers.
    browser
        .open(&format!("{console}/workloads/growth/echo"))
        .await?;
    tab_to(&mut browser, "Ask").await?;
    browser.press("Enter", false).await?;
    let in_the_box = browser
        .eval("document.activeElement && document.activeElement.id")
        .await?;
    ensure!(
        in_the_box == "ask-question",
        "Ask puts the focus in the question's box, not {in_the_box}"
    );
    // Beside the page, the open panel covers none of it: the header's
    // search and account, and the page itself, end where the panel starts.
    let covered = browser
        .eval(
            "(() => { const left = document.getElementById('ask').getBoundingClientRect().left; \
             return ['.top .search', '.top .account', 'main'] \
             .filter(s => document.querySelector(s).getBoundingClientRect().right > left + 0.5); })()",
        )
        .await?;
    ensure!(
        covered.as_array().is_some_and(Vec::is_empty),
        "at {} px the open panel covers {covered}",
        WIDE.0
    );
    browser.type_text("Why is echo waiting?").await?;
    browser.press("Tab", false).await?;
    browser.press("Enter", false).await?;
    browser
        .until(
            "the answer in the panel",
            "!!document.querySelector('#ask .answer')",
            PATIENCE,
        )
        .await?;
    let answered = browser
        .eval("document.getElementById('ask').innerText")
        .await?;
    let answered = answered.as_str().unwrap_or_default();
    ensure!(
        answered.contains("echo runs when someone asks for a run")
            && answered.contains("From the keeper's state"),
        "the answer says where its facts come from: {answered}"
    );
    let asked = script
        .requests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    ensure!(
        asked >= 2,
        "the model looked, then answered: {asked} requests"
    );
    tab_to(&mut browser, "Start a run of growth/echo").await?;
    browser.press("Enter", false).await?;
    until_text(&mut browser, "Sent. The run ").await?;
    let said = browser.text().await?;
    let job = said
        .split("Sent. The run ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .context("the run's name on the page")?
        .to_owned();
    println!("  alice started {job} from the answer");
    let run = ended(&setup, &lock, &job).await?;
    println!(
        "  {job}: {}, exit {}",
        run["state"].as_str().unwrap_or_default(),
        run["result"]["exitCode"]
    );
    browser
        .open(&format!("{console}/workloads/growth/echo"))
        .await?;
    until_text(&mut browser, &job).await?;
    let log = format!("/workloads/growth/echo/runs/{job}/log");
    browser.open(&format!("{console}{log}")).await?;
    let read = browser.text().await?;
    ensure!(
        !read.contains("is gone from the cluster"),
        "the run's log is read from the cluster: {read}"
    );

    // 3. alice has Tenir prepare a new image of echo.
    let next = image_from("echo-next", &echo_image, "LABEL dev.tenir.suite=console")?;
    browser
        .open(&format!("{console}/workloads/growth/echo"))
        .await?;
    tab_to(&mut browser, "Change its image").await?;
    browser.press("Enter", false).await?;
    tab_to(&mut browser, "The new image").await?;
    browser.type_text(&next).await?;
    tab_to(&mut browser, "Have Tenir prepare the change").await?;
    browser.press("Enter", false).await?;
    until_text(&mut browser, "in its own name").await?;
    let said = browser.text().await?;
    let number: u64 = said
        .split("Tenir opened #")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .and_then(|n| n.trim().parse().ok())
        .with_context(|| format!("the pull request's number on the page: {said}"))?;
    ensure!(
        said.contains("A new version of growth/echo"),
        "the change is a new version of echo: {said}"
    );
    ensure!(
        path(&mut browser).await? == format!("/changes/{number}"),
        "the page that follows #{number} takes its address"
    );
    browser.open(&format!("{console}/changes/{number}")).await?;
    until_text(&mut browser, &format!("#{number} is open")).await?;
    println!("  Tenir opened #{number} for alice");

    // Every page, now that echo has a run and a change.
    let mut pages: Vec<String> = [
        "/",
        "/workloads/growth/echo",
        log.as_str(),
        "/platform",
        "/decisions",
        "/changelog",
        "/search?q=echo",
        "/ask?from=%2F",
    ]
    .iter()
    .map(|p| (*p).to_owned())
    .collect();
    pages.push(format!("/changes/{number}"));
    browser.open(&format!("{console}/changelog")).await?;
    if let Some(entry) = first_link(&mut browser, "/changelog/").await? {
        pages.push(entry);
    }
    browser.open(&format!("{console}/decisions")).await?;
    if let Some(decision) = first_link(&mut browser, "/decisions/").await? {
        pages.push(decision);
    }
    faults.extend(read_pages(&mut browser, &console, &pages, &evidence, "kept").await?);

    // What Tenir prepared is closed, so that the keeper goes on.
    {
        let _held = lock.lock().await;
        for open in setup.keeper.host.all_open_changes().await? {
            if open.change.number == number {
                setup.keeper.host.close(&ChangeRef {
                    number,
                    branch: open.change.branch.clone(),
                })?;
                println!("  closed #{number}, {}", open.title);
            }
        }
    }

    // 4. alice signs out; mallory cannot read the record.
    browser.open(&format!("{console}/")).await?;
    tab_to(&mut browser, "Sign out").await?;
    browser.press("Enter", false).await?;
    until_text(&mut browser, "Sign in with GitHub").await?;
    github.sign_in_as("mallory");
    tab_to(&mut browser, "Sign in with GitHub").await?;
    browser.press("Enter", false).await?;
    until_text(&mut browser, "cannot read").await?;
    let refused = browser.text().await?;
    ensure!(
        refused.contains("acme/record"),
        "the refusal names the repository: {refused}"
    );
    keep(&mut browser, &evidence, "refused-wide").await?;
    faults.extend(scanned_faults(&mut browser, "the refusal").await?);
    browser.open(&format!("{console}/")).await?;
    ensure!(
        path(&mut browser).await?.starts_with("/sign-in"),
        "mallory has no session: {refused}"
    );
    faults.extend(
        read_pages(
            &mut browser,
            &console,
            &["/sign-in".to_owned()],
            &evidence,
            "signed-out",
        )
        .await?,
    );
    ensure!(
        github.exchanged() == ["alice", "mallory"],
        "GitHub's codes were exchanged for {:?}",
        github.exchanged()
    );
    drop(browser);

    // Nothing the console holds reached its log.
    let said = std::fs::read_to_string(&console_log)?;
    for (what, secret) in [
        ("the client secret", &client_secret),
        ("its token for the keeper", &console_keeper),
        ("its token for the agent", &console_agent),
    ] {
        ensure!(
            !said.contains(secret.as_str()),
            "the console's log holds {what}"
        );
    }
    ensure!(
        !said.contains("ghu_"),
        "the console's log holds a person's token"
    );

    // 5. Ops remove the console, and it stops; runs go on without it.
    until_idle(&setup, &lock).await?;
    as_ops(&setup, &lock, "no-console", charter_path, without).await?;
    tick(&setup, &lock).await?;
    drop(running);
    ensure!(
        reqwest::get(format!("{console}/healthz")).await.is_err(),
        "the console has stopped"
    );
    let run = setup.run_once("echo").await?;
    println!(
        "  without the console, {}: exit {}",
        run["job"].as_str().unwrap_or_default(),
        run["result"]["exitCode"]
    );
    println!("  {}", tenir(&["status", "--keeper", &setup.url])?.trim());

    std::fs::write(work.join("faults.txt"), faults.join("\n"))?;
    println!("  the evidence: {}", work.display());
    if !faults.is_empty() {
        bail!(
            "{} things a person by keyboard or with a screen reader would meet:\n{}",
            faults.len(),
            faults.join("\n")
        );
    }
    Ok(())
}
