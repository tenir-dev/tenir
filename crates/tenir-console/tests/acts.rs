// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What people ask for in the console. Through the keeper: a run, refused
//! in words while one goes, and the changes that Tenir prepares, which open
//! what Slack's /prepare opens. In a person's own name, against the local
//! Git host: each action opens the pull request or the review that the CLI
//! would, only where the charter's switch is on and names the person, and a
//! form from another site does nothing.

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use common::standin::{self, StandinRuns, idle, runs, views};
use common::{ADDRESS, World, decoded, get, sign_in, text};
use tenir_console::acts::Hands;
use tenir_githost::local::GateFn;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeRef, Gate, GitHost, NewChange};
use tenir_record::Snapshot;
use tenir_record::values::WorkloadRef;

type Done<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// GitHub as the local Git host: what a person opens there is theirs, by
/// the login their token stands for, `ghu_<login>`.
struct LocalHands {
    host: LocalHost,
    done: Mutex<Vec<String>>,
}

fn login_of(token: &str) -> String {
    token.trim_start_matches("ghu_").to_owned()
}

impl Hands for LocalHands {
    fn record<'a>(&'a self, _: &'a str) -> Done<'a, Snapshot> {
        Box::pin(async move {
            tenir_api::host::local_record(&self.host)
                .await
                .map_err(|e| e.to_string())
        })
    }
    fn open<'a>(
        &'a self,
        token: &'a str,
        _: &'a str,
        change: &'a NewChange,
    ) -> Done<'a, (u64, String)> {
        Box::pin(async move {
            let opened = self
                .host
                .open_change_as(change.clone(), &login_of(token))
                .map_err(|e| e.to_string())?;
            self.done.lock().unwrap().push(format!(
                "{} opened #{} {}",
                login_of(token),
                opened.number,
                change.title
            ));
            Ok((
                opened.number,
                format!("https://github.com/acme/record/pull/{}", opened.number),
            ))
        })
    }
    fn approve<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, bool> {
        Box::pin(async move {
            self.host
                .approve(
                    &ChangeRef {
                        number,
                        branch: String::new(),
                    },
                    &login_of(token),
                )
                .map_err(|e| e.to_string())?;
            self.done
                .lock()
                .unwrap()
                .push(format!("{} approved #{number}", login_of(token)));
            Ok(true)
        })
    }
    fn merge<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, ()> {
        Box::pin(async move {
            self.host
                .merge(&ChangeRef {
                    number,
                    branch: String::new(),
                })
                .await
                .map_err(|e| e.to_string())?;
            self.done
                .lock()
                .unwrap()
                .push(format!("{} merged #{number}", login_of(token)));
            Ok(())
        })
    }
    fn accept<'a>(
        &'a self,
        token: &'a str,
        workload: &'a WorkloadRef,
        _: &'a [String],
        _: &'a str,
    ) -> Done<'a, u64> {
        Box::pin(async move {
            self.done
                .lock()
                .unwrap()
                .push(format!("{} accepted {workload}", login_of(token)));
            Ok(15)
        })
    }
}

fn record_files() -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
    let root = common::root().join("fixtures/console/record");
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.insert(rel, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    files
}

struct Acting {
    world: World,
    hands: Arc<LocalHands>,
    runs: Arc<StandinRuns>,
    prepared: LocalHost,
    /// Whether the gate passes what Tenir prepares; until then it waits for
    /// the team's approval.
    passes: Arc<AtomicBool>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

fn gate(passes: &Arc<AtomicBool>) -> Box<GateFn> {
    let passes = passes.clone();
    Box::new(move |_| {
        if passes.load(Ordering::SeqCst) {
            Gate::Passed
        } else {
            Gate::Failed {
                summary: "waits for approval from growth (alice)".into(),
            }
        }
    })
}

/// A console in front of the stand-in keeper, whose prepared changes go to
/// a local Git host of their own, and whose people act on another.
async fn acting(act_for_people: bool) -> Acting {
    let people_dir = tempfile::TempDir::new().unwrap();
    let keeper_dir = tempfile::TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let passes = Arc::new(AtomicBool::new(false));
    let host = LocalHost::create(
        people_dir.path(),
        &record_files(),
        "tenir[bot]",
        identity.clone(),
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let prepared = LocalHost::create(
        keeper_dir.path(),
        &record_files(),
        "tenir[bot]",
        identity.clone(),
        gate(&passes),
    )
    .unwrap();
    let mut seen = views();
    seen.console = Some(tenir_record::charter::Console {
        address: tenir_record::values::ConsoleAddress::parse(ADDRESS).unwrap(),
        act_for_people,
    });
    let runs = runs();
    let keeper = standin::serve_preparing(
        runs.clone(),
        seen,
        idle(),
        LocalHost::open(keeper_dir.path(), "tenir[bot]", identity, gate(&passes)).unwrap(),
    )
    .await;
    let hands = Arc::new(LocalHands {
        host,
        done: Mutex::new(Vec::new()),
    });
    let world = common::world_with_hands(&keeper, act_for_people, hands.clone()).await;
    Acting {
        world,
        hands,
        runs,
        prepared,
        passes,
        _dirs: (people_dir, keeper_dir),
    }
}

/// What the charter says already opens nothing: the page says what is so.
#[tokio::test]
async fn a_release_of_a_cluster_that_is_not_held_opens_nothing() {
    let acting = acting(true).await;
    let cookie = sign_in(&acting.world, "avery").await;
    let said = act(
        &acting.world,
        &cookie,
        &[("kind", "release"), ("confirmed", "yes")],
    )
    .await;
    let read = text(&said.body);
    assert_eq!(said.status, StatusCode::OK, "{read}");
    assert!(
        read.contains("Tenir is not held on lab, so there is nothing to release."),
        "{read}"
    );
    assert!(read.contains("Nothing to do"), "{read}");
    assert!(
        acting
            .hands
            .host
            .all_open_changes()
            .await
            .unwrap()
            .is_empty(),
        "nothing is opened"
    );
}

/// The form of a page, as a person posts it: its fields and the session's.
async fn act(world: &World, cookie: &str, fields: &[(&str, &str)]) -> common::Answer {
    let home = get(&world.app, "/", &[("__Host-tenir", cookie)]).await;
    let form = home
        .body
        .split(r#"name="form" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let nonce = tenir_console::sessions::random();
    let mut all = vec![("form", form.as_str()), ("nonce", nonce.as_str())];
    all.extend_from_slice(fields);
    common::post(&world.app, "/act", Some(cookie), &all).await
}

#[tokio::test]
async fn a_run_starts_for_anyone_and_a_second_one_is_refused_in_words() {
    let acting = acting(false).await;
    let cookie = sign_in(&acting.world, "mallory").await;
    let started = act(
        &acting.world,
        &cookie,
        &[("kind", "run"), ("workload", "growth/triage")],
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", text(&started.body));
    assert!(text(&started.body).contains("Sent. The run triage-manual of growth/triage started."));
    assert_eq!(
        *acting.runs.started.lock().unwrap(),
        ["growth/triage, asked for by mallory, in the console"]
    );
    let again = act(
        &acting.world,
        &cookie,
        &[("kind", "run"), ("workload", "growth/triage")],
    )
    .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert!(
        text(&again.body).contains("Nothing was done: growth/triage has a run under way, triage-manual; its runs do not overlap."),
        "{}",
        text(&again.body)
    );
}

#[tokio::test]
async fn a_change_that_tenir_prepares_opens_what_slack_s_prepare_opens() {
    let acting = acting(false).await;
    let cookie = sign_in(&acting.world, "alice").await;
    let image = format!("ghcr.io/acme/release-notes-agent@sha256:{}", "b".repeat(64));
    let version = act(
        &acting.world,
        &cookie,
        &[
            ("kind", "new-version"),
            ("workload", "growth/release-notes"),
            ("image", &image),
        ],
    )
    .await;
    assert_eq!(version.status, StatusCode::OK, "{}", text(&version.body));
    let read = text(&version.body);
    assert!(
        read.contains(
            "Sent. Tenir opened #1, A new version of growth/release-notes, in its own name."
        ),
        "{read}"
    );
    assert!(read.contains("Where #1 stands"));
    let opened = acting
        .prepared
        .find_change("asked/version/growth/release-notes")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.author, "tenir[bot]", "in Tenir's own name");
    // Retiring asks once more, then opens Tenir's pull request.
    let once = act(
        &acting.world,
        &cookie,
        &[("kind", "retire"), ("workload", "growth/triage")],
    )
    .await;
    assert!(text(&once.body).contains("growth/triage is retired once the pull request merges"));
    assert!(decoded(&once.body).contains(r#"name="confirmed" value="yes""#));
    // Its heading names what it confirms.
    assert!(once.body.contains("<h1>Retire growth&#x2f;triage?</h1>"));
    assert!(
        once.body
            .contains("<title>Retire growth&#x2f;triage? · lab · Tenir</title>")
    );
    let retired = act(
        &acting.world,
        &cookie,
        &[
            ("kind", "retire"),
            ("workload", "growth/triage"),
            ("confirmed", "yes"),
        ],
    )
    .await;
    assert!(
        text(&retired.body).contains("Tenir opened #2, Retire growth/triage"),
        "{}",
        text(&retired.body)
    );
    assert!(
        text(&retired.body).contains("growth/triage is not retired until #2 is merged."),
        "{}",
        text(&retired.body)
    );
    assert!(
        acting.hands.done.lock().unwrap().is_empty(),
        "nothing in a person's name"
    );
}

#[tokio::test]
async fn the_page_follows_the_pull_request_opened_judged_and_merged() {
    let acting = acting(false).await;
    let cookie = sign_in(&acting.world, "alice").await;
    let image = format!("ghcr.io/acme/release-notes-agent@sha256:{}", "c".repeat(64));
    let sent = act(
        &acting.world,
        &cookie,
        &[
            ("kind", "new-version"),
            ("workload", "growth/release-notes"),
            ("image", &image),
        ],
    )
    .await;
    let read = text(&sent.body);
    assert!(
        read.contains("#1 is open. The gate: waits for approval from growth (alice)."),
        "{read}"
    );
    let html = decoded(&sent.body);
    assert!(
        html.contains(r#"data-part="follow" data-from="/changes/1""#),
        "the script reads #1's page again: {html}"
    );
    let page = get(
        &acting.world.app,
        "/changes/1",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert_eq!(page.status, StatusCode::OK);
    let read = text(&page.body);
    assert!(
        read.contains("#1, A new version of growth/release-notes"),
        "{read}"
    );
    assert!(
        !read.contains("Sent."),
        "the page of #1 says nothing of a form"
    );
    acting.passes.store(true, Ordering::SeqCst);
    let page = get(
        &acting.world.app,
        "/changes/1",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert!(
        text(&page.body).contains("#1 is open, and the gate passed it."),
        "{}",
        text(&page.body)
    );
    acting
        .prepared
        .merge(&ChangeRef {
            number: 1,
            branch: String::new(),
        })
        .await
        .unwrap();
    let page = get(
        &acting.world.app,
        "/changes/1",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert!(
        text(&page.body).contains("#1 is merged."),
        "{}",
        text(&page.body)
    );
    let unknown = get(
        &acting.world.app,
        "/changes/99",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert!(text(&unknown.body).contains("The keeper does not say where it stands now."));
}

#[tokio::test]
async fn with_the_switch_off_nothing_is_done_in_a_person_s_name() {
    let acting = acting(false).await;
    let cookie = sign_in(&acting.world, "avery").await;
    for fields in [
        vec![
            ("kind", "decide"),
            ("decision", "20261121t071204-intake-memory"),
            ("option", "raise"),
            ("confirmed", "yes"),
        ],
        vec![("kind", "hold"), ("confirmed", "yes")],
        vec![("kind", "approve"), ("change", "16")],
        vec![
            ("kind", "declare"),
            ("image", "ghcr.io/acme/x:1"),
            ("team", "growth"),
            ("name", "x"),
        ],
    ] {
        let refused = act(&acting.world, &cookie, &fields).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{fields:?}");
        assert!(
            text(&refused.body)
                .contains("That is done in your own name, which is off in this console"),
            "{}",
            text(&refused.body)
        );
    }
    assert!(acting.hands.done.lock().unwrap().is_empty());
    assert!(acting.prepared.all_open_changes().await.unwrap().is_empty());
}

#[tokio::test]
async fn with_the_switch_on_each_action_is_the_person_s_own() {
    let acting = acting(true).await;
    let cookie = sign_in(&acting.world, "avery").await;
    let answered = act(
        &acting.world,
        &cookie,
        &[
            ("kind", "decide"),
            ("decision", "20261121t071204-intake-memory"),
            ("option", "raise"),
            ("confirmed", "yes"),
        ],
    )
    .await;
    assert_eq!(answered.status, StatusCode::OK, "{}", text(&answered.body));
    assert!(text(&answered.body).contains(
        "avery opened #1, Decide 20261121t071204-intake-memory: raise, in their own name."
    ));
    let opened = acting
        .hands
        .host
        .find_change("decide/20261121t071204-intake-memory/avery")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.author, "avery");
    let approved = act(
        &acting.world,
        &cookie,
        &[("kind", "approve"), ("change", "1")],
    )
    .await;
    assert!(
        text(&approved.body).contains("avery approved #1 on GitHub, as a review of their own.")
    );
    let pinned = act(
        &acting.world,
        &cookie,
        &[
            ("kind", "pin"),
            ("component", "ax"),
            ("version", "28c414720e32"),
            ("reason", "stay on the proven commit"),
        ],
    )
    .await;
    assert!(
        text(&pinned.body).contains("avery opened #2, Pin ax at 28c414720e32, in their own name."),
        "{}",
        text(&pinned.body)
    );
    assert_eq!(
        *acting.hands.done.lock().unwrap(),
        [
            "avery opened #1 Decide 20261121t071204-intake-memory: raise",
            "avery approved #1",
            "avery opened #2 Pin ax at 28c414720e32",
        ]
    );
    // What the charter does not name a person for opens nothing.
    let cookie = sign_in(&acting.world, "alice").await;
    let refused = act(
        &acting.world,
        &cookie,
        &[("kind", "hold"), ("confirmed", "yes")],
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(
        text(&refused.body).contains("Nothing was opened: alice may not hold lab: only ops may"),
        "{}",
        text(&refused.body)
    );
    assert_eq!(acting.hands.done.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn with_the_switch_on_each_kind_opens_what_the_cli_opens() {
    let acting = acting(true).await;
    let avery = sign_in(&acting.world, "avery").await;
    let held = act(
        &acting.world,
        &avery,
        &[("kind", "hold"), ("confirmed", "yes")],
    )
    .await;
    assert!(
        text(&held.body).contains("avery opened #1, Hold lab, in their own name."),
        "{}",
        text(&held.body)
    );
    assert!(
        text(&held.body).contains("Tenir is not held on lab until #1 is merged."),
        "{}",
        text(&held.body)
    );
    assert!(text(&held.body).contains(
        "If the gate passes it within 3 minutes, the console merges it in your name. If #1 is still open after that, merge it on GitHub yourself."
    ));
    let alice = sign_in(&acting.world, "alice").await;
    let image = format!("ghcr.io/acme/digest@sha256:{}", "d".repeat(64));
    let declared = act(
        &acting.world,
        &alice,
        &[
            ("kind", "declare"),
            ("image", &image),
            ("team", "growth"),
            ("name", "digest"),
        ],
    )
    .await;
    assert!(
        text(&declared.body).contains("alice opened #2, Declare growth/digest, in their own name."),
        "{}",
        text(&declared.body)
    );
    assert!(
        text(&declared.body).contains("It is not placed before its team accepts that draft."),
        "{}",
        text(&declared.body)
    );
    let opened = acting
        .hands
        .host
        .find_change("declare/growth/digest")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.author, "alice");
    let version = act(
        &acting.world,
        &alice,
        &[
            ("kind", "new-version"),
            ("workload", "growth/release-notes"),
            ("image", &image),
        ],
    )
    .await;
    assert!(
        text(&version.body)
            .contains("alice opened #3, A new version of growth/release-notes, in their own name."),
        "{}",
        text(&version.body)
    );
    assert!(
        text(&version.body).contains(
            "Merge it on GitHub yourself once the gate has passed: Tenir merges only its own pull requests."
        ),
        "{}",
        text(&version.body)
    );
    let accepted = act(
        &acting.world,
        &alice,
        &[("kind", "accept"), ("workload", "growth/release-notes")],
    )
    .await;
    assert!(
        text(&accepted.body)
            .contains("alice accepted growth/release-notes: #15 merged in their name."),
        "{}",
        text(&accepted.body)
    );
    assert_eq!(
        *acting.hands.done.lock().unwrap(),
        [
            "avery opened #1 Hold lab",
            "alice opened #2 Declare growth/digest",
            "alice opened #3 A new version of growth/release-notes",
            "alice accepted growth/release-notes",
        ]
    );
    // Someone on no team declares nothing for one.
    let mallory = sign_in(&acting.world, "mallory").await;
    let refused = act(
        &acting.world,
        &mallory,
        &[
            ("kind", "declare"),
            ("image", &image),
            ("team", "growth"),
            ("name", "other"),
        ],
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(
        text(&refused.body).contains("Nothing was opened: mallory may not declare growth/other"),
        "{}",
        text(&refused.body)
    );
    assert_eq!(acting.hands.done.lock().unwrap().len(), 4);
    assert!(
        acting.prepared.all_open_changes().await.unwrap().is_empty(),
        "nothing in Tenir's name"
    );
}

#[tokio::test]
async fn a_form_from_another_site_or_sent_twice_does_nothing() {
    let acting = acting(true).await;
    let cookie = sign_in(&acting.world, "alice").await;
    let forged = common::post_from(
        &acting.world.app,
        "/act",
        &cookie,
        "https://evil.example",
        &[
            ("form", "x"),
            ("kind", "run"),
            ("workload", "growth/triage"),
        ],
    )
    .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    assert!(acting.runs.started.lock().unwrap().is_empty());
    let home = get(&acting.world.app, "/", &[("__Host-tenir", &cookie)]).await;
    let form = home
        .body
        .split(r#"name="form" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let fields = [
        ("form", form.as_str()),
        ("nonce", "the-same"),
        ("kind", "run"),
        ("workload", "growth/triage"),
    ];
    let first = common::post(&acting.world.app, "/act", Some(&cookie), &fields).await;
    assert_eq!(first.status, StatusCode::OK);
    let second = common::post(&acting.world.app, "/act", Some(&cookie), &fields).await;
    assert_eq!(second.status, StatusCode::CONFLICT);
    assert!(text(&second.body).contains("This was sent already, once. Nothing was sent again."));
    assert_eq!(acting.runs.started.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_control_that_cannot_act_says_why_and_what_to_do_instead() {
    let acting = acting(false).await;
    let cookie = sign_in(&acting.world, "carol").await;
    let page = get(
        &acting.world.app,
        "/decisions/20261121t071204-intake-memory",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    let read = text(&page.body);
    assert!(read.contains("This belongs to ops."), "{read}");
    let cookie = sign_in(&acting.world, "avery").await;
    let page = get(
        &acting.world.app,
        "/decisions/20261121t071204-intake-memory",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    let read = text(&page.body);
    assert!(
        read.contains("tenir decide 20261121t071204-intake-memory"),
        "{read}"
    );
    assert!(
        !decoded(&page.body).contains(r#"value="decide""#),
        "no control acts"
    );
    let workload = get(
        &acting.world.app,
        "/workloads/growth/release-notes",
        &[("__Host-tenir", &cookie)],
    )
    .await;
    assert!(decoded(&workload.body).contains(r#"<button type="submit">Run now</button>"#));
}

/// Before a model is retired, the page says what goes with it and who still
/// calls it, as the command and Slack say it.
#[tokio::test]
async fn a_model_is_retired_with_its_card() {
    let retire = [("kind", "retire"), ("workload", "growth/answers")];
    let read = |tree: &'static str| async move {
        let tree = format!("fixtures/records/trees/{tree}");
        let keeper = standin::serve_record(runs(), views(), &tree).await;
        let world = common::world_at(&keeper, false).await;
        let cookie = sign_in(&world, "alice").await;
        text(&act(&world, &cookie, &retire).await.body)
    };
    let off = "pull request merges: Tenir takes it off the platform.";
    let said = read("models-serving").await;
    assert!(said.contains(off), "{said}");
    assert!(!said.contains("its schedule"), "{said}");
    assert!(
        said.contains("What goes: version 5e4673b0, which serves on 1 copy; its address"),
        "{said}"
    );
    let nobody = "Who still calls it: nobody can tell: the cluster has no Prometheus";
    assert!(said.contains(nobody), "{said}");
    // One that is nowhere yet.
    let said = read("models-accepted").await;
    assert!(!said.contains(off), "{said}");
    assert!(said.contains("What goes: its file alone."), "{said}");
}
