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
        Self::between(ago, classes, classes).await
    }

    /// The same, where the older version has the classes `were` and the newer
    /// one `classes`. That one was proven to carry more than ever comes.
    async fn between(ago: jiff::SignedDuration, were: &str, classes: &str) -> Self {
        Self::of(1, ago, were, classes).await
    }

    /// The same, where each version has so many copies.
    async fn of(copies: u32, ago: jiff::SignedDuration, were: &str, classes: &str) -> Self {
        let gpus = 2 * copies;
        let mut way = Way::with(were, None, copies, gpus, gpus).await;
        way.commit(file(NEXT, gpus).replace(CHAT, classes));
        way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
            .await;
        way.said.clear();
        way.opened.clear();
        let older = way.older.0.clone();
        let newer = way.placed().await.versions[1].id.clone();
        way.bears(&newer, MEASURED, "2000 a minute").await;
        ages(&way.world, ago);
        let numbers = Numbers::default();
        {
            let mut says = numbers.says();
            says.version.clone_from(&newer);
            says.before = Some(older);
            says.second = classes.contains("draft:");
            says.more_copies = u8::try_from(copies - 1).unwrap();
            // What the status says of an hour of the clock depends on whether
            // the version was proven before it. By then there are such hours,
            // in whichever minute this began. The hold asks for its own times.
            says.clock = Some(hour(5) + minutes(30));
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

/// The load at which the class chat keeps its promise in a proof.
const MEASURED: &str = "3.7 a minute";

impl Way {
    /// The entry of the first proof of version `id` says `to` where it said
    /// `from`.
    async fn bears(&self, id: &str, from: &str, to: &str) {
        let path = format!("changelog/lab/prove-growth-answers-{id}-1.yaml");
        let entry = self.world.main().await.files[&path].clone();
        let entry = String::from_utf8(entry).unwrap();
        assert!(entry.contains(from), "{entry}");
        self.world
            .commit(&text(&path, entry.replace(from, to)), "Another load");
    }

    /// The server of version `id` has these of its pods ready, and is not
    /// whole.
    fn has_only(&self, id: &str, ready: &[&str]) {
        let mut shown = Shown {
            kserve: Some(Vec::new()),
            ..Shown::default()
        };
        shown.there.pods = ready.iter().map(|pod| up(pod)).collect();
        let name = format!("answers-{id}");
        self.world.on.has().fails.insert(name, shown);
    }

    /// The last line of the status.
    fn last(&self) -> &str {
        self.said.last().unwrap()
    }
}

/// The router of version `id`.
fn router(id: &str) -> String {
    tenir_packs::render::model_door::router_of(&format!("answers-{id}"))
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

/// The callers were sent back, the team has the version tried again, and it
/// takes over again. A keeper that never stopped judges that switch by itself:
/// neither when the first one was nor how it went counts for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_switch_to_the_same_version_is_judged_anew() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let newer = way.placed().await.versions[1].id.clone();
    way.starts_again_with_a_hold();
    way.world.keeper.comes_back_within = Duration::from_millis(1);
    way.has_only(&newer, &[]);
    for _ in 0..10 {
        if way.placed().await.versions.len() == 1 {
            break;
        }
        way.tick().await;
    }
    assert_eq!(switches(&way.world).await.len(), 1, "{:#?}", way.said);
    // The times on main are whole seconds.
    tokio::time::sleep(Duration::from_millis(1_100)).await;

    way.world.on.has().fails.clear();
    let asked = way.asked("proof").await;
    way.world.answers(&asked[0].0, "retry").await;
    for _ in 0..60 {
        if way.placed().await.versions[0].phase == ModelPhase::Leaving {
            break;
        }
        way.tick().await;
        if way.world.on.runs().is_some() {
            way.world.on.measures(100);
        }
    }
    let now = [
        (way.older.0.clone(), ModelPhase::Leaving, 0),
        (newer.clone(), ModelPhase::Serving, 100),
    ];
    assert_eq!(of(&way.placed().await), now, "{:#?}", way.said);
    way.opened.clear();
    way.ticks(5).await;
    assert_eq!(of(&way.placed().await), now, "{}", way.last());
    assert!(way.opened.is_empty(), "{:#?}", way.opened);

    // The same keeper ends it.
    way.world.keeper.holds_for = Duration::ZERO;
    way.ticks(2).await;
    let placed = way.placed().await;
    assert_eq!(of(&placed), now[1..], "{:#?}", way.said);
    let entries = switches(&way.world).await;
    let [undone, done] = &entries[..] else {
        panic!("one entry for each switch: {entries:#?}");
    };
    assert_eq!(undone.outcome, Some(Outcome::Undone));
    assert_eq!(done.outcome, Some(Outcome::Done));
    let step = |entry: &ChangelogEntry, id: &str| {
        let step = entry.steps.iter().find(|s| s.id.as_str() == id).cloned();
        step.unwrap_or_else(|| panic!("no {id}: {entry:#?}"))
    };
    let over = step(undone, "hold").finished_at.unwrap();
    for id in ["proof", "calls-100", "hold"] {
        let began = step(done, id).started_at;
        assert_ne!(began, step(undone, id).started_at, "{id}");
        // A proof's Jobs have made up times here.
        assert!(id == "proof" || began.as_jiff() > over.as_jiff(), "{id}");
    }
    let made = |entry| step(entry, "calls-100").revision;
    assert_ne!(made(done), made(undone));
}

/// The new version keeps what the older one promised, and misses its own
/// promise, which is stricter: going back would make it slower still.
#[tokio::test(flavor = "multi_thread")]
async fn a_stricter_promise_that_is_missed_sends_nobody_back() {
    let looser = CHAT.replace("ttft: 1s", "ttft: 2s");
    let mut held = Held::between(minutes(122), &looser, CHAT).await;
    {
        let mut says = held.numbers.says();
        says.slow = vec![(hour(-30), hour(30))];
        says.before_too = true;
    }
    held.until(|m| m.versions.len() == 1).await;
    assert_eq!(held.way.placed().await.versions[0].id, held.newer);
    let entries = switches(&held.way.world).await;
    assert_eq!(entries[0].outcome, Some(Outcome::Done));
    insta::assert_snapshot!(read(&entries[0], &held.way.older.0, &held.newer));
}

/// Both versions are judged by the looser promise, whichever of them has it:
/// here the older one's is stricter in one time and looser in the other.
#[tokio::test(flavor = "multi_thread")]
async fn both_versions_are_judged_by_the_looser_promise() {
    let were = CHAT.replace("ttft: 1s, tpot: 50ms", "ttft: 800ms, tpot: 60ms");
    let mut held = Held::between(minutes(65), &were, CHAT).await;
    held.numbers.says().slow = vec![(hour(-30), hour(30))];
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
    let entries = switches(&held.way.world).await;
    let said = read(&entries[0], &held.way.older.0, &held.newer);
    let by = "so both are judged by the looser of the two: its times for 99% of its calls. With version <newer>, 90% of its 57600 calls got the first token within 1s, and 100% got the next ones within 60ms each";
    assert!(said.contains(by), "{said}");
}

/// More calls came than the new version was proven to carry, and than the one
/// before it ever had. That it misses its promise then is no regression, and the
/// entry says why.
#[tokio::test(flavor = "multi_thread")]
async fn more_calls_than_were_proven_send_nobody_back() {
    let mut held = Held::since(minutes(65), CHAT).await;
    held.way.bears(&held.newer, "2000 a minute", MEASURED).await;
    ages(&held.way.world, minutes(60));
    held.starts_again();
    {
        let mut says = held.numbers.says();
        says.slow = vec![(hour(-30), hour(30))];
        says.fewer_before = true;
    }
    held.until(|m| m.versions.len() == 1).await;
    assert_eq!(held.way.placed().await.versions[0].id, held.newer);
    let entries = switches(&held.way.world).await;
    let said = read(&entries[0], &held.way.older.0, &held.newer);
    insta::assert_snapshot!(said);
}

/// The version before kept the promise with as many calls: then the new one
/// does worse, whatever it was proven to carry.
#[tokio::test(flavor = "multi_thread")]
async fn as_many_calls_as_the_version_before_bore_send_the_callers_back() {
    let mut held = Held::since(minutes(65), CHAT).await;
    held.way.bears(&held.newer, "2000 a minute", MEASURED).await;
    held.numbers.says().slow = vec![(hour(-30), hour(30))];
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
    let entries = switches(&held.way.world).await;
    assert_eq!(entries[0].outcome, Some(Outcome::Undone));
}

/// The proof of the older version ends with more calls than it bears, and
/// Prometheus reads the last of them a moment later. They are not its callers',
/// who got what it promises: the new one does worse.
#[tokio::test(flavor = "multi_thread")]
async fn the_proof_of_the_version_before_is_not_held_against_it() {
    let mut held = Held::since(minutes(65), CHAT).await;
    // It was over five minutes before the first caller left for the new one.
    let over = jiff::Timestamp::now() - minutes(70);
    let older = held.way.older.0.clone();
    let path = format!("changelog/lab/prove-growth-answers-{older}-1.yaml");
    let entry = held.way.world.main().await.files[&path].clone();
    let entry = String::from_utf8(entry).unwrap();
    let ends = entry
        .lines()
        .map(|line| match line.split_once("finishedAt: ") {
            Some((before, _)) => format!("{before}finishedAt: \"{over:.0}\"\n"),
            None => format!("{line}\n"),
        });
    let files = text(&path, ends.collect::<String>());
    held.way.world.commit(&files, "It was proven later");
    {
        let mut says = held.numbers.says();
        says.slow = vec![(hour(-30), hour(30))];
        says.proof_before = vec![(over - minutes(30), over + minutes(1))];
    }
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
    let entries = switches(&held.way.world).await;
    let said = read(&entries[0], &older, &held.newer);
    assert!(
        said.contains("With version <older>, 100% of its "),
        "{said}"
    );
}

/// The new version was proven on one copy and has two by now, which carry twice
/// as much: more than comes, so its miss counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_carries_with_each_copy_what_it_was_proven_to() {
    let mut held = Held::of(2, minutes(65), CHAT, CHAT).await;
    held.way
        .bears(&held.newer, "2000 a minute", "500 a minute")
        .await;
    {
        let mut says = held.numbers.says();
        says.slow = vec![(hour(-30), hour(30))];
        says.fewer_before = true;
    }
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
}

/// What comes while the older version ends its answers is not judged: the cache
/// of the new one is still cold.
#[tokio::test(flavor = "multi_thread")]
async fn a_cold_cache_sends_nobody_back() {
    let mut held = Held::since(minutes(67), CHAT).await;
    held.way.world.keeper.ends_answers_within = Duration::from_secs(600);
    let now = jiff::Timestamp::now();
    held.numbers.says().slow = vec![(now - minutes(67), now - minutes(58))];
    for _ in 0..40 {
        held.way.tick().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let placed = held.way.placed().await;
    let phase = placed.versions[0].phase;
    assert_eq!(phase, ModelPhase::Leaving, "{}", held.way.last());
    assert!(held.way.opened.is_empty(), "{:#?}", held.way.opened);

    // The same calls count once that time is over.
    held.starts_again();
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
}

/// Prometheus is away when the hold ends. It is waited for, though not for
/// ever, and the entry says what it did not tell.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_does_not_wait_for_ever_for_prometheus() {
    let mut held = Held::since(minutes(121), CHAT).await;
    held.numbers.says().silent = true;
    for _ in 0..10 {
        held.way.tick().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(held.way.placed().await.versions.len(), 2);
    let waits = "once it has judged the last calls of version";
    assert!(held.way.last().contains(waits), "{}", held.way.last());
    ages(&held.way.world, minutes(6));
    held.starts_again();
    held.until(|m| m.versions.len() == 1).await;
    assert_eq!(held.way.placed().await.versions[0].id, held.newer);
    let entries = switches(&held.way.world).await;
    assert_eq!(entries[0].outcome, Some(Outcome::Done));
    let said = read(&entries[0], &held.way.older.0, &held.newer);
    assert!(said.contains("could not be judged"), "{said}");
    assert!(said.contains("does not answer"), "{said}");
}

/// The older version is not up when the callers are to go back to it. Nobody
/// loses an answer for that: they stay, the status says what is not up and that
/// ops look, and they go once it is.
#[tokio::test(flavor = "multi_thread")]
async fn the_callers_wait_for_a_version_that_is_not_up() {
    let mut held = Held::since(minutes(65), CHAT).await;
    let older = held.way.older.0.clone();
    held.way.has_only(&older, &[]);
    held.numbers.says().slow = vec![(hour(-30), hour(30))];
    let waits = format!("once every copy of version {older} is ready");
    for _ in 0..500 {
        held.way.tick().await;
        if held.way.last().contains(&waits) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    held.way.ticks(3).await;
    assert!(held.way.last().contains(&waits), "{}", held.way.last());
    let ops = format!("ops look at `answers-{older}` in the namespace `tenir-models-growth`");
    assert!(held.way.last().contains(&ops), "{}", held.way.last());
    assert!(held.way.opened.is_empty(), "{:#?}", held.way.opened);

    // Both are down.
    held.way.has_only(&held.newer, &[]);
    held.way.world.keeper.comes_back_within = Duration::ZERO;
    held.way.ticks(2).await;
    assert!(held.way.opened.is_empty(), "{:#?}", held.way.opened);
    assert!(held.way.last().contains(&ops), "{}", held.way.last());

    held.way.world.on.has().fails.clear();
    held.until(|m| m.versions[0].phase == ModelPhase::Serving)
        .await;
}

/// One copy of two is no version that takes every call. It is better than none
/// where the new version answers nobody.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_of_the_older_version_takes_the_calls_only_from_one_that_is_down() {
    let mut way = Way::of(2, 4, 4).await;
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let older = way.older.0.clone();
    let newer = way.placed().await.versions[1].id.clone();
    way.has_only(&older, &[&format!("answers-{older}"), &router(&older)]);
    way.commit(file(SHOP, 4));
    way.starts_again_with_a_hold();
    way.opened.clear();
    way.ticks(3).await;
    let waits = format!("once every copy of version {older} is ready");
    assert!(way.last().contains(&waits), "{}", way.last());
    assert!(way.opened.is_empty(), "{:#?}", way.opened);

    way.has_only(&newer, &[]);
    way.ticks(2).await;
    let phase = way.placed().await.versions[0].phase;
    assert_eq!(phase, ModelPhase::Serving, "{}", way.last());
}

/// While the older version is not up, nobody reads that it is, or that the
/// callers could go back to it now. One that lacks its router alone answers
/// through the door, and they do go back to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_version_that_is_down_is_said() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let older = way.older.0.clone();
    let newer = way.placed().await.versions[1].id.clone();
    let ops = format!("ops look at `answers-{older}` in the namespace `tenir-models-growth`");
    way.starts_again_with_a_hold();
    way.has_only(&older, &[]);
    way.tick().await;
    for (down, says) in [
        (
            &older,
            "They cannot go back to it before all of it is up again: ",
        ),
        (
            &newer,
            " is not up either, and Tenir sends every call back to it once it is",
        ),
    ] {
        way.has_only(down, &[]);
        way.tick().await;
        let last = way.last();
        assert!(last.contains(says) && last.contains(&ops), "{last}");
        assert!(
            !last.contains("still up") && !last.contains("stays up"),
            "{last}"
        );
    }

    way.world.on.has().fails.clear();
    way.has_only(&older, &[&format!("answers-{older}")]);
    way.commit(file(SHOP, 2));
    way.ticks(2).await;
    let phase = way.placed().await.versions[0].phase;
    assert_eq!(phase, ModelPhase::Serving, "{}", way.last());
}

/// A door that is down, or a cluster that does not let Tenir look, says nothing
/// of the new version: that is no reason to send its callers anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_seen_sends_nobody_back() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let name = format!("answers-{}", way.placed().await.versions[1].id);
    way.opened.clear();
    for hidden in [false, true] {
        way.starts_again_with_a_hold();
        way.world.keeper.comes_back_within = Duration::ZERO;
        way.world.on.has().fails.clear();
        if hidden {
            way.world.on.has().hidden = vec![name.clone()];
        } else {
            let door = Shown {
                kserve: Some(Vec::new()),
                door: Some(Vec::new()),
                ..Shown::default()
            };
            way.world.on.has().fails.insert(name.clone(), door);
        }
        way.ticks(3).await;
        assert!(way.opened.is_empty(), "{:#?}", way.opened);
    }
}

/// A version that callers left once and came to again has all of its time when
/// they leave it anew: the door is asked, and the minutes count from then.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_is_left_again_has_its_time_again() {
    let mut way = Way::of(2, 4, 4).await;
    let (older, minutes) = (way.older.0.clone(), Duration::from_secs(3));
    // One keeper, from the first switch to the end of the second.
    way.starts_again();
    way.world.keeper.ends_answers_within = minutes;
    let is_half = |m: &PlacedModel| m.versions.len() == 2 && m.versions[1].weight == 50;
    let is_alone = |m: &PlacedModel| m.versions.len() == 1 && m.versions[0].id != older;
    let until = async |way: &mut Way, done: &dyn Fn(&PlacedModel) -> bool| {
        for _ in 0..200 {
            if done(&way.placed().await) {
                return;
            }
            way.tick().await;
            if way.world.on.runs().is_some() {
                way.world.on.measures(100);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("it never got there: {:#?}", way.said);
    };
    way.commit(file(NEXT, 4));
    until(&mut way, &is_alone).await;
    // The file asks for the first version again, and then no more. That one
    // comes with a copy at a time, so its files are not as they were.
    way.older.0.clear();
    way.commit(file(SHOP, 4));
    until(&mut way, &is_half).await;
    way.commit(file(NEXT, 4));
    until(&mut way, &|m: &PlacedModel| {
        m.versions[1].phase == ModelPhase::Leaving
    })
    .await;
    assert_eq!(way.placed().await.versions[1].id, older);

    way.world.door_lags(true);
    let says = way.tick().await;
    assert!(says.contains("once every pod of the door"), "{says}");
    way.world.door_lags(false);
    let since = std::time::Instant::now();
    until(&mut way, &is_alone).await;
    assert!(since.elapsed() >= minutes, "{:?}", since.elapsed());
}

/// The callers leave a version that had all of its copies, and it goes. The
/// question about it stays open, and it is not tried again by itself, though
/// the file still asks for it and it served before.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_with_every_copy_is_not_tried_again_by_itself() {
    let mut way = Way::of(2, 4, 4).await;
    let first = way.older.0.clone();
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.versions.len() == 1 && m.versions[0].id != first)
        .await;
    let second = way.placed().await.versions[0].id.clone();
    // It comes again with one copy, so its files are not as they were.
    way.older.0.clear();
    way.commit(file(SHOP, 4));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let newer = way.placed().await.versions[1].clone();
    assert_eq!((&newer.id, newer.replicas), (&first, 2));

    way.starts_again_with_a_hold();
    way.world.keeper.comes_back_within = Duration::ZERO;
    way.has_only(&first, &[]);
    for _ in 0..10 {
        if way.placed().await.versions.len() == 1 {
            break;
        }
        way.tick().await;
    }
    let alone = [(second, ModelPhase::Serving, 100)];
    assert_eq!(of(&way.placed().await), alone, "{:#?}", way.said);
    way.opened.clear();
    way.ticks(5).await;
    assert_eq!(of(&way.placed().await), alone);
    assert!(way.opened.is_empty(), "{:#?}", way.opened);
    let asked = way.asked("proof").await;
    let [(id, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert!(question.is_open(), "{question:#?}");
    let retry = format!("`tenir decide {id} retry`");
    assert!(way.last().contains(&retry), "{}", way.last());
}

/// Someone closed the way back, and the team's file asks for the older version
/// after that. The file is heard, by a change of its own. When that one is
/// closed too, the callers go on, and the status says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_heard_after_a_way_back_was_closed() {
    let mut way = Way::of(2, 4, 4).await;
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.versions.len() == 2 && m.tried().is_none())
        .await;
    let newer = way.placed().await.versions[1].id.clone();
    way.starts_again_with_a_hold();
    way.world.keeper.comes_back_within = Duration::ZERO;
    way.has_only(&newer, &[]);
    for file_asks in [false, true] {
        if file_asks {
            way.commit(file(SHOP, 4));
        }
        way.tick().await;
        let open = way.world.open().await;
        let [back] = &open[..] else {
            panic!("one change: {open:#?}, {}", way.last());
        };
        assert!(back.title.contains(" back to its version "), "{back:#?}");
        assert_eq!(back.change.branch.ends_with("-file"), file_asks);
        way.world.keeper.host.close(&back.change).unwrap();
        way.world.on.has().fails.clear();
    }
    way.tick().await;
    let stays = format!("was closed without a merge, so version {newer} stays");
    assert!(way.last().contains(&stays), "{}", way.last());
    assert!(
        way.last().contains("Its file asks for version"),
        "{}",
        way.last()
    );
}

/// The door sends the calls of a version past its router while that is down, so
/// its callers stay, however long it lasts.
#[tokio::test(flavor = "multi_thread")]
async fn a_router_that_is_down_sends_nobody_back() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let newer = way.placed().await.versions[1].id.clone();
    way.has_only(&newer, &[&format!("answers-{newer}")]);
    way.starts_again_with_a_hold();
    way.world.keeper.comes_back_within = Duration::ZERO;
    way.opened.clear();
    way.ticks(4).await;
    assert!(way.opened.is_empty(), "{:#?}", way.opened);
    let says = "its calls go past its router to any copy that is ready";
    assert!(way.last().contains(says), "{}", way.last());
    assert!(way.last().contains("ops look"), "{}", way.last());
}

/// A version that comes up and goes down again has no more time in all than one
/// that stays away.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_comes_and_goes_is_not_kept() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let newer = way.placed().await.versions[1].id.clone();
    way.starts_again_with_a_hold();
    way.opened.clear();
    way.world.keeper.comes_back_within = Duration::from_secs(3_600);
    // It is down for a few ticks, again and again, until all of that together is
    // longer than any one time was, however long the ticks take here.
    let (mut all, mut longest) = (Duration::ZERO, Duration::ZERO);
    while all <= longest {
        way.has_only(&newer, &[]);
        let down = std::time::Instant::now();
        way.tick().await;
        let first = std::time::Instant::now();
        way.ticks(2).await;
        all += first.elapsed();
        way.tick().await;
        longest = longest.max(down.elapsed());
        way.world.on.has().fails.clear();
        way.tick().await;
    }
    assert!(way.opened.is_empty(), "{:#?}", way.opened);
    way.world.keeper.comes_back_within = all;
    way.tick().await;
    assert_eq!(way.opened.len(), 1, "{}", way.last());
    assert!(way.last().contains("comes and goes"), "{}", way.last());
}

/// The next copy of the new version never comes up while the callers move. It
/// has as long as a first start, and then they go back and the team is asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_next_copy_that_never_comes_sends_the_callers_back() {
    let mut way = Way::of(3, 6, 6).await;
    way.commit(file(NEXT, 6));
    way.until(100, |m| {
        m.tried().is_none() && m.versions.len() == 2 && m.versions[1].replicas == 2
    })
    .await;
    let newer = way.placed().await.versions[1].id.clone();
    way.has_only(&newer, &[&format!("answers-{newer}"), &router(&newer)]);
    way.starts_again_with_a_hold();
    way.opened.clear();
    way.said.clear();
    way.ticks(3).await;
    assert!(way.opened.is_empty(), "{:#?}", way.opened);
    way.world.keeper.copy_comes_within = Duration::ZERO;
    way.ticks(2).await;
    let placed = way.placed().await;
    assert_eq!(placed.versions[0].weight, 100, "{:#?}", way.said);
    assert_eq!(way.asked("proof").await.len(), 1);
    let entries = switches(&way.world).await;
    let entry = read(&entries[0], &way.older.0, &newer);
    insta::assert_snapshot!(format!("{}\n\n{entry}", way.told(&newer)));
}

/// A person closes the way back: the callers stay at the new version. It is not
/// opened again, also not by a keeper that starts again, and the hold ends by
/// its time.
#[tokio::test(flavor = "multi_thread")]
async fn a_way_back_that_was_closed_is_not_opened_again() {
    let mut held = Held::since(minutes(100), CHAT).await;
    held.way.world.keeper.holds_for = Duration::from_secs(104 * 60);
    held.numbers.says().slow = vec![(hour(-30), hour(30))];
    for _ in 0..500 {
        held.way.tick().await;
        if !held.way.opened.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let open = held.way.world.open().await;
    let [back] = &open[..] else {
        panic!("one change: {open:#?}");
    };
    held.way.world.keeper.host.close(&back.change).unwrap();
    held.way.said.clear();
    for again in [false, true] {
        if again {
            held.starts_again();
            held.way.world.keeper.holds_for = Duration::from_secs(104 * 60);
        }
        for _ in 0..20 {
            held.way.tick().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(held.way.world.open().await.is_empty());
    }
    let placed = held.way.placed().await;
    assert_eq!(placed.versions[0].phase, ModelPhase::Leaving);
    let closed = "was closed without a merge, so version";
    assert!(held.way.last().contains(closed), "{}", held.way.last());

    held.way.world.keeper.holds_for = Duration::from_secs(98 * 60);
    held.until(|m| m.versions.len() == 1).await;
    assert_eq!(held.way.placed().await.versions[0].id, held.newer);
    assert!(held.way.asked("proof").await.is_empty());
    let entries = switches(&held.way.world).await;
    let entry = read(&entries[0], &held.way.older.0, &held.newer);
    insta::assert_snapshot!(format!("{}\n\n{entry}", held.way.told(&held.newer)));
}

/// The gate refuses the way back: it stays open as it is, the status says so,
/// and nothing else is made of the switch meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_way_back_that_the_gate_refuses_is_said() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let placed = way.placed().await;
    way.starts_again_with_a_hold();
    way.waits = true;
    let refused = Gate::Failed {
        summary: "the charter does not allow it".into(),
    };
    way.world.hold("changelog/lab/switch-", refused);
    way.opened.clear();
    way.commit(file(SHOP, 2));
    way.ticks(5).await;
    assert_eq!(way.placed().await, placed);
    assert_eq!(way.opened.len(), 1, "{:#?}", way.opened);
    let open = way.world.open().await;
    let number = format!("#{}", open[0].change.number);
    assert!(way.last().contains(&number), "{}", way.last());
    way.world.lets_go();
    way.ticks(2).await;
    let phase = way.placed().await.versions[0].phase;
    assert_eq!(phase, ModelPhase::Serving, "{}", way.last());
}

/// The team retires the model in the hold: both versions go, and no caller is
/// sent anywhere first.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_retired_in_the_hold_goes_whole() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let main = way.world.main().await;
    let of_it = main
        .files
        .keys()
        .filter(|p| p.starts_with("workloads/growth/answers/"));
    let gone: Files = of_it.map(|path| (path.clone(), None)).collect();
    way.world.commit(&gone, "Retire answers");
    way.starts_again_with_a_hold();
    way.opened.clear();
    for _ in 0..6 {
        if way.world.placed("answers").await.is_none() {
            break;
        }
        way.tick().await;
    }
    assert_eq!(way.world.placed("answers").await, None, "{:#?}", way.said);
    let back = way.opened.iter().find(|title| title.contains("back"));
    assert_eq!(back, None);
    assert!(way.world.decisions().await.is_empty());
}
