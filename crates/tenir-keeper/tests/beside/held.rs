// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What follows the last step of a switch: the older version is held beside the
//! one that took over, and the callers go back to it where that one does worse.

use std::process::Command;

use tenir_record::ChangelogEntry;
use tenir_record::changelog::Outcome;

use super::*;

/// A second class with a promise.
const DRAFT: &str = "  draft:\n    shape: { prompt: 2000, sharedPrefix: 1500, output: 300 }\n    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\n";

fn minutes(n: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_mins(n)
}

/// Everything on main was merged `by` before it was.
fn ages(world: &World, by: jiff::SignedDuration) {
    let git = |args: &[&str], at: i64| {
        let at = format!("{at} +0000");
        let mut git = Command::new("git");
        for who in ["AUTHOR", "COMMITTER"] {
            git.env(format!("GIT_{who}_NAME"), "alice")
                .env(format!("GIT_{who}_EMAIL"), "alice@example.test")
                .env(format!("GIT_{who}_DATE"), &at);
        }
        let done = git.args(args).current_dir(&world.bare).output().unwrap();
        assert!(done.status.success(), "{done:?}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    };
    let log = [
        "log",
        "--first-parent",
        "--reverse",
        "--format=%T %ct",
        "main",
    ];
    let mut head: Option<String> = None;
    for commit in git(&log, 0).lines() {
        let (tree, at) = commit.split_once(' ').unwrap();
        let mut args = vec!["commit-tree", tree, "-m", "As it was"];
        args.extend(head.iter().flat_map(|head| ["-p", head]));
        head = Some(git(&args, at.parse::<i64>().unwrap() - by.as_secs()));
    }
    git(&["update-ref", "refs/heads/main", &head.unwrap()], 0);
}

/// `answers` as the last step of a switch left it, and a Prometheus with what
/// its callers get.
struct Held {
    way: Way,
    numbers: Numbers,
    server: wiremock::MockServer,
    newer: String,
}

impl Held {
    /// Its callers have these classes, and all of them got to the new version
    /// that long ago.
    async fn since(ago: jiff::SignedDuration, classes: &str) -> Self {
        let mut way = Way::with_classes(classes).await;
        way.commit(file(NEXT, 2).replace(CHAT, classes));
        way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
            .await;
        way.said.clear();
        way.opened.clear();
        let older = way.older.0.clone();
        let newer = way.placed().await.versions[1].id.clone();
        ages(&way.world, ago);
        let numbers = Numbers::default();
        {
            let mut says = numbers.says();
            says.version.clone_from(&newer);
            says.before = Some(older);
            says.second = classes.contains("draft:");
        }
        let server = numbers.serve().await;
        let mut held = Self {
            way,
            numbers,
            server,
            newer,
        };
        held.starts_again();
        held
    }

    fn starts_again(&mut self) {
        self.way.starts_again_with_a_hold();
        self.way.world.on.has().prometheus = Some(self.server.uri());
    }

    /// Ticks of one keeper until `done`, or for too long: it asks Prometheus
    /// beside them.
    async fn until(&mut self, done: impl Fn(&PlacedModel) -> bool) {
        for _ in 0..500 {
            if done(&self.way.placed().await) {
                return;
            }
            self.way.tick().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("it never got there: {:#?}", self.way.said);
    }
}

/// The versions of `model`, each with its phase and the calls it gets.
fn of(model: &PlacedModel) -> Vec<(String, ModelPhase, u32)> {
    let versions = model.versions.iter();
    versions
        .map(|v| (v.id.clone(), v.phase, v.weight))
        .collect()
}

/// The entries of switches on main.
async fn switches(world: &World) -> Vec<ChangelogEntry> {
    let entries = world.main().await.changelog.into_iter();
    let switches = entries.filter(|((_, id), _)| id.as_str().starts_with("switch-"));
    switches.map(|(_, entry)| entry).collect()
}

/// An entry as people read it, without what differs from one run to the next.
fn read(entry: &ChangelogEntry, older: &str, newer: &str) -> String {
    let mut lines = vec![
        entry.summary.clone(),
        entry.reason.clone(),
        format!("{:?}", entry.outcome.unwrap()),
    ];
    for step in &entry.steps {
        let (id, result) = (&step.id, step.result.unwrap());
        lines.push(format!("- {result:?} {id}: {}", step.summary));
        for check in &step.checks {
            let (name, evidence) = (&check.name, &check.evidence);
            lines.push(format!("  - {:?} {name}: {evidence}", check.result));
        }
    }
    // How long it was held is as long as the test took.
    let lasted = |line: String| match line.split_once("without callers for ") {
        Some((before, after)) => {
            let after = after.split_once(", on").unwrap().1;
            format!("{before}without callers for <long>, on{after}")
        }
        None => line,
    };
    let lines: Vec<String> = lines.into_iter().map(lasted).collect();
    let said = lines.join("\n");
    timeless(&said.replace(older, "<older>").replace(newer, "<newer>"))
}

/// One class out of two misses with the new version what the older one kept:
/// every call goes back in one change, the team reads once what happened, and
/// the version is not tried again before its team says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_class_that_does_worse_sends_the_callers_back() {
    let mut held = Held::since(minutes(65), &format!("{CHAT}{DRAFT}")).await;
    let proofs = held.way.world.on.started();
    held.numbers.says().slow = vec![(hour(-30), hour(30))];
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
    let (older, newer) = (held.way.older.0.clone(), held.newer.clone());
    let placed = held.way.placed().await;
    let back = [
        (older.clone(), ModelPhase::Serving, 100),
        (newer.clone(), ModelPhase::Leaving, 0),
    ];
    assert_eq!(of(&placed), back);
    let asked = held.way.asked("proof").await;
    let [(_, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "team growth");
    let entries = switches(&held.way.world).await;
    let [entry] = &entries[..] else {
        panic!("one entry: {entries:#?}");
    };
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    let mut told = vec![read(entry, &older, &newer), question.question.clone()];
    for option in &question.options {
        told.push(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    told.push(question.fallback.clone());

    held.until(|m| m.versions.len() == 1).await;
    for _ in 0..3 {
        held.starts_again();
        held.way.tick().await;
    }
    let placed = held.way.placed().await;
    assert_eq!(of(&placed), back[..1], "it is not tried again by itself");
    assert_eq!(held.way.asked("proof").await.len(), 1);
    assert_eq!(held.way.world.on.started(), proofs);
    let said = format!("{}\n\n{}", told.join("\n\n"), held.way.told(&newer));
    let said = said.replace(&older, "<older>").replace(&newer, "<newer>");
    insta::assert_snapshot!(timeless(&said));
}

/// The version before missed as well: that is no regression, and the entry says
/// so.
#[tokio::test(flavor = "multi_thread")]
async fn a_miss_that_was_there_before_sends_nobody_back() {
    let mut held = Held::since(minutes(122), CHAT).await;
    {
        let mut says = held.numbers.says();
        says.slow = vec![(hour(-30), hour(30))];
        says.before_too = true;
    }
    held.until(|m| m.versions.len() == 1).await;
    let (older, newer) = (held.way.older.0.clone(), held.newer.clone());
    assert_eq!(held.way.placed().await.versions[0].id, newer);
    let entries = switches(&held.way.world).await;
    assert_eq!(entries[0].outcome, Some(Outcome::Done));
    let said = read(&entries[0], &older, &newer);
    assert!(said.contains("as the version before did"), "{said}");
}

/// The keeper stops and starts in the hold, which goes on from where it was:
/// it ends two hours after the last step, however often that is.
#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_that_starts_again_goes_on_with_the_hold() {
    let mut held = Held::since(minutes(30), CHAT).await;
    let first = held.way.tick().await;
    let asked = held.way.placed().await;
    for _ in 0..3 {
        held.starts_again();
        assert_eq!(held.way.tick().await, first);
    }
    assert_eq!(held.way.placed().await, asked);
    assert!(held.way.world.open().await.is_empty());
    let (older, newer) = (held.way.older.0.clone(), held.newer.clone());
    ages(&held.way.world, minutes(95));
    held.starts_again();
    held.until(|m| m.versions.len() == 1).await;
    assert_eq!(held.way.placed().await.versions[0].id, newer);
    let entries = switches(&held.way.world).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].outcome, Some(Outcome::Done));
    let first = first.replace(&older, "<older>").replace(&newer, "<newer>");
    let said = read(&entries[0], &older, &newer);
    insta::assert_snapshot!(format!("{}\n\n{said}", timeless(&first)));
}

/// Two hours without calls tell nothing: the hold ends by its time, and the
/// entry says that nothing could be judged.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_without_calls_ends_by_its_time() {
    let mut held = Held::since(minutes(122), CHAT).await;
    held.numbers.says().quiet = vec![(hour(-30), hour(30))];
    held.until(|m| m.versions.len() == 1).await;
    let (older, newer) = (held.way.older.0.clone(), held.newer.clone());
    assert_eq!(held.way.placed().await.versions[0].id, newer);
    assert!(held.way.world.decisions().await.is_empty());
    let entries = switches(&held.way.world).await;
    assert_eq!(entries[0].outcome, Some(Outcome::Done));
    insta::assert_snapshot!(read(&entries[0], &older, &newer));
}

/// A new version that answers nobody and never comes back: the callers go back,
/// in the hold and while they move, and nothing waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_that_never_comes_back_is_not_waited_for() {
    for copies in [1, 2] {
        let mut way = Way::of(copies, 2 * copies, 2 * copies).await;
        way.commit(file(NEXT, 2 * copies));
        way.until(100, |m| m.versions.len() == 2 && m.tried().is_none())
            .await;
        let newer = way.placed().await.versions[1].id.clone();
        let is_held = way.placed().await.versions[0].phase == ModelPhase::Leaving;
        assert_eq!(is_held, copies == 1);
        let starting = Shown {
            kserve: Some(Vec::new()),
            ..Shown::default()
        };
        way.world.on.has().fails = [(format!("answers-{newer}"), starting)].into();
        way.said.clear();
        way.opened.clear();
        // It has its minutes to come back.
        way.starts_again_with_a_hold();
        way.ticks(2).await;
        assert!(way.opened.is_empty(), "{:#?}", way.opened);
        for _ in 0..20 {
            if way.placed().await.versions.len() == 1 {
                break;
            }
            way.starts_again_with_a_hold();
            way.world.keeper.comes_back_within = Duration::ZERO;
            way.tick().await;
        }
        let after = way.placed().await;
        assert_eq!(
            of(&after),
            [(way.older.0.clone(), ModelPhase::Serving, 100)]
        );
        assert_eq!(after.versions[0].replicas, copies);
        let asked = way.asked("proof").await;
        assert_eq!(asked.len(), 1);
        assert_eq!(way.world.decisions().await.len(), 1);
        let entries = switches(&way.world).await;
        assert_eq!(entries.len(), 1);
        let entry = read(&entries[0], &way.older.0, &newer);
        let name = format!("never_comes_back_{copies}");
        insta::assert_snapshot!(name, format!("{}\n\n{entry}", way.told(&newer)));

        // Its team says so, and it is tried again.
        way.world.on.has().fails.clear();
        way.world.answers(&asked[0].0, "retry").await;
        way.until(100, |m| m.tried().is_some()).await;
        assert_eq!(way.tried().await.unwrap().id, newer);
    }
}

/// The team puts its file back in the hold: the callers go back at once, with
/// nothing proven and nobody asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_put_back_in_the_hold_is_heard() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let newer = way.placed().await.versions[1].id.clone();
    let proofs = way.world.on.started();
    way.said.clear();
    way.opened.clear();
    way.commit(file(SHOP, 2));
    for _ in 0..6 {
        way.starts_again_with_a_hold();
        way.tick().await;
    }
    let now = of(&way.placed().await);
    let back = [(way.older.0.clone(), ModelPhase::Serving, 100)];
    assert_eq!(now, back, "{:#?}", way.said);
    assert_eq!(way.world.on.started(), proofs, "nothing is proven again");
    assert!(way.world.decisions().await.is_empty());
    let entries = switches(&way.world).await;
    let entry = read(&entries[0], &way.older.0, &newer);
    insta::assert_snapshot!(format!("{}\n\n{entry}", way.told(&newer)));
}

/// Another change of the platform waits for a person. The callers go back
/// beside it, that change is built again on the new main, and whoever approved
/// it reads that they have to do so again.
#[tokio::test(flavor = "multi_thread")]
async fn the_callers_go_back_beside_a_change_that_waits_for_approval() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    // A task of the team is accepted, and what it runs on is to be installed.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (tree, _) = Snapshot::from_dir(&root.join("models-with-volumes")).unwrap();
    let task = tree.files.into_iter();
    let task = task.filter(|(path, _)| path.contains("/answers-eval/"));
    let task: Files = task.map(|(path, bytes)| (path, Some(bytes))).collect();
    way.world.commit(&task, "A task");
    way.waits = true;
    way.starts_again_with_a_hold();
    way.ticks(2).await;
    let open = way.world.open().await;
    let [waits] = &open[..] else {
        panic!("one change: {open:#?}");
    };
    assert!(
        waits
            .paths
            .iter()
            .any(|p| p == "platform/lab/platform.yaml")
    );
    // It was approved, and the gate has not said so yet.
    let part = waits.paths.iter().find(|p| p.starts_with("changelog/"));
    let part: &'static str = part.expect("its entry").clone().leak();
    way.world.hold(part, Gate::Pending);
    let host = &way.world.keeper.host;
    host.approve(&waits.change, "avery").unwrap();

    way.commit(file(SHOP, 2));
    way.said.clear();
    // One tick opens the way back, and the next one merges it.
    way.ticks(4).await;
    let back = way.placed().await;
    let serves = back.versions[0].phase;
    assert_eq!(serves, ModelPhase::Serving, "{:#?}", way.said);
    assert_eq!(back.versions[0].weight, 100);
    assert_eq!(back.versions[1].phase, ModelPhase::Leaving);
    // Nothing else of the model passes that change.
    way.ticks(3).await;
    assert_eq!(way.placed().await, back);

    let open = way.world.open().await;
    let [still] = &open[..] else {
        panic!("one change: {open:#?}");
    };
    assert_eq!(still.change, waits.change);
    assert_ne!(still.head, waits.head);
    let host = &way.world.keeper.host;
    let comments = host.comments(&still.change).await.unwrap();
    let again = "an approval given before has to be given again";
    let said = comments.iter().filter(|c| c.body.contains(again));
    assert_eq!(said.count(), 1, "{comments:#?}");
    host.approve(&still.change, "avery").unwrap();
    way.world.lets_go();
    way.ticks(2).await;
    let open = way.world.open().await;
    assert!(open.iter().all(|c| c.change != waits.change), "{open:#?}");
    assert_eq!(way.placed().await, back);
}
