// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pages against the stand-in keeper: the keeper's own endpoints over
//! the record in `fixtures/console/record`. Each state with its reason,
//! readers on a team, on none and in ops, long and empty data, the keeper
//! silent, and the pages as a person reads them, in snapshots.

mod common;

use axum::http::StatusCode;
use common::standin::{self, idle, runs, secrets, views};
use common::{World, get, reading, sign_in, world_at};
use regex::Regex;
use tenir_keeper::state::{Views, WorkloadState, WorkloadView};

/// What changes with the clock, out of a page's reading.
fn steady(text: &str) -> String {
    let ago = Regex::new(r"keeper looked \d+ s ago").unwrap();
    let next =
        Regex::new(r"[Nn]ext run:? [A-Z][a-z]{2} \d{1,2} [A-Z][a-z]{2}, \d\d:\d\d UTC").unwrap();
    let ends = Regex::new(r"ends on [A-Z][a-z]{2} \d{1,2} [A-Z][a-z]{2}, \d\d:\d\d UTC").unwrap();
    let text = ago.replace_all(text, "keeper looked [a moment] ago");
    let text = next.replace_all(&text, "next run [when]");
    ends.replace_all(&text, "ends on [when]").into_owned()
}

async fn console(views: Views) -> (World, String) {
    let keeper = standin::serve(runs(), views, idle()).await;
    let world = world_at(&keeper, false).await;
    (world, keeper)
}

async fn page(world: &World, login: &str, path: &str) -> (StatusCode, String, String) {
    let cookie = sign_in(world, login).await;
    let answer = get(&world.app, path, &[("__Host-tenir", &cookie)]).await;
    let read = steady(&reading(&answer.body));
    (answer.status, answer.body, read)
}

#[tokio::test]
async fn home_for_a_member_of_a_team_puts_what_waits_for_them_first() {
    let (world, _) = console(views()).await;
    let (status, html, read) = page(&world, "alice", "/").await;
    assert_eq!(status, StatusCode::OK);
    insta::assert_snapshot!("home_for_alice_of_growth", read);
    let mine = read.find("Waiting for you").unwrap();
    let workloads = read.find("Workloads").unwrap();
    assert!(mine < workloads, "what waits for the reader comes first");
    assert!(read.contains(
        "Decision for growth · release-notes ends close to its memory limit. Raise it? answer"
    ));
    assert!(read.contains(
        "growth/triage is a draft, and its time runs out · Its draft period ends on 2026-11-26."
    ));
    assert!(read.contains("Waiting for others: 1 decision, for ops; 1 change waits for approval"));
    // Growth first, the reader's team; claims after.
    assert!(read.find("growth, your team").unwrap() < read.find("\nclaims").unwrap());
    assert!(!read.contains("Tenir has nothing to do right now."));
    // Text from the keeper is text.
    assert!(html.contains("&lt;script&gt;alert(1)&lt;&#x2f;script&gt;"));
    assert!(!html.contains("<script>alert"));
    // A matter's dot stays with its headline, so that no wrapped line
    // starts with it.
    assert!(html.contains("&nbsp;· "), "{html}");
    assert!(!html.contains(">·"), "a part of the page starts with a dot");
}

#[tokio::test]
async fn home_for_ops_and_for_someone_on_no_team() {
    let (world, _) = console(views()).await;
    let (_, _, read) = page(&world, "avery", "/").await;
    insta::assert_snapshot!("home_for_avery_of_ops", read);
    assert!(read.contains("claims/intake is unmet · Its 06:30 run ended out of memory."));
    assert!(read.contains("Decision for ops: intake needs 3Gi per run"));
    assert!(read.contains("A change waits for approval · #16 Place growth/weekly-digest on lab"));
    let (_, _, read) = page(&world, "mallory", "/").await;
    assert!(!read.contains("Waiting for you"));
    assert!(read.contains("Waiting for others:"));
    // Everyone sees everything.
    assert!(
        read.contains("weekly-digest proposed Tenir drafted it in #15; nobody has accepted it")
    );
}

#[tokio::test]
async fn home_with_nothing_waiting_and_no_workload() {
    let mut quiet = views();
    quiet.matters.clear();
    quiet.workloads.clear();
    quiet.decisions.clear();
    let (world, _) = console(quiet).await;
    let (_, _, read) = page(&world, "alice", "/").await;
    assert!(read.contains("Tenir has nothing to do right now."));
    assert!(read.contains("Nothing waits for anyone."));
    assert!(
        read.contains("Nothing runs here yet. Point Tenir at an image and it proposes the rest.")
    );
    let (_, _, read) = page(&world, "mallory", "/").await;
    assert!(read.contains(
        "No workload on this cluster. The charter names no team for you, so ops add you first."
    ));
}

#[tokio::test]
async fn a_silent_keeper_says_since_when_and_shows_nothing_old_as_live() {
    let world = world_at("http://127.0.0.1:1", false).await;
    // The sign-in itself asks the keeper nothing that it needs.
    let (status, _, read) = page(&world, "alice", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        read.contains("Tenir's keeper has not answered since the console started at"),
        "{read}"
    );
    assert!(read.contains("so this page has nothing to show. Runs do not depend on the console."));
    assert!(read.contains("keeper not answering"));
    assert!(!read.contains("Workloads"));
}

#[tokio::test]
async fn each_of_the_five_states_reads_with_its_reason() {
    let (world, _) = console(views()).await;
    let cookie = sign_in(&world, "alice").await;
    for (workload, words) in [
        (
            "claims/intake",
            "unmet its last run, intake-29421000: ended out of memory",
        ),
        (
            "growth/release-notes",
            "kept its scenarios passed at 222222222222: weekly: 4 of 5 runs passed, 4 needed",
        ),
        (
            "growth/triage",
            "draft accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios",
        ),
        (
            "growth/weekly-digest",
            "proposed Tenir drafted it in #15; nobody has accepted it",
        ),
        (
            "growth/old-digest",
            "retired its file is gone from the record; Tenir is taking it off the cluster",
        ),
    ] {
        let answer = get(
            &world.app,
            &format!("/workloads/{workload}"),
            &[("__Host-tenir", &cookie)],
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{workload}");
        let read = reading(&answer.body);
        assert!(read.contains(words), "{workload}: {read}");
        if workload == "growth/release-notes" {
            insta::assert_snapshot!("workload_kept", steady(&read));
        }
    }
    let missing = get(
        &world.app,
        "/workloads/growth/nothing",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_kept_workload_shows_its_card_its_runs_as_a_chart_and_a_table_and_its_proof() {
    let (world, _) = console(views()).await;
    let (_, html, read) = page(&world, "alice", "/workloads/growth/release-notes").await;
    for row in [
        "Runs | ghcr.io/acme/release-notes-agent as a task, on the schedule 0 7 * * 1-5",
        "Keeps true | each run finishes within 10m · its 1 scenario pass, 4 of 5 runs: weekly",
        "May reach | its model through growth-openai · api.github.com · https://github.com/acme/app.git · nothing else",
        "May use | 1 CPU, 2Gi per run, 1 at once, from the growth allocation",
        "Asks you first | a new image, model, tool, host or repository",
        "While a decision is open | keep the last accepted version running",
    ] {
        assert!(read.contains(row), "{row}\n{read}");
    }
    assert!(html.contains("<details>"), "the details are folded");
    // Decisions first, before the card.
    assert!(
        read.find("Decisions that wait for its owner").unwrap() < read.find("The card").unwrap()
    );
    // The chart, with a name and its line in words, over the same runs as
    // the table.
    assert!(html.contains(r#"role="img" aria-labelledby="chart-name chart-line""#));
    assert!(read.contains("Runs over time · the 34 runs the cluster holds, since"));
    assert!(
        read.contains("Runs take about 41.7 s and peak near 612 MB. One failed, out of memory, on")
    );
    assert_eq!(
        html.matches("class=\"bar-failed\"").count(),
        2,
        "the failed run, in both panels"
    );
    assert_eq!(
        html.matches("<td data-label=\"Started\">").count(),
        20,
        "the last twenty"
    );
    assert!(read.contains("failed | 137 | 9.8 s | 2.1 GB | log"));
    assert!(read.contains("weekly passed: weekly: 4 of 5 runs passed, 4 needed"));
    assert!(read.contains("sha256:222222222222 kept, proven from"));
    assert!(read.contains("runs now"));
}

#[tokio::test]
async fn a_proposal_has_the_four_more_rows_until_it_is_accepted() {
    let (world, _) = console(views()).await;
    let (_, _, read) = page(&world, "alice", "/workloads/growth/weekly-digest").await;
    for row in [
        "Not covered | what it produces beyond your scenarios · token spend, which is not capped",
        "Still to prove | scenarios in the sandbox · the finish time, measured once",
        "Needs ops | a new team: growth places its first workload",
        "Runs on | AX task · Agent Substrate · gVisor",
    ] {
        assert!(read.contains(row), "{row}\n{read}");
    }
    let (_, _, accepted) = page(&world, "alice", "/workloads/growth/release-notes").await;
    assert!(!accepted.contains("Not covered"));
}

/// A model serves, and has no run to list or to wait for.
#[tokio::test]
async fn a_model_has_no_runs() {
    let model = WorkloadView {
        workload: "growth/answers".into(),
        state: WorkloadState::Kept,
        because: "serves its callers on lab".into(),
        card: Vec::new(),
        change: None,
        decisions: Vec::new(),
        service: None,
    };
    let views = Views {
        matters: Vec::new(),
        decisions: Vec::new(),
        workloads: vec![model],
        ..views()
    };
    let tree = "fixtures/records/trees/models-serving";
    let keeper = standin::serve_record(runs(), views, tree).await;
    let world = world_at(&keeper, false).await;
    let (status, _, read) = page(&world, "alice", "/workloads/growth/answers").await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert!(read.contains("serves its callers on lab"), "{read}");
    for word in ["It has not run yet", "No chart", "Next run"] {
        assert!(!read.contains(word), "{word}\n{read}");
    }
}

#[tokio::test]
async fn a_workload_without_runs_says_when_it_runs_and_why_there_is_no_chart() {
    let (world, _) = console(views()).await;
    let (_, _, read) = page(&world, "alice", "/workloads/growth/triage").await;
    assert!(
        read.contains("It has not run yet. It runs when someone asks."),
        "{read}"
    );
    assert!(read.contains("It has no scenarios, so it runs as a draft."));
    let (_, _, read) = page(&world, "carol", "/workloads/claims/intake").await;
    assert!(
        read.contains("No chart yet. It starts with the second run."),
        "{read}"
    );
    assert!(read.contains("intake-29421000 failed out of memory."));
}

#[tokio::test]
async fn a_run_s_log_holds_no_secret_and_is_read_now() {
    let (world, _) = console(views()).await;
    let (status, html, read) = page(
        &world,
        "carol",
        "/workloads/claims/intake/runs/intake-29421000/log",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(read.contains("The end of the log, read from the cluster now, through the secret filter. The console does not keep it."));
    assert!(read.contains("sorting the claims"));
    for (_, secret) in secrets() {
        assert!(!html.contains(&secret), "{secret}");
    }
    let (status, _, read) = page(
        &world,
        "carol",
        "/workloads/claims/intake/runs/intake-1/log",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        read.contains("intake-1 is gone from the cluster, and its log with it"),
        "{read}"
    );
}

#[tokio::test]
async fn the_platform_says_what_tenir_built_and_what_it_wants_from_ops() {
    let (world, _) = console(views()).await;
    let (_, _, read) = page(&world, "avery", "/platform").await;
    insta::assert_snapshot!("platform", read);
    assert!(!read.contains("Tenir has nothing to do right now."));
    assert!(read.find("Waiting for ops").unwrap() < read.find("Components").unwrap());
    assert!(read.contains("ax | 28c414720e32 | Tasks are AX tasks."));
    assert!(read.contains("pinned at 28c414720e32 until 2026-12-31"));
    assert!(read.contains("ax stays at 68877621f9e2 by the charter's pin until 2027-01-31"));
    assert!(read.contains("Console | at https://tenir.example.com; people look, ask and ask for things there, and act in their own name elsewhere"));
    assert!(read.contains("Ask ops first | platform-upgrade, platform-install, platform-swap, platform-remove, reach, allocation, team"));
    assert!(read.contains("growth | 4 CPU, 8Gi memory, 3 at once | 1500m CPU, 3Gi memory, 2 at once, by its workloads at their most"));
    assert!(read.contains("Build the sandbox platform platform-install · for growth/release-notes · after its step namespaces, which passed"));
}

#[tokio::test]
async fn a_held_platform_says_so_first() {
    let keeper = standin::serve(
        runs(),
        views(),
        tenir_keeper::state::Status::Held {
            cluster: "lab".into(),
        },
    )
    .await;
    let world = world_at(&keeper, false).await;
    let (_, _, read) = page(&world, "avery", "/platform").await;
    let first = read
        .lines()
        .position(|l| l == "Tenir on this cluster")
        .unwrap();
    assert_eq!(
        read.lines().nth(first + 1),
        Some(
            "Ops hold Tenir: it changes nothing until they release it. Scheduled runs go on. 1 change waits for approval and 1 workload is unmet."
        ),
        "the sentence about Tenir comes first"
    );
}

/// A keeper idle but for a change that a person closed without a merge
/// waits on them: Home and the Platform page say so, with the way on.
#[tokio::test]
async fn an_idle_keeper_waits_on_whoever_closed_its_change() {
    let closed = serde_json::from_value(serde_json::json!({
        "number": 79,
        "title": "Place growth/echo on lab",
        "wayBack": tenir_keeper::branch::way_back(79),
    }))
    .unwrap();
    let keeper = standin::serve_closed(runs(), views(), idle(), vec![closed]).await;
    let world = world_at(&keeper, false).await;
    let waits = "Tenir waits on a person for a change: Place growth/echo on lab. #79 was closed without a merge. To let Tenir go on, reopen it.";
    for path in ["/", "/platform"] {
        let (_, _, read) = page(&world, "avery", path).await;
        assert!(read.contains(waits), "{path}: {read}");
        assert!(!read.contains("nothing to do"), "{path}: {read}");
    }
}

#[tokio::test]
async fn the_platform_without_components_or_pins() {
    let mut bare = views();
    bare.components.clear();
    bare.blocked.clear();
    let (world, _) = console(bare).await;
    let (_, _, read) = page(&world, "avery", "/platform").await;
    assert!(read.contains(
        "Nothing is installed. Tenir builds the platform when the first workload is accepted."
    ));
    assert!(read.contains("The charter pins nothing."));
}

#[tokio::test]
async fn decisions_open_answered_and_withdrawn() {
    let (world, _) = console(views()).await;
    let (_, html, read) = page(&world, "avery", "/decisions").await;
    insta::assert_snapshot!("decisions_for_avery", read);
    assert!(html.contains("&nbsp;· waits for you"));
    assert!(!html.contains(">·"), "a part of the page starts with a dot");
    let open = read.find("Open").unwrap();
    let answered = read.find("Answered").unwrap();
    let withdrawn = read.find("Withdrawn").unwrap();
    assert!(open < answered && answered < withdrawn);
    // The reader's first.
    assert!(
        read.find("#16 Place growth/weekly-digest on lab").unwrap()
            < read.find("release-notes ends close").unwrap()
    );
    assert!(read.contains("avery answered: Keep the reach as it is."));
    assert!(
        read.contains(
            "Tenir withdrew it: The run nosy-dkrkx of growth/nosy was not refused a host."
        )
    );
    let (_, one_html, one) = page(
        &world,
        "alice",
        "/decisions/20261120t070003-release-notes-memory",
    )
    .await;
    assert!(one.contains("release-notes ends close to its memory limit. Raise it?"));
    assert!(
        one.contains("For team growth · opened Fri 20 Nov, 07:00 UTC · about growth/release-notes")
    );
    assert!(one.contains("Raise it to 3Gi. | 1Gi more of growth's share."));
    assert!(one.contains("Until it is answered: Runs continue at 2Gi."));
    let one_html = common::decoded(&one_html);
    // The option in the text's colour, and its cost muted after it, as on
    // the workload's page.
    assert!(one_html.contains(
        "<dt>Raise it to 3Gi.</dt><dd><span class=\"muted\">1Gi more of growth's share.</span>"
    ));
    // Acting in one's own name is off here, so the page says how to answer
    // instead, with the decision's file as the link where it says so.
    assert!(one_html.contains(
        "answer it on GitHub, in <a href=\"https://github.com/acme/record/blob/main/decisions/20261120t070003-release-notes-memory.yaml\">its file</a>, or run <code>tenir decide 20261120t070003-release-notes-memory</code> with the option's id: <code>raise</code> or <code>keep</code>."
    ), "{one_html}");
    assert!(!one.contains("Its file on GitHub"));
    let (_, _, gone) = page(&world, "avery", "/decisions/20261123t135432-nosy-host").await;
    assert!(gone.contains("Withdrawn by Tenir at Mon 23 Nov, 13:56 UTC: The run nosy-dkrkx of growth/nosy was not refused a host."));
    assert!(
        !gone.contains("Options"),
        "a withdrawn decision's options are gone"
    );
    let (_, _, change) = page(&world, "avery", "/decisions/16").await;
    assert!(change.contains("#16 on GitHub"));
    // Its kind in words and whose approval it waits for, without the
    // charter's key.
    assert!(change.contains("A new team. It waits for approval from ops (avery)."));
    assert!(!change.contains("authority."), "{change}");
}

#[tokio::test]
async fn the_changelog_and_one_entry_with_its_steps() {
    let (world, _) = console(views()).await;
    let (_, _, read) = page(&world, "avery", "/changelog").await;
    assert!(
        read.find("Prove growth/release-notes with its scenarios")
            .unwrap()
            < read.find("Build the sandbox platform").unwrap(),
        "newest first"
    );
    let (_, html, entry) = page(&world, "avery", "/changelog/20261120t070003-build").await;
    insta::assert_snapshot!("changelog_entry", entry);
    assert!(entry.contains("The charter's rule that allowed it: authority.platform-install: ask"));
    assert!(entry.contains("synced-and-healthy: passed"));
    assert!(common::decoded(&html).contains("https://github.com/acme/record/pull/12"));
}

#[tokio::test]
async fn an_empty_changelog_and_no_decision_ever() {
    let keeper = standin::serve_record(
        runs(),
        Views {
            matters: Vec::new(),
            decisions: Vec::new(),
            ..views()
        },
        "fixtures/records/trees/materialised",
    )
    .await;
    let world = world_at(&keeper, false).await;
    let (_, _, read) = page(&world, "alice", "/changelog").await;
    assert!(
        read.contains("Tenir has changed nothing on this cluster yet."),
        "{read}"
    );
    let (_, _, read) = page(&world, "alice", "/decisions").await;
    assert!(
        read.contains("No decision has been needed on this cluster."),
        "{read}"
    );
}

#[tokio::test]
async fn an_agent_has_a_page_and_the_workload_list_names_it() {
    let agent = WorkloadView {
        workload: "growth/release-helper".into(),
        state: WorkloadState::Kept,
        because: "its scenarios passed: remember: 4 of 5 runs passed, 4 needed".into(),
        card: Vec::new(),
        change: None,
        decisions: Vec::new(),
        service: None,
    };
    let keeper = standin::serve_record(
        runs(),
        Views {
            matters: Vec::new(),
            decisions: Vec::new(),
            workloads: vec![agent],
            ..views()
        },
        "fixtures/records/trees/agents",
    )
    .await;
    let world = world_at(&keeper, false).await;
    let (status, _, read) = page(&world, "alice", "/workloads/growth/release-helper").await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert!(read.contains("release-helper"), "{read}");
    assert!(
        read.contains("ghcr.io/acme/agents/release-helper"),
        "{read}"
    );
    // An agent is not described as a task: one copy per session, who may call
    // it, what it promises and what each session keeps, and no run, finish
    // time or schedule.
    for row in [
        "Runs | ghcr.io/acme/agents/release-helper as an agent, one copy per session",
        "Called by | claims/nightly-triage · claims/escalations · pod:helpdesk/web",
        "Keeps true | a suspended session answers again within 5s · each answer within 2m · its 1 scenario pass, 4 of 5 runs: remember",
        "Each session keeps | files under /data, across suspends, new versions and upgrades, saved at least every 1h · not memory",
        "May reach | its model through growth-openai · api.github.com · nothing else",
        "May use | 500m CPU, 1Gi per running session, 10 running at once, from the growth allocation",
        "Asks you first | a new image, model, tool, host, agent or caller",
        "While a decision is open | keep the last accepted version serving new sessions",
    ] {
        assert!(read.contains(row), "{row}\n{read}");
    }
    assert!(
        read.contains(
            "It is not placed yet. Tenir places an agent once it is complete and accepted, and once what it needs is installed: `tenir status` says what it waits for."
        ),
        "{read}"
    );
    for task_word in [
        "as a task",
        "finish time",
        "per run,",
        "on demand",
        "when someone asks",
        "starts with the second run",
    ] {
        assert!(!read.contains(task_word), "{task_word}\n{read}");
    }
    let (status, _, read) = page(&world, "alice", "/").await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert!(read.contains("release-helper"), "{read}");
}

#[tokio::test]
async fn a_placed_agent_says_the_platform_file_lists_it() {
    let agent = WorkloadView {
        workload: "growth/release-helper".into(),
        state: WorkloadState::Kept,
        because: "its scenarios passed: remember: 4 of 5 runs passed, 4 needed".into(),
        card: Vec::new(),
        change: None,
        decisions: Vec::new(),
        service: None,
    };
    let keeper = standin::serve_record(
        runs(),
        Views {
            matters: Vec::new(),
            decisions: Vec::new(),
            workloads: vec![agent],
            ..views()
        },
        "fixtures/records/trees/agents-placed",
    )
    .await;
    let world = world_at(&keeper, false).await;
    let (status, _, read) = page(&world, "alice", "/workloads/growth/release-helper").await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert!(
        read.contains("It is placed: the platform file lists it."),
        "{read}"
    );
    assert!(!read.contains("It is not placed yet."), "{read}");
}

#[tokio::test]
async fn a_search_finds_each_kind_and_keeps_markup_as_text() {
    let (world, _) = console(views()).await;
    let (_, html, read) = page(&world, "alice", "/search?q=release").await;
    insta::assert_snapshot!("search_release", read);
    let found = read.find("4 found").unwrap();
    let results = &read[found..];
    let workloads = results.find("\nWorkloads").unwrap();
    let decisions = results.find("\nDecisions").unwrap();
    let changelog = results.find("\nChangelog").unwrap();
    assert!(
        workloads < decisions && decisions < changelog,
        "by kind, workloads first"
    );
    assert!(common::decoded(&html).contains("growth/<mark>release</mark>-notes"));
    // Kept is green here too, as wherever it appears.
    assert!(html.contains("<span class=\"state state-kept\">kept</span>"));
    let (_, html, _) = page(&world, "alice", "/search?q=alert").await;
    assert!(
        html.contains("&lt;script&gt;<mark>alert</mark>(1)&lt;&#x2f;script&gt;"),
        "{html}"
    );
    // The search page has a box of its own, which a narrow screen shows in
    // place of the header's, with the words asked.
    assert!(
        common::decoded(&html)
            .contains(r#"<input id="search-here" name="q" type="search" value="alert""#)
    );
    assert!(common::decoded(&html).contains(
        r#"<li class="nav-search"><a href="/search" aria-current="page">Search</a></li>"#
    ));
    let (_, _, read) = page(&world, "alice", "/search?q=nothing-like-it").await;
    assert!(read.contains("Nothing on this cluster matches “nothing-like-it”. The search looks at workloads, decisions and the changelog."));
    let (_, _, read) = page(&world, "alice", "/search").await;
    assert!(read.contains("Type words into the search box: names, teams"));
}
