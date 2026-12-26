// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says as things change around a declared model: Hugging Face
//! that comes and goes, a team that fills in one line at a time, and a main
//! that moves on.

use tokio::time::Instant;

use super::*;
use crate::model::card::WAITS;
use crate::model::declared::WAIT;
use crate::model::reading::FRESH_FOR;
use crate::model::size::choose;

const NAME: &str = "Qwen/Qwen3.6-27B-FP8";
const SMALL: &str = "HuggingFaceTB/SmolLM2-135M-Instruct";
/// How long the keeper waits before it reads again, at first.
const AGAIN: Duration = Duration::from_secs(30);
/// What a team adds to the file of a model that Tenir asked it about.
const ANSWERED: &str = "serve:
  callers: [growth/triage] # the triage agent
traffic:
  chat:
    # Most of our calls.
    shape: { prompt: 2300, output: 250 }
    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
";

const CANNOT: &str = "<!-- tenir:model cannot -->";
const TASK: &str = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: support\nimage: ghcr.io/acme/triage:1.0\n";
const TRIAGE: &str = "workloads/support/triage/workload.yaml";
const DRAFTED: &str = "Tenir drafted it in #1; nobody has accepted it";
const READING: &str = "Tenir is reading the model's files in #1";

fn away() -> InMemory {
    qwen_27b().failing(SourceError::NoAnswer("503".into()))
}

fn gated() -> InMemory {
    qwen_27b().failing_reads(SourceError::Gated)
}

impl Desk {
    /// With the limit on reads that a keeper has in a cluster.
    fn patient(charter: &str, fake: Arc<Fake>) -> Self {
        let mut desk = Self::new(charter, fake);
        desk.keeper.draft_again_after = AGAIN;
        desk
    }

    /// Declares the assistant with nothing that only its team knows, and
    /// gives the text of its file.
    async fn bare(&self) -> (ChangeRef, String) {
        let change = self.declare(QWEN, &[], "");
        let file = self.file(&change).await;
        (change, file)
    }

    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        self.keeper.source.record(&head).await.unwrap().0
    }

    fn hand_written(&self, branch: &str, path: &str, text: &str) -> ChangeRef {
        let change = tenir_githost::NewChange {
            branch: branch.into(),
            title: "A model".into(),
            body: String::new(),
            files: [(path.to_owned(), Some(text.as_bytes().to_vec()))].into(),
        };
        self.keeper.host.open_change_as(change, "sam").unwrap()
    }
}

fn drafted(card: &str) -> String {
    let draft = tenir_githost::drafted::Draft::read(card).unwrap();
    String::from_utf8(draft.files[FILE].clone()).unwrap()
}

/// The row `label` of a card, as it stands there.
fn row(card: &str, label: &str) -> String {
    let mut lines = card.lines().skip_while(|l| !l.starts_with(label));
    let first = lines.next().unwrap_or_default();
    let rest = lines.take_while(|l| l.starts_with("      "));
    std::iter::once(first)
        .chain(rest)
        .map(|l| format!("{l}\n"))
        .collect()
}

// Hugging Face that does not answer.

#[tokio::test]
async fn a_question_stays_open_while_hugging_face_is_away() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    let status = desk.tick().await;
    desk.fake.set(NAME, away());
    // The keeper forgets what it read, and cannot read it again.
    desk.restart();
    assert_eq!(desk.tick().await, status);
    assert_eq!(desk.tick().await, status);
    assert_eq!(desk.said(&change).await.len(), 1);

    // Once it is answered, it is open no longer, and nothing else stands.
    desk.push(&change, FILE, &format!("{file}{ANSWERED}"));
    let status = desk.tick().await;
    assert_eq!(
        status,
        "Tenir has not read it yet in #1: Hugging Face gave no answer about `Qwen/Qwen3.6-27B-FP8` that Tenir can use"
    );
    // The hub is back, and the pull request gets its card.
    desk.fake.set(NAME, qwen_27b());
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 3, "{said:#?}");
    assert!(said[1].contains(WAITS));
    assert!(said[2].starts_with("```text\nsupport-assistant · proposed\n"));
}

#[tokio::test]
async fn a_refusal_stands_while_hugging_face_is_away() {
    let fake = Fake::with(&[(NAME, gated(), gated())]);
    let mut desk = Desk::new(CHARTER, fake);
    let change = desk.assistant();
    let refused = desk.tick().await;
    desk.fake.set(NAME, away());
    assert_eq!(desk.tick().await, refused);
    desk.restart();
    let status = desk.tick().await;
    assert_eq!(
        status,
        "Hugging Face does not answer now; what Tenir last said in #1 holds"
    );
    assert_eq!(desk.said(&change).await.len(), 1);
}

/// In an outage a refusal stands only for what it was about, while the
/// reason for it is there.
#[tokio::test]
async fn a_refusal_that_was_mended_does_not_stand_in_an_outage() {
    let waits = "Tenir has not read it yet in #1: Hugging Face gave no answer about";
    let secret = |name: &str| {
        let with = WITH_SECRET.replace("hf-token", name);
        charter(&[("authority:", &with)])
    };
    // Ops name a Secret, or another one, or a GPU that holds it.
    let small = charter(&[("memory: 80Gi", "memory: 24Gi")]);
    let missing = || Fake::with(&[(NAME, gated(), gated())]);
    let unnamed = secret("hf-token").replace(", readSecret: hf-token", "");
    // Or a place to keep it, which can come only before any model is placed:
    // the copies of one that runs would start again, with no files.
    let there = Fake::with(&[(NAME, gated(), qwen_27b())]);
    *there.token.lock().unwrap() = Ok("hf_x".into());
    let nowhere = secret("hf-token").replace("storageClass: standard-rwx, ", "");
    let placed = |charter: &str| files(charter);
    for (before, after, fake) in [
        (placed(&unnamed), secret("hf-token"), missing()),
        (placed(&secret("hf-token")), secret("hf-other"), missing()),
        (unplaced(&nowhere), secret("hf-token"), there),
        (placed(&small), CHARTER.to_owned(), Fake::qwen()),
    ] {
        let mut desk = Desk::on(&before, fake);
        let change = desk.assistant();
        let status = desk.tick().await;
        assert!(status.starts_with("Tenir cannot serve it"), "{status}");
        desk.fake.set(NAME, away());
        desk.restart();
        assert!(desk.tick().await.contains("what Tenir last said"));
        assert_eq!(desk.said(&change).await.len(), 1);
        desk.on_main("charter/lab.yaml", &after).await;
        desk.restart();
        let status = desk.tick().await;
        assert!(status.starts_with(waits), "{status}");
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 2, "{said:#?}");
        assert!(said[1].contains(WAITS));
        let words = "Tenir could not read the model on Hugging Face, so it cannot say yet whether it fits. It asks again by itself.";
        assert!(said[1].contains(words), "{}", said[1]);
    }

    // The team corrects the source, the GPUs, or a conversation too long.
    let long = "chat:\n  shape: { prompt: 300000, output: 300 }\n  slo: { ttft: 5s, tpot: 80ms, goodput: 95% }\n";
    let few = "allocation: { gpus: { nvidia-l4: 1 } }\n";
    let declared = |source: &str, traffic: &str, more: &str| {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let change = desk.declare(source, &CALLERS, traffic);
        let more = more.to_owned();
        async move {
            let file = desk.file(&change).await;
            desk.push(&change, FILE, &format!("{file}{more}"));
            (desk, change, file)
        }
    };
    for (source, traffic, more, from, to) in [
        ("hf://Qwen/Qwen3.6-27B-FP8:v2", TRAFFIC, "", ":v2", ""),
        (QWEN, TRAFFIC, few, "", ""),
        (QWEN, long, "", "300000", "3000"),
    ] {
        let (mut desk, change, file) = declared(source, traffic, more).await;
        let status = desk.tick().await;
        assert!(status.starts_with("Tenir cannot serve it"), "{status}");
        desk.fake.set(NAME, away());
        desk.restart();
        // What changes nothing of it leaves it standing.
        desk.push(&change, FILE, &format!("{file}{more}# a comment\n"));
        assert!(desk.tick().await.contains("what Tenir last said"));
        desk.push(&change, FILE, &file.replace(from, to));
        let status = desk.tick().await;
        assert!(status.starts_with(waits), "{status}");
        assert_eq!(desk.said(&change).await.len(), 2);
    }

    // What no read was asked for is no answer of an outage: the charter let
    // no model run, and does now.
    let mut desk = Desk::new(
        &charter(&[("  - { type: model, sandbox: none }\n", "")]),
        Fake::with(&[(NAME, away(), away())]),
    );
    desk.assistant();
    let status = desk.tick().await;
    assert!(status.contains("lets no model run"), "{status}");
    desk.on_main("charter/lab.yaml", CHARTER).await;
    desk.restart();
    let status = desk.tick().await;
    assert!(status.starts_with(waits), "{status}");
}

/// What ops can do about a model that asks for a sign-in changes once the
/// models are gone whose copies downloaded their own files, and so does what
/// Tenir says, in an outage too.
#[tokio::test]
async fn a_place_for_files_waits_until_no_model_is_placed() {
    let no_class = WITH_SECRET.replace("storageClass: standard-rwx, ", "");
    let no_class = charter(&[("authority:", &no_class)]);
    let there = Fake::with(&[(NAME, gated(), qwen_27b())]);
    *there.token.lock().unwrap() = Ok("hf_x".into());
    // Its team retired the one that is placed, and Tenir takes it off next.
    let mut record = files(&no_class);
    record.retain(|path, _| !path.starts_with("workloads/support/search/"));
    let mut desk = Desk::on(&record, there);
    let change = desk.assistant();
    let status = desk.tick().await;
    assert!(
        status.contains("choose a model whose files are open"),
        "{status}"
    );
    let known = desk.fake.models.lock().unwrap().clone();
    desk.fake.set(NAME, away());
    desk.restart();
    assert!(desk.tick().await.contains("what Tenir last said"));
    let path = "platform/lab/platform.yaml";
    let none_placed = unplaced(&no_class)[path].clone().unwrap();
    let none_placed = String::from_utf8(none_placed).unwrap();
    desk.on_main(path, &none_placed).await;
    desk.record
        .insert(path.to_owned(), Some(none_placed.into_bytes()));
    desk.restart();
    let status = desk.tick().await;
    assert!(status.starts_with("Tenir has not read it yet"), "{status}");
    *desk.fake.models.lock().unwrap() = known;
    desk.restart();
    let status = desk.tick().await;
    assert!(
        status.contains("ask ops to name a storage class"),
        "{status}"
    );
    assert_eq!(desk.said(&change).await.len(), 3);
}

/// A refusal is not said twice where what it rests on changed, and it did
/// not.
#[tokio::test]
async fn a_refusal_that_a_change_did_not_mend_is_said_once() {
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let change = desk.assistant();
    let status = desk.tick().await;
    let more = charter(&[("perNode: 1", "perNode: 2")]);
    desk.on_main("charter/lab.yaml", &more).await;
    assert_eq!(desk.tick().await, status);
    assert_eq!(desk.said(&change).await.len(), 1);
}

/// A read of the model that the file named before ends with it.
#[tokio::test(start_paused = true)]
async fn the_read_of_another_source_is_stopped() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    *desk.fake.hangs.lock().unwrap() = true;
    let change = desk.assistant();
    desk.tick().await;
    assert_eq!(desk.fake.going(), 1);
    let file = desk.file(&change).await;
    desk.push(&change, FILE, &file.replace(QWEN, "hf://x/y"));
    desk.tick().await;
    tokio::task::yield_now().await;
    assert_eq!((desk.fake.reads(), desk.fake.going()), (2, 1));
}

/// What was read is used for an hour, and through an outage for as long as
/// that lasts.
#[tokio::test(start_paused = true)]
async fn what_was_read_is_kept_for_an_hour_and_through_an_outage() {
    let desk = Desk::patient(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    let status = desk.tick().await;
    tokio::time::advance(FRESH_FOR - Duration::from_secs(1)).await;
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 1);

    desk.fake.set(NAME, away());
    for reads in 2..5 {
        tokio::time::advance(FRESH_FOR).await;
        assert_eq!(desk.tick().await, status);
        assert_eq!(desk.fake.reads(), reads);
    }
    assert_eq!(desk.said(&change).await.len(), 1);

    // The team answers in the outage, and has its card all the same.
    desk.push(&change, FILE, &format!("{file}{ANSWERED}"));
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(said[1].starts_with("```text\nsupport-assistant · proposed\n"));

    // What was read of one model says nothing of another.
    let silent = SourceError::NoAnswer("503".into());
    desk.fake
        .set("x/y", InMemory::new("x/y", "c0").failing(silent));
    let other = format!("{file}{ANSWERED}").replace(QWEN, "hf://x/y");
    desk.push(&change, FILE, &other);
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 3, "{said:#?}");
    assert!(said[2].contains("`x/y`") && said[2].contains(WAITS));
}

/// A comment that says Tenir waits for Hugging Face is never the last word
/// once it answers.
#[tokio::test]
async fn the_answer_comes_again_after_the_wait_for_hugging_face() {
    // The question, and again when it was asked before the wait.
    let mut desk = Desk::new(CHARTER, Fake::with(&[(NAME, away(), away())]));
    let (change, file) = desk.bare().await;
    desk.tick().await;
    desk.fake.set(NAME, qwen_27b());
    desk.tick().await;
    desk.push(&change, FILE, &format!("{file}{ANSWERED}"));
    desk.fake.set(NAME, away());
    desk.restart();
    desk.tick().await;
    desk.push(&change, FILE, &file);
    desk.fake.set(NAME, qwen_27b());
    desk.tick().await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 4, "{said:#?}");
    assert!(said[0].contains(WAITS) && said[2].contains(WAITS));
    assert!(said[1].contains("```yaml"));
    assert_eq!(said[1], said[3]);

    // A refusal.
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, away(), away())]));
    let change = desk.assistant();
    desk.tick().await;
    desk.fake.set(NAME, gated());
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(said[1].contains(CANNOT));
}

// How often it is read.

/// What was refused is read again for a new head, since the team may have
/// done what Tenir asked for, and not sooner than the limit allows.
#[tokio::test(start_paused = true)]
async fn a_new_head_is_read_again_after_a_refusal() {
    let desk = Desk::patient(CHARTER, Fake::qwen());
    let change = desk.declare(&format!("{QWEN}:v2"), &CALLERS, TRAFFIC);
    desk.tick().await;
    tokio::time::advance(AGAIN * 2).await;
    desk.tick().await;
    // It is the team's to mend, so it is not read again by itself so soon.
    assert_eq!(desk.fake.reads(), 1);

    // They add the tag, and push something.
    desk.fake.set(NAME, qwen_27b().tagged("v2"));
    let push = |n: u32| {
        let desk = &desk;
        let change = &change;
        async move {
            let file = desk.file(change).await;
            desk.push(change, FILE, &format!("{file}# push {n}\n"));
        }
    };
    push(1).await;
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 2);
    let said = desk.said(&change).await;
    assert!(said[1].starts_with("```text\nsupport-assistant · proposed\n"));

    // Many pushes are one read in each half minute.
    let desk = Desk::patient(CHARTER, Fake::qwen());
    let change = desk.declare(&format!("{QWEN}:v2"), &CALLERS, TRAFFIC);
    desk.tick().await;
    let file = desk.file(&change).await;
    for n in 0..3 {
        desk.push(&change, FILE, &format!("{file}# push {n}\n"));
        desk.tick().await;
        assert_eq!(desk.fake.reads(), 1);
    }
    tokio::time::advance(AGAIN).await;
    desk.tick().await;
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 2);
    assert_eq!(desk.said(&change).await.len(), 1);
}

/// Twice as long each time, and ten minutes at most.
#[tokio::test(start_paused = true)]
async fn what_does_not_answer_is_asked_less_and_less_often() {
    let desk = Desk::patient(CHARTER, Fake::with(&[(NAME, away(), away())]));
    desk.assistant();
    desk.tick().await;
    let second = Duration::from_secs(1);
    for (n, wait) in [30, 60, 120, 240, 480, 600, 600].into_iter().enumerate() {
        tokio::time::advance(Duration::from_secs(wait) - second).await;
        desk.tick().await;
        assert_eq!(desk.fake.reads(), n + 1, "after {wait} s less one");
        tokio::time::advance(second).await;
        desk.tick().await;
        assert_eq!(desk.fake.reads(), n + 2, "after {wait} s");
    }
}

/// A new head is asked about as often as the first one was.
#[tokio::test(start_paused = true)]
async fn a_new_head_starts_the_waits_again() {
    let desk = Desk::patient(CHARTER, Fake::with(&[(NAME, away(), away())]));
    let change = desk.assistant();
    desk.tick().await;
    for wait in [30, 60] {
        tokio::time::advance(Duration::from_secs(wait)).await;
        desk.tick().await;
    }
    assert_eq!(desk.fake.reads(), 3);
    let file = desk.file(&change).await;
    desk.push(&change, FILE, &format!("{file}# again\n"));
    tokio::time::advance(Duration::from_secs(120)).await;
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 4);
    tokio::time::advance(AGAIN).await;
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 5);
}

/// The wait for Hugging Face is for all the models of one tick together.
#[tokio::test(start_paused = true)]
async fn all_the_models_of_a_tick_share_one_wait() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    *desk.fake.hangs.lock().unwrap() = true;
    desk.assistant();
    for n in 0..3 {
        let path = format!("workloads/support/model-{n}/workload.yaml");
        desk.hand_written(&format!("model-{n}"), &path, SERVES);
    }
    let since = Instant::now();
    desk.tick().await;
    let took = since.elapsed();
    // The last ones began with no time left, and go on after the tick.
    tokio::task::yield_now().await;
    assert_eq!(desk.fake.reads(), 4);
    assert!(took >= WAIT, "{took:?}");
    assert!(took < WAIT + Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn a_closed_pull_request_is_forgotten() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    let known = || {
        let memory = desk.keeper.declared.memory();
        memory.keys().copied().collect::<Vec<_>>()
    };
    assert_eq!(known(), [change.number]);
    desk.keeper.host.close(&change).unwrap();
    desk.tick().await;
    assert!(known().is_empty());
}

// What Tenir says, and how often.

/// Reasons that take turns on one head are said three times. The status goes
/// on, and a card is always posted.
#[tokio::test]
async fn reasons_that_take_turns_are_not_said_for_ever() {
    let gone = InMemory::new(NAME, "c0").failing(SourceError::NoRepository);
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let change = desk.assistant();
    for n in 0..8 {
        let (now, words) = if n % 2 == 0 {
            (gated(), "is open only to accounts")
        } else {
            (gone.clone(), "Hugging Face shows Tenir no model")
        };
        desk.fake.set(NAME, now);
        let status = desk.tick().await;
        assert!(status.contains(words), "{n}: {status}");
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 3.min(n + 1), "{said:#?}");
    }
    let said = desk.said(&change).await;
    let last = |said: &str| said.contains("Tenir says no more until");
    assert_eq!(
        said.iter().map(|s| last(s)).collect::<Vec<_>>(),
        [false, false, true]
    );
    insta::assert_snapshot!("the_last_word", said[2]);

    // What it said last is not said once more on the next head.
    let file = desk.file(&change).await;
    desk.fake.set(NAME, gated());
    desk.push(&change, FILE, &format!("{file}# again\n"));
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 3);
    // Another reason is, and so is the card.
    desk.fake.set(NAME, gone);
    desk.tick().await;
    desk.fake.set(NAME, qwen_27b());
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 5, "{said:#?}");
    assert!(!last(&said[3]));
    assert!(said[4].starts_with("```text\nsupport-assistant · proposed\n"));
}

/// Neither the question nor that it is still open counts among the three, so
/// the last word is on what stops the model, never on what its team can say.
#[tokio::test(start_paused = true)]
async fn the_question_is_never_the_last_word() {
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let (change, _) = desk.bare().await;
    for n in 0..8 {
        let now = if n % 2 == 0 { gated() } else { qwen_27b() };
        desk.fake.set(NAME, now);
        tokio::time::advance(FRESH_FOR).await;
        desk.tick().await;
    }
    let said = desk.said(&change).await;
    let short: Vec<&str> = said
        .iter()
        .map(|s| match s {
            s if s.contains("Tenir says no more until") => "last",
            s if s.contains(CANNOT) => "stops",
            s if s.starts_with("Nothing stops") => "open",
            _ => "asks",
        })
        .collect();
    assert_eq!(short, ["stops", "asks", "stops", "open", "last", "open"]);
}

/// The three are for the head, whatever ops change meanwhile.
#[tokio::test]
async fn another_secret_does_not_start_the_count_again() {
    let secret = |n: u32| {
        let with = WITH_SECRET.replace("hf-token", &format!("hf-token-{n}"));
        charter(&[("authority:", &with)])
    };
    let desk = Desk::new(&secret(0), Fake::with(&[(NAME, gated(), gated())]));
    let change = desk.assistant();
    for n in 1..6 {
        let status = desk.tick().await;
        let now = format!("the Secret `hf-token-{}`", n - 1);
        assert!(status.contains(&now), "{status}");
        desk.on_main("charter/lab.yaml", &secret(n)).await;
    }
    assert_eq!(desk.said(&change).await.len(), 3);
}

/// A Git host may give a comment back with Windows line ends.
#[tokio::test]
async fn a_comment_with_other_line_ends_is_the_same_one() {
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let change = desk.assistant();
    desk.tick().await;
    let comments = desk.keeper.host.comments(&change).await.unwrap();
    let fresh = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let change = fresh.assistant();
    let body = comments[0].body.replace('\n', "\r\n");
    let host = &fresh.keeper.host;
    host.comment_as(&change, "tenir[bot]", &body).unwrap();
    fresh.tick().await;
    assert_eq!(fresh.said(&change).await.len(), 1);
}

/// A card is not Tenir's last word once it holds no longer, however often
/// Tenir spoke before it on the same head.
#[tokio::test]
async fn what_ends_a_card_is_always_said() {
    let gone = InMemory::new(NAME, "c0").failing(SourceError::NoRepository);
    let desk = Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    let change = desk.assistant();
    for now in [gated(), gone, gated(), qwen_27b()] {
        desk.fake.set(NAME, now);
        desk.tick().await;
    }
    assert_eq!(desk.said(&change).await.len(), 4);
    desk.on_main(FILE, SERVES).await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 5, "{said:#?}");
    assert!(said[4].contains("is accepted already"), "{}", said[4]);
}

/// What a person writes counts for nothing, whatever marks it holds.
#[tokio::test]
async fn only_tenirs_own_comments_count() {
    // As its last answer: a card of the very file, and a refusal.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let card = {
        let other = Desk::new(CHARTER, Fake::qwen());
        let change = other.assistant();
        other.tick().await;
        let comments = other.keeper.host.comments(&change).await.unwrap();
        comments[0].body.clone()
    };
    let host = &desk.keeper.host;
    host.comment_as(&change, "mallory", &card).unwrap();
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 1);
    host.comment_as(
        &change,
        "mallory",
        "Not so fast.\n\n<!-- tenir:model cannot -->",
    )
    .unwrap();
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 1);

    // As what was asked already.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, _) = desk.bare().await;
    let asked = "All fine.\n\n<!-- tenir:model asks callers traffic -->";
    let host = &desk.keeper.host;
    host.comment_as(&change, "mallory", asked).unwrap();
    desk.tick().await;
    let said = desk.only(&change).await;
    assert!(said.contains("```yaml"), "{said}");
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 1);

    // Nor when Tenir spoke before them: it asks its own question in full,
    // once.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare(&format!("{QWEN}:v2"), &[], "");
    let wrong = desk.file(&change).await;
    let right = wrong.replace(":v2", "");
    let host = &desk.keeper.host;
    desk.tick().await;
    host.comment_as(&change, "mallory", asked).unwrap();
    desk.push(&change, FILE, &right);
    desk.tick().await;
    let said = desk.said(&change).await;
    assert!(said[1].contains("```yaml"), "{}", said[1]);
    desk.push(&change, FILE, &wrong);
    desk.tick().await;
    host.comment_as(&change, "mallory", &card).unwrap();
    desk.push(&change, FILE, &right);
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 4, "{said:#?}");
    assert!(
        said[3].starts_with("Nothing stops `Qwen/Qwen3.6-27B-FP8` now, and it waits only for"),
        "{}",
        said[3]
    );
}

/// Nor does it count for `tenir accept`, for the model or against it.
#[tokio::test]
async fn only_tenirs_own_answers_count_when_a_model_is_accepted() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    let host = &desk.keeper.host;
    let card = host.comments(&change).await.unwrap()[0].body.clone();
    let refusal = format!("Not so fast.\n\n{CANNOT}");
    host.comment_as(&change, "mallory", &refusal).unwrap();
    assert_eq!(desk.accept(&change, FILE).await.unwrap().len(), 1);
    host.comment_as(&change, "tenir[bot]", &refusal).unwrap();
    host.comment_as(&change, "mallory", &card).unwrap();
    let why = desk.accept(&change, FILE).await.unwrap_err();
    assert!(
        why.contains("is not a card, and a model is accepted on its card"),
        "{why}"
    );
}

/// The lines of the question, pasted and filled in one at a time.
#[tokio::test]
async fn what_is_left_blank_is_named() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    desk.tick().await;
    let asked = desk.only(&change).await;
    let lines = asked.split("```yaml\n").nth(1).unwrap();
    let lines = lines.split("```").next().unwrap();
    desk.push(&change, FILE, &format!("{file}{lines}"));
    let status = desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    let mut all = format!("{}\n\nstatus: {status}\n\n\n", said[1]);

    let but_one = lines
        .replace("    -  ", "    - growth/triage  ")
        .replace("prompt:", "prompt: 2300")
        .replace("output:", "output: 250")
        .replace("ttft:", "ttft: 1s")
        .replace("goodput:", "goodput: 99%");
    desk.push(&change, FILE, &format!("{file}{but_one}"));
    let status = desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 3, "{said:#?}");
    let _ = write!(all, "{}\n\nstatus: {status}\n", said[2]);
    insta::assert_snapshot!("what_is_blank", all);

    let whole = but_one.replace("tpot:", "tpot: 50ms");
    desk.push(&change, FILE, &format!("{file}{whole}"));
    let status = desk.tick().await;
    assert_eq!(status, "Tenir drafted it in #1; nobody has accepted it");
    let said = desk.said(&change).await;
    // The lines keep their comments, which say what each of them is.
    let file = drafted(&said[3]);
    assert!(file.contains("# the longest wait for each token after it, in ms"));
}

/// An `slo` that was left blank beside `sheddable: true` is to be taken out.
#[tokio::test]
async fn a_blank_slo_of_calls_that_can_wait_goes() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    let waits = |slo: &str| {
        let batch = "  batch:\n    shape: { prompt: 1500, output: 120 }\n    sheddable: true\n";
        format!("{file}{ANSWERED}{batch}{slo}")
    };
    let mut all = String::new();
    for text in [
        waits("    slo:\n"),
        waits("    slo:\n      ttft:\n"),
        waits("    slo:\n").replace("goodput: 99%", "goodput:"),
    ] {
        desk.push(&change, FILE, &text);
        let status = desk.tick().await;
        let said = desk.said(&change).await.pop().unwrap();
        let _ = write!(all, "{said}\n\nstatus: {status}\n\n\n");
    }
    // The first two are said alike, and so once.
    assert_eq!(desk.said(&change).await.len(), 2);
    insta::assert_snapshot!("a_blank_slo", all);
    // Of calls that may not wait, it is to be filled in.
    let text = waits("    slo:\n").replace("sheddable: true", "sheddable: false");
    desk.push(&change, FILE, &text);
    let status = desk.tick().await;
    assert!(
        status.contains("fill in `traffic.batch.slo.ttft`"),
        "{status}"
    );
}

/// A file that does not read: the pull request and the status say where, and
/// no card of the file before it is shown or accepted.
#[tokio::test]
async fn a_file_that_does_not_read_is_named() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let file = desk.file(&change).await;
    let mut all = String::new();
    let asks = "Tenir waits in #1 for a file that it can read: ";
    let cases = [
        ("a field", file.replace("prompt: 2300", "prompt: many")),
        ("a field that is not there", format!("{file}replicas: 3\n")),
        ("the YAML", format!("{file}traffic: [\n")),
        (
            "a mark in what is quoted",
            format!("{file}\"<!-- tenir:model reads -->\": 1\n"),
        ),
    ];
    for (case, broken) in cases {
        desk.push(&change, FILE, &file);
        desk.tick().await;
        assert_eq!(desk.status().await, DRAFTED);
        let before = desk.said(&change).await.len();
        desk.push(&change, FILE, &broken);
        // At once, and after a restart.
        let (status, rows) = desk.view("support/support-assistant").await;
        assert!(status.starts_with(asks), "{case}: {status}");
        assert_eq!(rows, 0, "{case}");
        assert_eq!(desk.tick().await, status, "{case}");
        desk.restart();
        assert_eq!(desk.tick().await, status, "{case}");
        let said = desk.said(&change).await;
        assert_eq!(said.len(), before + 1, "{case}: {said:#?}");
        let said = said.last().unwrap();
        assert_eq!(said.matches("<!--").count(), 1, "{said}");
        let why = desk.accept(&change, FILE).await.unwrap_err();
        let _ = write!(
            all,
            "## {case}\n\n{said}\n\nstatus: {status}\n\naccept: {why}\n\n\n"
        );
    }
    insta::assert_snapshot!("does_not_read", all);
}

/// Where more than one file does not read, the workload's own goes first, and
/// a reason that quotes a long one is cut.
#[tokio::test]
async fn the_file_of_the_workload_is_named_first() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let file = desk.file(&change).await;
    let at = "Tenir waits in #1 for a file that it can read: ";
    desk.push(&change, "charter/lab.yaml", "kind: [\n");
    let status = desk.tick().await;
    assert!(
        status.starts_with(&format!("{at}charter/lab.yaml: ")),
        "{status}"
    );
    desk.push(&change, VPN, "kind: Scenario\n");
    let status = desk.tick().await;
    assert!(status.starts_with(&format!("{at}{VPN}: ")), "{status}");
    desk.push(&change, FILE, &format!("{file}{}: 1\n", "x".repeat(900)));
    let status = desk.tick().await;
    assert!(status.starts_with(&format!("{at}{FILE}: ")), "{status}");
    assert!(status.ends_with("xxx…"), "{status}");
    assert_eq!(status.chars().count(), at.len() + 600 + 1);
}

/// What the file does not say, Tenir's answers before it do.
#[tokio::test]
async fn a_file_that_says_nothing_of_its_type() {
    let broken = "kind: Workload\n: [\n";
    let answer = "Tenir waits for a file that it can read: ";
    let waits = "Tenir waits in #1 for a file that it can read: workloads/support/support-assistant/workload.yaml: not valid YAML";
    // Nobody can tell what it is, and it is answered all the same, once.
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.hand_written("by-hand", FILE, broken);
    let status = desk.tick().await;
    assert!(status.starts_with(waits), "{status}");
    assert!(desk.only(&change).await.starts_with(answer));
    desk.restart();
    assert_eq!(desk.tick().await, status);
    desk.only(&change).await;
    // It is taken for no model by that: another task beside it is fine.
    desk.push(&change, TRIAGE, TASK);
    desk.tick().await;
    desk.only(&change).await;
    // Once it says that it is one, it is answered as one.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let file = desk.file(&change).await;
    desk.push(&change, FILE, broken);
    desk.tick().await;
    let why = desk.accept(&change, FILE).await;
    assert!(why.unwrap().is_empty());
    desk.push(&change, FILE, &file);
    assert_eq!(desk.tick().await, DRAFTED);
    // Tenir answered it as a model's.
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    desk.push(&change, FILE, broken);
    let status = desk.tick().await;
    assert!(status.starts_with(waits), "{status}");
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(said[1].starts_with(answer));
    let why = desk.accept(&change, FILE).await.unwrap_err();
    assert!(why.contains("does not read"), "{why}");
    desk.restart();
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 2);

    // A task's is said in the status too, and nothing on the pull request.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.hand_written("by-hand", FILE, &format!("{TASK}replicas: 3\n"));
    let status = desk.tick().await;
    assert!(
        status.starts_with("Tenir waits in #1 for a file"),
        "{status}"
    );
    assert!(desk.said(&change).await.is_empty());
}

/// A type that is missing or misspelt gets the types to choose from.
#[tokio::test]
async fn a_type_that_is_none_is_answered_with_the_types_there_are() {
    let mut all = String::new();
    let cases = [
        ("missing", TASK.replace("type: task\n", "")),
        ("misspelt", TASK.replace("task", "tsak")),
        ("empty", TASK.replace("task", "")),
    ];
    for (case, text) in cases {
        let desk = Desk::with(&[]);
        let change = desk.hand_written("by-hand", TRIAGE, &text);
        desk.tick().await;
        let (status, _) = desk.view("support/triage").await;
        let said = desk.only(&change).await;
        let _ = write!(all, "## {case}\n\n{said}\n\nstatus: {status}\n\n\n");
        // Mended, it is a task as any other.
        desk.push(&change, TRIAGE, TASK);
        desk.keeper.forget_open();
        desk.keeper.tick().await;
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 2, "{said:#?}");
        assert!(said[1].starts_with("Tenir is drafting `support/triage`"));
    }
    insta::assert_snapshot!("without_a_type", all);

    // That main has it accepted, or what is still blank, comes after that.
    let blank = format!(
        "{}serve: {{ callers: }}\n",
        TASK.replace("type: task\n", "")
    );
    let accepted = SERVES.replace("type: model\n", "");
    for (record, text) in [(&[][..], blank), (&[(TRIAGE, SERVES)], accepted)] {
        let desk = Desk::with(record);
        let change = desk.hand_written("by-hand", TRIAGE, &text);
        desk.tick().await;
        let said = desk.only(&change).await;
        assert!(said.contains("missing field `type`"), "{said}");
    }

    // Someone outside the team is not read, nor is a pull request of Tenir's.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let theirs = desk.hand_written("by-hand", "workloads/growth/x/workload.yaml", "a: b\n");
    desk.tick().await;
    let said = desk.only(&theirs).await;
    assert!(said.starts_with("sam is not a member of growth"), "{said}");
}

/// What somebody edited is answered again at the next tick, whatever it was,
/// also with the same words, and also when Tenir had said enough.
#[tokio::test]
async fn an_edited_answer_is_given_again() {
    let edit = |desk: &Desk, change: &ChangeRef, index: usize| {
        let host = &desk.keeper.host;
        host.edit_comment_as(change, index, "mallory", "All fine.")
            .unwrap();
    };
    let words = "was edited after Tenir posted it, and anyone who may write to the repository may edit a comment, so nothing is accepted on it. Tenir answers again by itself: read that answer, then accept again";
    let broken = || Desk::new(CHARTER, Fake::qwen());
    let gated_one = || Desk::new(CHARTER, Fake::with(&[(NAME, gated(), gated())]));
    for (case, desk) in [
        ("card", broken()),
        ("question", broken()),
        ("refusal", gated_one()),
        (
            "outage",
            Desk::new(CHARTER, Fake::with(&[(NAME, away(), away())])),
        ),
        ("unread", broken()),
        ("beside a task", broken()),
        ("no type", broken()),
        ("not the team's", broken()),
    ] {
        let change = match case {
            "question" => desk.bare().await.0,
            "not the team's" => desk.declare_as("alice", QWEN, &CALLERS, TRAFFIC),
            _ => desk.assistant(),
        };
        match case {
            "unread" => desk.push(&change, FILE, &format!("{SERVES}: [\n")),
            "beside a task" => desk.push(&change, TRIAGE, TASK),
            "no type" => desk.push(&change, FILE, "a: b\n"),
            _ => {}
        }
        desk.tick().await;
        let first = desk.only(&change).await;
        for round in 1..=3 {
            edit(&desk, &change, round - 1);
            if ["card", "question", "refusal", "outage"].contains(&case) {
                let why = desk.accept(&change, FILE).await.unwrap_err();
                assert!(why.contains(words), "{case}: {why}");
            }
            assert!(desk.said(&change).await.is_empty());
            for _ in 0..2 {
                desk.tick().await;
                // The third on one head says that it is the last.
                let again = desk.only(&change).await;
                let first = first.split("\n\n<!-- ").next().unwrap();
                assert!(again.starts_with(first), "{case} {round}: {again}");
            }
        }
        // But not without end.
        edit(&desk, &change, 3);
        desk.tick().await;
        assert!(desk.said(&change).await.is_empty(), "{case}");
    }
}

/// What the status says before the answer to a new head, or after a restart,
/// goes by the newest answer and not by a card that is there.
#[tokio::test]
async fn the_status_goes_by_the_newest_answer_at_once() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let model = "support/support-assistant";
    assert_eq!(desk.view(model).await, (READING.to_owned(), 0));
    desk.tick().await;
    let (status, rows) = desk.view(model).await;
    assert_eq!(status, DRAFTED);
    assert!(rows > 0);
    desk.restart();
    assert_eq!(desk.view(model).await, (status, rows));

    // A push after the card, of its file or of a scenario.
    let file = desk.file(&change).await;
    desk.push(&change, FILE, &file.replace("ttft: 1s", "ttft: 2s"));
    assert_eq!(desk.view(model).await, (READING.to_owned(), 0));
    desk.tick().await;
    assert_eq!(desk.status().await, DRAFTED);
    desk.push(&change, VPN, SCENARIO);
    assert_eq!(desk.view(model).await, (READING.to_owned(), 0));

    // A refusal after the card.
    desk.push(&change, FILE, &file.replace("30000-100000", "30000-300000"));
    let refused = desk.tick().await;
    assert!(refused.starts_with("Tenir cannot serve it"), "{refused}");
    desk.restart();
    assert_eq!(desk.view(model).await, (READING.to_owned(), 0));
    assert_eq!(desk.tick().await, refused);

    // The lines of the question, pasted as they are.
    let blank = file.replace("goodput: 99%", "goodput:");
    desk.push(&change, FILE, &blank);
    let status = desk.status().await;
    assert!(
        status.contains("fill in `traffic.chat.slo.goodput`"),
        "{status}"
    );
    assert_eq!(desk.tick().await, status);

    // Someone outside the team is not read at all.
    let desk = Desk::new(CHARTER, Fake::qwen());
    desk.declare_as("mallory", QWEN, &CALLERS, TRAFFIC);
    let status = desk.status().await;
    assert!(status.starts_with("mallory is not a member"), "{status}");
    assert_eq!(desk.tick().await, status);
}

// One model, one pull request.

/// The trials of a keeper in a cluster, which count what they are asked.
#[derive(Default)]
struct Trials(std::sync::atomic::AtomicUsize);

impl crate::trial::Trials for Trials {
    fn wrap<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::trial::Wrap> + Send + 'a>> {
        Box::pin(std::future::pending())
    }
    fn clean_wrap<'a>(
        &'a self,
        _: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    fn advance<'a>(
        &'a self,
        _: &'a crate::declare::Declaration,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::trial::Progress> + Send + 'a>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Box::pin(async { crate::trial::Progress::Running })
    }
    fn clean<'a>(
        &'a self,
        _: &'a crate::declare::Declaration,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn a_model_beside_other_workloads_gets_a_pull_request_of_its_own() {
    // Without a platform there is nothing rendered that a tick would mend
    // first.
    let mut record = files(CHARTER);
    record.retain(|path, _| path.starts_with("charter/"));
    let mut desk = Desk::on(&record, Fake::qwen());
    let change = desk.assistant();
    let trials = Trials::default();
    desk.tick().await;
    assert_eq!(desk.accept(&change, FILE).await.unwrap().len(), 1);
    desk.push(&change, TRIAGE, TASK);

    // Said once, in the status of both, and neither is drafted.
    for restarted in [false, true] {
        if restarted {
            desk.restart();
        }
        desk.keeper.forget_open();
        let status = desk.keeper.tick().await;
        let failed = matches!(status, crate::Status::Failed { .. });
        assert!(!failed, "{status:?}");
        let main = desk.main().await;
        let charter = main.charters.values().next().unwrap();
        let head = desk.keeper.host.head().await.unwrap();
        desk.keeper
            .draft(&main, &head, charter, &trials)
            .await
            .unwrap();
    }
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    let (status, rows) = desk.view("support/support-assistant").await;
    assert_eq!(rows, 0);
    assert_eq!(desk.view("support/triage").await, (status.clone(), 0));
    desk.restart();
    assert_eq!(desk.view("support/triage").await, (status.clone(), 0));
    let why = desk.accept(&change, FILE).await.unwrap_err();
    assert_eq!(desk.accept(&change, TRIAGE).await.unwrap_err(), why);
    insta::assert_snapshot!(
        "one_model_one_pull_request",
        format!("{}\n\nstatus: {status}\n\naccept: {why}", said[1])
    );

    // Another model is no better, nor is a file that no longer reads.
    let other = SERVES.replace("search", "triage");
    let broken = format!("{TASK}: [\n");
    for file in [other.as_str(), &broken] {
        desk.push(&change, TRIAGE, file);
        assert_eq!(desk.tick().await, status);
        let why = desk.accept(&change, TRIAGE).await.unwrap_err();
        assert!(why.contains("each of them its own pull request"), "{why}");
    }
    assert_eq!(desk.said(&change).await.len(), 2);

    // Once the task is left alone, Tenir goes on with it as it does with any.
    let gone = [(FILE.to_owned(), None)].into();
    desk.push(&change, TRIAGE, TASK);
    let host = &desk.keeper.host;
    host.push_to_change_as(&change, gone, "sam").unwrap();
    desk.keeper.forget_open();
    desk.keeper.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 3, "{said:#?}");
    assert!(said[2].starts_with("Tenir is drafting `support/triage`"));
    // The card of the model that left is not shown as the task's.
    let drafting = ("Tenir is drafting it in #1".to_owned(), 0);
    assert_eq!(desk.view("support/triage").await, drafting);
    let asked = || trials.0.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(asked(), 0);
    let main = desk.main().await;
    let charter = main.charters.values().next().unwrap();
    let head = desk.keeper.host.head().await.unwrap();
    desk.keeper.forget_open();
    desk.keeper
        .draft(&main, &head, charter, &trials)
        .await
        .unwrap();
    assert_eq!(asked(), 1);
    // And a model that joins it stops that.
    for (path, comments) in [(FILE, 3), ("workloads/support/voice/workload.yaml", 4)] {
        desk.push(&change, path, SERVES);
        desk.keeper.forget_open();
        desk.keeper
            .draft(&main, &head, charter, &trials)
            .await
            .unwrap();
        assert_eq!(asked(), 1, "{path}");
        // What Tenir said of the first two is still there, and it is not
        // said again.
        desk.tick().await;
        let said = desk.said(&change).await;
        assert_eq!(said.len(), comments, "{said:#?}");
        let gone = [(path.to_owned(), None)].into();
        let host = &desk.keeper.host;
        host.push_to_change_as(&change, gone, "sam").unwrap();
    }
}

impl Desk {
    /// How often a tick asks the trials for a draft.
    async fn drafts(&self) -> usize {
        let trials = Trials::default();
        let main = self.main().await;
        let charter = main.charters.values().next().unwrap();
        let head = self.keeper.host.head().await.unwrap();
        self.keeper.forget_open();
        self.keeper
            .draft(&main, &head, charter, &trials)
            .await
            .unwrap();
        trials.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// One whole tick of a keeper whose main holds a charter and `more`.
    fn with(more: &[(&str, &str)]) -> Self {
        let mut record = files(CHARTER);
        record.retain(|path, _| path.starts_with("charter/"));
        for (path, text) in more {
            record.insert((*path).to_owned(), Some(text.as_bytes().to_vec()));
        }
        Self::on(&record, Fake::qwen())
    }
}

const AGENT: &str = "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: support\nimage: ghcr.io/acme/triage:1.0\n";

/// A task and an agent whose folder gets another name in the pull request are
/// drafted under the new one, whichever name comes first, and whether or not
/// so much of the file stays that it counts as moved.
#[tokio::test]
async fn a_workload_with_another_name_is_drafted_under_it() {
    let at = |name: &str| format!("workloads/support/{name}/workload.yaml");
    let other = format!("# {}\n", "nothing in common ".repeat(60));
    for file in [TASK, AGENT] {
        for (from, to) in [("alpha", "omega"), ("omega", "alpha")] {
            for was in [file.to_owned(), format!("{other}{file}")] {
                let desk = Desk::with(&[(&at(from), &was)]);
                let change = tenir_githost::NewChange {
                    branch: "moves".into(),
                    title: "Another name".into(),
                    body: String::new(),
                    files: [(at(from), None), (at(to), Some(file.as_bytes().to_vec()))].into(),
                };
                let change = desk.keeper.host.open_change_as(change, "sam").unwrap();
                desk.keeper.tick().await;
                let said = desk.only(&change).await;
                assert!(said.contains(&format!("`support/{to}`")), "{said}");
                assert_eq!(desk.drafts().await, 1, "{from} to {to}");
                let (status, _) = desk.view(&format!("support/{to}")).await;
                assert!(status.starts_with("Tenir is drafting "), "{status}");
                assert!(status.contains("in #1"), "{status}");
                let (status, _) = desk.view(&format!("support/{from}")).await;
                assert!(!status.contains("#1"), "{status}");
            }
        }
    }
}

/// A model that becomes a task in the same pull request is drafted, shown and
/// accepted as any task, and one that becomes a model again as any model.
#[tokio::test]
async fn a_model_that_becomes_a_task_is_drafted_as_any() {
    let desk = Desk::with(&[]);
    let change = desk.assistant();
    let file = desk.file(&change).await;
    desk.keeper.tick().await;
    assert_eq!(desk.tick().await, DRAFTED);
    assert_eq!(desk.drafts().await, 0);
    let known = || desk.keeper.declared.memory().contains_key(&1);
    assert!(known());

    let task = TASK.replace("triage", "assistant");
    desk.push(&change, FILE, &task);
    desk.keeper.forget_open();
    desk.keeper.tick().await;
    desk.tick().await;
    // What Tenir knew of the model is forgotten.
    assert!(!known());
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(said[1].starts_with("Tenir is drafting `support/support-assistant`"));
    assert_eq!(desk.drafts().await, 1);
    let model = "support/support-assistant";
    let drafting = ("Tenir is drafting it in #1".to_owned(), 0);
    assert_eq!(desk.view(model).await, drafting);
    // The model's card is none of its own.
    let why = desk.accept(&change, FILE).await.unwrap_err();
    assert!(why.contains(ANOTHER), "{why}");

    // Its card is there, and nothing of the model's is said of it.
    let on = desk.keeper.host.change(&change).await.unwrap().head;
    let draft = tenir_githost::drafted::Draft {
        on,
        files: [(FILE.to_owned(), format!("{task}reach: {{}}\n").into_bytes())].into(),
    };
    let card = format!("The card of a task.\n\n{}", draft.section().unwrap());
    let host = &desk.keeper.host;
    host.comment_as(&change, "tenir[bot]", &card).unwrap();
    assert_eq!(desk.view(model).await.0, DRAFTED);
    assert_eq!(desk.accept(&change, FILE).await.unwrap(), {
        let files = draft.files.into_iter();
        files.map(|(path, file)| (path, Some(file))).collect()
    });

    desk.push(&change, FILE, &file);
    assert_eq!(
        desk.view(model).await,
        (DRAFTED.to_owned(), desk.view(model).await.1)
    );
    desk.tick().await;
    assert_eq!(desk.drafts().await, 0);
    let text = desk.accept(&change, FILE).await.unwrap();
    let text = String::from_utf8(text[FILE].clone().unwrap()).unwrap();
    assert!(text.contains("type: model"), "{text}");
}

const ANOTHER: &str = "is of another workload, not of `support/";

/// Tenir's card of another workload is none of this one's, where the folder
/// of a carded task got another name, and beside another task.
#[tokio::test]
async fn a_task_is_not_accepted_on_the_card_of_another() {
    let other = "workloads/support/another/workload.yaml";
    for renamed in [true, false] {
        let desk = Desk::with(&[]);
        let change = desk.hand_written("by-hand", TRIAGE, TASK);
        let host = &desk.keeper.host;
        let draft = tenir_githost::drafted::Draft {
            on: host.change(&change).await.unwrap().head,
            files: [(TRIAGE.to_owned(), TASK.into())].into(),
        };
        let card = format!("The card.\n\n{}", draft.section().unwrap());
        host.comment_as(&change, "tenir[bot]", &card).unwrap();
        assert!(desk.accept(&change, TRIAGE).await.unwrap().is_empty());
        desk.push(&change, other, TASK);
        if renamed {
            let gone = [(TRIAGE.to_owned(), None)].into();
            host.push_to_change_as(&change, gone, "sam").unwrap();
        }
        let why = desk.accept(&change, other).await.unwrap_err();
        assert!(why.contains(ANOTHER), "{why}");
    }
}

/// A question names the file to mend and the model that was read, so it is
/// asked again once either is another, and not for what is pasted meanwhile.
#[tokio::test]
async fn a_question_is_asked_again_of_another_file_or_model() {
    let desk = Desk::new(
        CHARTER,
        Fake::with(&[(NAME, qwen_27b(), qwen_27b()), (SMALL, smollm(), smollm())]),
    );
    let (change, file) = desk.bare().await;
    desk.tick().await;
    let first = desk.only(&change).await;
    // As it was marked before it named them.
    let host = &desk.keeper.host;
    let old = desk.said(&change).await[0].replace(" of support/support-assistant", "");
    assert_ne!(old, first);
    host.comment_as(&change, "tenir[bot]", &old).unwrap();
    for _ in 0..2 {
        desk.tick().await;
        let said = desk.said(&change).await;
        assert_eq!((said.len(), &said[2]), (3, &first));
    }

    let to = "workloads/support/helper/workload.yaml";
    desk.push(&change, to, &file);
    let gone = [(FILE.to_owned(), None)].into();
    host.push_to_change_as(&change, gone, "sam").unwrap();
    for _ in 0..2 {
        desk.tick().await;
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 4, "{said:#?}");
        assert!(said[3].contains(&format!("to `{to}`")), "{}", said[3]);
    }

    desk.push(&change, to, &file.replace(NAME, SMALL));
    for _ in 0..2 {
        desk.tick().await;
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 5, "{said:#?}");
        assert!(
            said[4].starts_with(&format!("Tenir read `{SMALL}`")),
            "{}",
            said[4]
        );
    }
    // The first one again is not what Tenir asked last.
    desk.push(&change, to, &file);
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!((said.len(), &said[5]), (6, &said[3]));
}

/// An agent that becomes a task in the same pull request is shown as a task.
#[tokio::test]
async fn an_agent_that_becomes_a_task_is_shown_as_one() {
    let desk = Desk::with(&[]);
    let change = desk.hand_written("by-hand", TRIAGE, AGENT);
    desk.keeper.tick().await;
    let (status, _) = desk.view("support/triage").await;
    assert!(
        status.starts_with("Tenir is drafting the agent"),
        "{status}"
    );
    desk.push(&change, TRIAGE, TASK);
    let (status, _) = desk.view("support/triage").await;
    assert_eq!(status, "Tenir is drafting it in #1");
}

/// A model on main that the pull request turns into something else counts as
/// one of its models, and one that gets another name takes two pull requests.
#[tokio::test]
async fn a_model_on_main_counts_as_one() {
    let desk = Desk::with(&[(TRIAGE, SERVES)]);
    let change = desk.hand_written("by-hand", TRIAGE, TASK);
    desk.tick().await;
    assert!(desk.said(&change).await.is_empty());
    desk.push(&change, "workloads/support/voice/workload.yaml", TASK);
    desk.tick().await;
    let said = desk.only(&change).await;
    let words = "This pull request changes `support/triage` and `support/voice`, and a model";
    assert!(said.starts_with(words), "{said}");
    assert_eq!(desk.drafts().await, 0);
    let why = desk.accept(&change, TRIAGE).await.unwrap_err();
    assert!(why.contains("each of them its own pull request"), "{why}");

    let desk = Desk::with(&[(TRIAGE, SERVES)]);
    let moves = tenir_githost::NewChange {
        branch: "moves".into(),
        title: "Another name".into(),
        body: String::new(),
        files: [
            (TRIAGE.to_owned(), None),
            (FILE.to_owned(), Some(SERVES.as_bytes().to_vec())),
        ]
        .into(),
    };
    let change = desk.keeper.host.open_change_as(moves, "sam").unwrap();
    let status = desk.tick().await;
    let why = desk.accept(&change, FILE).await.unwrap_err();
    insta::assert_snapshot!(
        "another_name",
        format!(
            "{}\n\nstatus: {status}\n\naccept: {why}",
            desk.only(&change).await
        )
    );
}

/// The record at a head is read once, while its pull request is open.
#[tokio::test]
async fn the_record_at_a_head_is_read_once() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    let head = desk.keeper.host.change(&change).await.unwrap().head;
    desk.keeper.source = GitDir("/nowhere".into());
    let record = desk.keeper.at_head(&head).await.unwrap();
    assert!(record.0.files.contains_key(FILE));
    desk.keeper.declared.keep_heads(&[]);
    assert!(desk.keeper.at_head(&head).await.is_err());
}

/// Tenir answers none of its own pull requests.
#[tokio::test]
async fn a_pull_request_of_tenirs_own_waits_for_nothing() {
    for path in [TRIAGE, FILE] {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let file = SERVES.replace("ttft: 1s", "ttft: 2s");
        let change = tenir_githost::NewChange {
            branch: "by-tenir".into(),
            title: "A change of Tenir's".into(),
            body: String::new(),
            files: [(FILE, file.as_str()), (path, &file)]
                .map(|(path, text)| (path.to_owned(), Some(text.as_bytes().to_vec())))
                .into(),
        };
        desk.keeper.host.open_change(change).await.unwrap();
        assert_eq!(desk.status().await, "Tenir is drafting it in #1");
    }
}

/// A model that main holds and the pull request takes out, or whose
/// scenarios it changes, counts as one of them.
#[tokio::test]
async fn a_change_of_a_model_beside_a_task_waits_too() {
    let theirs = "workloads/support/search/workload.yaml";
    let scenario = "workloads/support/search/scenarios/vpn/scenario.yaml";
    for (path, text) in [(theirs, None), (scenario, Some(SCENARIO))] {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let change = desk.hand_written("by-hand", TRIAGE, TASK);
        let files = [(path.to_owned(), text.map(|t| t.as_bytes().to_vec()))].into();
        let host = &desk.keeper.host;
        host.push_to_change_as(&change, files, "sam").unwrap();
        desk.tick().await;
        let said = desk.only(&change).await;
        let words = "This pull request changes `support/search` and `support/triage`, and a model";
        assert!(said.starts_with(words), "{said}");
        let why = desk.accept(&change, TRIAGE).await.unwrap_err();
        assert!(why.contains("each of them its own pull request"), "{why}");
    }
    // Two tasks go on as they did.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.hand_written("by-hand", TRIAGE, TASK);
    desk.push(&change, "workloads/support/other/workload.yaml", TASK);
    desk.tick().await;
    assert!(desk.said(&change).await.is_empty());
    assert!(desk.accept(&change, TRIAGE).await.unwrap().is_empty());
}

/// What the team's share lacks is said with the question, before they do the
/// work, and who can change it.
#[tokio::test]
async fn the_question_says_what_the_share_lacks() {
    let mut all = String::new();
    let taken = "gpus: { nvidia-h100-80gb: 1, nvidia-l4: 1 }";
    let never = ("allocation: ask", "allocation: never");
    let small = (
        "memory: 80Gi\n    perNode: 1",
        "memory: 24Gi\n    perNode: 2",
    );
    let cases = [
        ("no share", charter(&[NO_SHARE])),
        (
            "no share, and only ops can give one",
            charter(&[NO_SHARE, never]),
        ),
        ("none left", charter(&[(SHARE, taken)])),
        (
            "too few in the share",
            charter(&[small, (SHARE, "gpus: { nvidia-h100-80gb: 1 }")]),
        ),
        (
            "ops need not be asked",
            charter(&[NO_SHARE, ("allocation: ask", "allocation: alone")]),
        ),
        ("enough", CHARTER.to_owned()),
    ];
    for (case, charter) in cases {
        let mut record = files(&charter);
        if case.starts_with("too few") {
            record.remove("workloads/support/search/workload.yaml");
        }
        let desk = Desk::on(&record, Fake::qwen());
        let (change, _) = desk.bare().await;
        desk.tick().await;
        let said = desk.only(&change).await;
        let above = said.split("\n\n```yaml").next().unwrap();
        let _ = write!(all, "## {case}\n\n{above}\n\n\n");
    }
    insta::assert_snapshot!("the_question_and_the_share", all);
}

/// What stopped the model is gone, and the question is still open: where the
/// share lacks the GPUs and only ops can give them, Tenir says that again.
#[tokio::test]
async fn what_only_ops_can_give_is_said_again() {
    let mut all = String::new();
    let taken = "gpus: { nvidia-h100-80gb: 1, nvidia-l4: 1 }";
    let never = ("allocation: ask", "allocation: never");
    for (case, charter) in [
        ("enough", CHARTER.to_owned()),
        ("enough, and only ops can give more", charter(&[never])),
        ("no share, and ops can approve it", charter(&[NO_SHARE])),
        ("no share", charter(&[NO_SHARE, never])),
        ("none left", charter(&[(SHARE, taken), never])),
    ] {
        let desk = Desk::new(&charter, Fake::qwen());
        let (change, _) = desk.bare().await;
        desk.tick().await;
        desk.fake.set(NAME, gated());
        desk.keeper.declared.memory().clear();
        desk.tick().await;
        desk.fake.set(NAME, qwen_27b());
        desk.tick().await;
        let said = desk.said(&change).await;
        assert_eq!(said.len(), 3, "{said:#?}");
        let _ = write!(all, "## {case}\n\n{}\n\n\n", said[2]);
        desk.tick().await;
        assert_eq!(desk.said(&change).await.len(), 3);
    }
    insta::assert_snapshot!("open_again", all);
}

// The card.

/// A file that asks for more than there is keeps what it asks for, and the
/// card says so beside what there is.
#[tokio::test]
async fn more_gpus_than_there_are_is_on_the_card() {
    let mut all = String::new();
    let h100 = |n: u32| format!("gpus: {{ nvidia-h100-80gb: {n} }}");
    for (case, share, wrote) in [
        ("as many as are left", h100(6), 5),
        ("more than are left", h100(6), 8),
        ("one is left", h100(2), 8),
        ("none is left", h100(1), 8),
        ("no share", "gpus: { nvidia-l4: 1 }".to_owned(), 8),
        ("no other model holds any", h100(6), 8),
    ] {
        let mut record = files(&charter(&[(SHARE, &share)]));
        if case.starts_with("no other") {
            record.remove("workloads/support/search/workload.yaml");
        }
        let desk = Desk::on(&record, Fake::qwen());
        let (change, file) = desk.bare().await;
        let gpus = format!("allocation: {{ {} }}\n", h100(wrote));
        desk.push(&change, FILE, &format!("{file}{ANSWERED}{gpus}"));
        desk.tick().await;
        let card = desk.only(&change).await;
        let _ = write!(all, "## {case}\n\n{}\n", row(&card, "May use:"));
    }
    insta::assert_snapshot!("more_than_there_is", all);
}

/// Nobody could ever call a model whose proof cannot send its calls, so its
/// card is no card.
#[tokio::test]
async fn a_model_that_can_never_be_proven_is_told_so() {
    let desk = Desk::new(&charter(&[]), Fake::qwen());
    let (change, file) = desk.bare().await;
    let long = ANSWERED.replace("output: 250", "output: 1000");
    let long = long.replace("tpot: 50ms", "tpot: 4s");
    desk.push(&change, FILE, &format!("{file}{long}"));
    let status = desk.tick().await;
    let said = desk.only(&change).await;
    insta::assert_snapshot!(format!("{said}\n\n{status}"), @"
    It could never be proven, since an answer of the class chat takes up to 1h 6m and keeps its promise, and a proof sends no class whose answers take more than an hour: give chat a shorter `output` or a shorter `tpot`.

    Change the file in this pull request, and Tenir looks again.

    <!-- tenir:model cannot -->

    Tenir cannot serve it as #1 declares it: it could never be proven, since an answer of the class chat takes up to 1h 6m and keeps its promise, and a proof sends no class whose answers take more than an hour: give chat a shorter `output` or a shorter `tpot`
    ");
}

#[tokio::test]
async fn a_file_of_two_gpu_types_says_what_each_may_hold() {
    let mut all = String::new();
    // The smaller type holds one copy on two of its GPUs.
    let small = (
        "memory: 24Gi\n    perNode: 1",
        "memory: 24Gi\n    perNode: 4",
    );
    // The larger type is as small here, so neither has enough.
    let both = (
        "memory: 80Gi\n    perNode: 1",
        "memory: 24Gi\n    perNode: 4",
    );
    let cases = [
        ("both hold it", "{ nvidia-h100-80gb: 2, nvidia-l4: 4 }"),
        ("one has too few", "{ nvidia-h100-80gb: 2, nvidia-l4: 1 }"),
        (
            "the first of two alike has too few",
            "{ nvidia-h100-80gb: 1, nvidia-l4: 2 }",
        ),
        (
            "neither has enough",
            "{ nvidia-h100-80gb: 1, nvidia-l4: 1 }",
        ),
    ];
    for (case, gpus) in cases {
        let changes = match case {
            "both hold it" | "one has too few" => vec![small],
            _ => vec![both, small],
        };
        let desk = Desk::new(&charter(&changes), Fake::qwen());
        let (change, file) = desk.bare().await;
        let file = format!("{file}{ANSWERED}allocation: {{ gpus: {gpus} }}\n");
        desk.push(&change, FILE, &file);
        let status = desk.tick().await;
        let card = desk.only(&change).await;
        let _ = write!(all, "## {case}\n\n{}{status}\n\n\n", row(&card, "May use:"));
    }
    insta::assert_snapshot!("two_gpu_types", all);
}

/// How the longest call was counted is beside it, so nobody meets a limit
/// that the card did not explain.
#[tokio::test]
async fn the_longest_call_says_how_it_was_counted() {
    let mut all = String::new();
    let promise = "slo: { ttft: 1s, tpot: 50ms, goodput: 99% }";
    let cases = [
        ("one call", "prompt: 2300, output: 250"),
        ("as long as a power of two", "prompt: 1000, output: 24"),
        (
            "a conversation",
            "prompt: 2300, output: 250, turns: 8, gap: 60s",
        ),
        (
            "a conversation with a shared start",
            "prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s",
        ),
    ];
    for (case, shape) in cases {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let traffic = format!("chat:\n  shape: {{ {shape} }}\n  {promise}\n");
        let change = desk.declare(QWEN, &CALLERS, &traffic);
        desk.tick().await;
        let card = desk.only(&change).await;
        let _ = write!(all, "## {case}\n\n{}\n", row(&card, "Longest call:"));
    }
    insta::assert_snapshot!("longest_calls", all);
}

/// `file` with `model` in place of its own lines on the model.
fn folded_as(file: &str, model: &str) -> String {
    let (before, rest) = file.split_once("model:\n").unwrap();
    let after = &rest[rest.find("serve:").unwrap()..];
    format!("{before}{model}{after}")
}

/// The file stays the team's: untouched when nothing was missing, with their
/// comments and in their order when Tenir fills something in, and the card
/// says so where it had to be written anew.
#[tokio::test]
async fn the_teams_own_text_stays() {
    const PINNED: &str = "# The model behind the help desk.
kind: Workload
version: v1alpha1
type: model
team: support
traffic: # what we saw in November
  chat: { shape: { prompt: 2300, output: 250 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
model:
  name: assistant # as our app sends it
  source: hf://Qwen/Qwen3.6-27B-FP8:a56219b8202864dc6d3e565be5ff1eea01f54cb4
serve: { callers: [growth/triage] }
allocation: { gpus: { nvidia-h100-80gb: 2 } }
";
    let braces = PINNED
        .replace(
            "model:\n  name: assistant # as our app sends it\n  source: hf://Qwen/Qwen3.6-27B-FP8:a56219b8202864dc6d3e565be5ff1eea01f54cb4\n",
            "model: { source: \"hf://Qwen/Qwen3.6-27B-FP8\" } # not pinned yet\n",
        )
        .replace("allocation: { gpus: { nvidia-h100-80gb: 2 } }\n", "");
    let folded = braces.replace(
        "model: { source: \"hf://Qwen/Qwen3.6-27B-FP8\" } # not pinned yet\n",
        "model:\n  source: >-\n    hf://Qwen/Qwen3.6-27B-FP8\n",
    );
    // What is added after the end of the document says nothing.
    let ended = format!("{braces}...\n");
    let unnamed = PINNED.replace("  name: assistant # as our app sends it\n", "");
    let trimmed = |text: &str| text.trim_end().to_owned();
    let marked = format!("{PINNED}# <!-- tenir:model cannot -->\n");
    let branch = PINNED.replace(":a56219b8202864dc6d3e565be5ff1eea01f54cb4", ":main");
    let of_it = "# source: hf://Qwen/Qwen3.6-27B-FP8:main\n";
    let above = branch.replace("model:\n", &format!("model:\n  {of_it}"));
    let beside = branch.replace("model:\n", &format!("model: {of_it}"));
    let bare = "model: { source:\n    hf://Qwen/Qwen3.6-27B-FP8 }\n";
    let silent = |text: &str| -> String {
        let lines = text.lines().filter(|l| !l.starts_with('#'));
        let lines = lines.map(|l| l.split(" #").next().unwrap());
        lines.map(|l| format!("{l}\n")).collect()
    };
    let mut all = String::new();
    let cases = [
        ("nothing missing", PINNED.to_owned()),
        ("nothing missing, with CRLF", PINNED.replace('\n', "\r\n")),
        ("in braces", braces),
        ("a value on a line of its own", folded),
        ("a document that ends before the file does", ended),
        ("nothing missing, and no last newline", trimmed(PINNED)),
        (
            "nothing missing, with CRLF and no last newline",
            trimmed(PINNED).replace('\n', "\r\n"),
        ),
        ("a name missing, with CRLF", unnamed.replace('\n', "\r\n")),
        ("a name missing, and no last newline", trimmed(&unnamed)),
        (
            "GPUs missing, and no last newline",
            trimmed(&PINNED.replace("allocation: { gpus: { nvidia-h100-80gb: 2 } }\n", "")),
        ),
        ("pinned, with a mark of Tenir's", marked),
        ("the source in a comment above it", above),
        ("the source in a comment beside a line above it", beside),
        (
            "written anew, with no comment to lose",
            format!(
                "# Declared with tenir declare.\n{}",
                silent(&folded_as(PINNED, bare))
            ),
        ),
        (
            "written anew, with a comment beside a line",
            folded_as(&silent(PINNED), &bare.replace(" }", " } # ours")),
        ),
        (
            "written anew, with a comment on a line",
            format!("{}# ours\n", folded_as(&silent(PINNED), bare)),
        ),
    ];
    for (case, file) in cases {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let change = desk.hand_written("by-hand", FILE, &file);
        desk.tick().await;
        let card = desk.only(&change).await;
        let words = above_the_file(&card).split("```\n\n").nth(1).unwrap();
        let _ = write!(all, "## {case}\n\n{words}\n\n{}\n\n", drafted(&card));
        if case.starts_with("nothing missing") {
            assert_eq!(drafted(&card), PINNED);
        }
        // It is of the file as it is, whatever changed in it.
        desk.tick().await;
        assert_eq!(desk.said(&change).await.len(), 1, "{case}");
    }
    insta::assert_snapshot!("the_teams_text", all);
}

/// A draft that a card can carry and give back: nothing in it reads as one
/// of Tenir's marks, and its lines end one way.
#[tokio::test]
async fn a_draft_holds_none_of_tenirs_marks() {
    for theirs in [
        "# <!-- tenir:model cannot -->\n",
        "# <!-- tenir:card-main 0000000000000000000000000000000000000000 -->\n",
        "# one line\r# and another\n",
    ] {
        let desk = Desk::new(CHARTER, Fake::qwen());
        let (change, file) = desk.bare().await;
        let file = format!("{file}{theirs}{ANSWERED}").replace('\n', "\r\n");
        desk.push(&change, FILE, &file);
        desk.tick().await;
        let card = desk.only(&change).await;
        let draft = drafted(&card);
        assert!(!draft.contains("<!-- tenir:"), "{draft}");
        assert!(!card.contains('\r'));
        assert!(card.contains("and your comments are gone."), "{card}");
        // Tenir reads its own card back, and has nothing to add.
        desk.tick().await;
        assert_eq!(desk.said(&change).await.len(), 1);
    }
    // The ends of the lines alone lose nothing.
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    desk.push(
        &change,
        FILE,
        &format!("{file}{ANSWERED}").replace('\n', "\r\n"),
    );
    desk.tick().await;
    let card = desk.only(&change).await;
    assert!(!drafted(&card).contains('\r'));
    assert!(drafted(&card).contains("# Most of our calls."));
}

#[tokio::test]
async fn a_card_too_long_to_post_says_what_to_do() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    let long = format!("# {}\n", "long ".repeat(14_000));
    desk.push(&change, FILE, &format!("{file}{long}{ANSWERED}"));
    let status = desk.tick().await;
    desk.tick().await;
    let said = desk.only(&change).await;
    insta::assert_snapshot!("a_card_too_long", format!("{said}\n\nstatus: {status}"));
    desk.push(&change, FILE, &format!("{file}{ANSWERED}"));
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 2);
}

// A main that moves on.

/// Two pull requests declare one name. Once one is accepted, the card of the
/// other holds no longer.
#[tokio::test]
async fn another_pull_request_for_an_accepted_name_is_told_so() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    desk.on_main(FILE, SERVES).await;
    desk.tick().await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(
        said[1].starts_with("`support/support-assistant` is accepted already, by a pull request that was merged after this one began: what is accepted stays as it is."),
        "{}",
        said[1]
    );
    let head = desk.keeper.host.change(&change).await.unwrap().head;
    let status = desk.keeper.declared.said(change.number, &head).unwrap();
    let status = status.unwrap_or_default();
    assert!(status.contains("is accepted already"), "{status}");
    let comments = desk.keeper.host.comments(&change).await.unwrap();
    let repository = desk.keeper.host.repository();
    tenir_api::host::draft_lacking(repository, &comments, "tenir[bot]", &head, FILE).unwrap_err();
}

/// The gate lets nobody give support more, so another accepted model that
/// takes the last GPU stands in the way of this one. No other row changes.
#[tokio::test]
async fn a_card_says_what_came_in_the_way_since() {
    let two = "gpus: { nvidia-h100-80gb: 2 }";
    let never = ("allocation: ask", "allocation: never");
    let desk = Desk::new(&charter(&[(SHARE, two), never]), Fake::qwen());
    let change = desk.hand_written(
        "by-hand",
        FILE,
        &SERVES.replace("name: search", "name: support-assistant"),
    );
    desk.fake.set("Qwen/Qwen3-8B", {
        fixture(
            "qwen3.6-27b-fp8",
            "Qwen/Qwen3-8B",
            "9c925d64d72725edaf899c6cb9c377fd0709d9c5",
        )
    });
    desk.tick().await;
    assert!(!desk.only(&change).await.contains("In the way:"));
    let other = SERVES.replace("name: search", "name: ranking");
    desk.on_main("workloads/support/ranking/workload.yaml", &other)
        .await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(said[1].contains("In the way:"), "{}", said[1]);
    assert!(said[1].contains("It cannot be accepted while something is in the way."));
}

/// Every edit after the card, and every other answer of Tenir's, stops an
/// acceptance on the card before it.
#[tokio::test]
async fn an_old_card_accepts_nothing() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let accept = || async {
        let head = desk.keeper.host.change(&change).await.unwrap().head;
        let comments = desk.keeper.host.comments(&change).await.unwrap();
        let repository = desk.keeper.host.repository();
        tenir_api::host::draft_lacking(repository, &comments, "tenir[bot]", &head, FILE)
            .map_err(|e| e.to_string())
    };
    let mut all = format!("{}\n", accept().await.unwrap_err());
    desk.tick().await;
    let draft = accept().await.unwrap();
    let text = String::from_utf8(draft[FILE].clone().unwrap()).unwrap();
    desk.push(&change, FILE, &text);
    assert!(accept().await.unwrap().is_empty());

    // Longer documents, another caller, more GPUs: the card says none of it.
    for (from, to) in [
        ("30000-100000", "30000-300000"),
        ("growth/triage", "growth/other"),
        ("nvidia-h100-80gb: 2", "nvidia-h100-80gb: 6"),
        ("kind: Workload", "kind: Workload # a comment"),
    ] {
        assert!(text.contains(from), "{from}: {text}");
        desk.push(&change, FILE, &text.replace(from, to));
        let why = accept().await.unwrap_err();
        if !all.contains(&why) {
            let _ = writeln!(all, "{why}");
        }
    }
    desk.push(&change, FILE, &text.replace("30000-100000", "30000-300000"));
    desk.tick().await;
    let _ = writeln!(all, "{}", accept().await.unwrap_err());
    // The file goes back to what the card drafted, and Tenir's last word is
    // still that it cannot be served.
    desk.push(&change, FILE, &text);
    assert!(all.contains(&accept().await.unwrap_err()));
    desk.tick().await;
    assert!(accept().await.unwrap().is_empty());
    // The card is of the scenarios too.
    let other = SCENARIO.replace("VPN token", "password");
    let scenarios = [Some(SCENARIO), Some(other.as_str()), None];
    for text in scenarios {
        let files = [(VPN.to_owned(), text.map(|t| t.as_bytes().to_vec()))].into();
        let host = &desk.keeper.host;
        host.push_to_change_as(&change, files, "sam").unwrap();
        let why = accept().await.unwrap_err();
        assert!(
            why.contains(&format!("{VPN} changed after the card")),
            "{why}"
        );
        let before = desk.said(&change).await.len();
        desk.tick().await;
        assert_eq!(desk.said(&change).await.len(), before + 1);
        assert_eq!(accept().await.unwrap().len(), usize::from(text.is_some()));
    }
    insta::assert_snapshot!("accepts_nothing", all);
}

/// Tenir may answer again between the draft that `tenir accept` commits and
/// the merge: a model is merged only on the card that it was accepted on.
#[tokio::test]
async fn an_answer_during_an_acceptance_stops_it() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    let host = &desk.keeper.host;
    let head = host.change(&change).await.unwrap().head;
    let before = host.comments(&change).await.unwrap();
    let still = |now: &[tenir_githost::Comment], head| {
        let repository = host.repository();
        tenir_api::host::still_accepted(repository, &before, now, "tenir[bot]", head, FILE)
            .map_err(|e| e.to_string())
    };
    still(&before, &head).unwrap();
    // Anyone may say something meanwhile, and not Tenir: not that it cannot
    // be served, and not another card.
    let again = "Tenir answered again on the pull request while it was being accepted, so nothing is merged: read the newest answer there, then accept again";
    let refusal = format!("It does not fit.\n\n{CANNOT}");
    let card = before[0].body.replacen("Serves:", "Serves: ", 1);
    for (body, stops) in [
        (
            &refusal,
            "is not a card, and a model is accepted on its card",
        ),
        (&card, again),
    ] {
        for (who, stopped) in [("mallory", false), ("tenir[bot]", true)] {
            let mut now = before.clone();
            now.push(tenir_githost::Comment::new(who, body.clone()));
            let refused = still(&now, &head).err();
            assert_eq!(refused.is_some(), stopped, "{refused:?}");
            assert!(refused.is_none_or(|why| why.contains(stops)));
        }
    }
    // And somebody may push.
    let file = desk.file(&change).await;
    desk.push(&change, FILE, &file.replace("30000-100000", "30000-300000"));
    let head = host.change(&change).await.unwrap().head;
    let why = still(&before, &head).unwrap_err();
    assert!(why.contains("changed after the card"), "{why}");
}

// Which GPUs.

/// A type of the team's share goes first, then a sure fit, then the fewest
/// GPUs, then the smallest, and the first by name among equals.
#[tokio::test]
async fn the_order_of_the_gpus_that_hold_a_model() {
    let checkpoint = crate::model::read(&qwen_27b(), "main").await.unwrap();
    let choose_of = |gpus: &[(&str, u32, u32)]| {
        let mut described = String::new();
        let mut share = Vec::new();
        for (name, memory, per_node) in gpus {
            let _ = write!(
                described,
                "  {name}:\n    nodes: {{ gpu: {name} }}\n    memory: {memory}Gi\n    perNode: {per_node}\n    cpuPerGpu: \"7\"\n    memoryPerGpu: 50Gi\n"
            );
            if !name.starts_with("not-theirs") {
                share.push(format!("{name}: 8"));
            }
        }
        let (before, rest) = CHARTER.split_once("gpus:\n").unwrap();
        let (_, after) = rest.split_once("allocations:\n").unwrap();
        let text = format!("{before}gpus:\n{described}allocations:\n{after}")
            .replace(SHARE, &format!("gpus: {{ {} }}", share.join(", ")));
        let (record, errors) =
            Snapshot::from_files([("charter/lab.yaml".to_owned(), text.into_bytes())].into());
        assert!(errors.is_empty(), "{errors:?}");
        let charter = record.charters.values().next().unwrap();
        let team = Name::new("support").unwrap();
        let longest = traffic(100_000, 300);
        let choice = choose(&checkpoint, charter, &team, &[], &BTreeMap::new(), longest);
        let choice = choice.unwrap();
        (choice.gpu.to_string(), choice.fit.gpus, choice.roomy)
    };
    let is = |gpu: &str, gpus, roomy| (gpu.to_owned(), gpus, roomy);
    // One of 40 GiB may hold it, and two of 24 GiB surely do.
    assert_eq!(choose_of(&[("may", 40, 1)]), is("may", 1, false));
    assert_eq!(choose_of(&[("may", 40, 1), ("sure", 48, 2)]).0, "sure");
    assert_eq!(
        choose_of(&[("may", 40, 1), ("two", 32, 2)]),
        is("two", 2, true)
    );
    // Neither helps a type that the team has none of.
    let not_theirs = ("not-theirs", 80, 1);
    assert_eq!(choose_of(&[not_theirs, ("two", 32, 2)]).0, "two");
    assert_eq!(choose_of(&[not_theirs, ("may", 40, 1)]).0, "may");
    // One goes before two, and the smaller one before the larger.
    assert_eq!(choose_of(&[("a-two", 32, 2), ("one", 80, 1)]).0, "one");
    assert_eq!(
        choose_of(&[("a-large", 96, 1), ("small", 80, 1)]).0,
        "small"
    );
    // Equals go by name, however the charter lists them.
    assert_eq!(choose_of(&[("b", 80, 1), ("a", 80, 1)]).0, "a");
}
