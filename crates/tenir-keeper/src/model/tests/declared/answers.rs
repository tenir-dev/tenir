// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says as things change around a declared model: Hugging Face
//! that comes and goes, a team that fills in one line at a time, and a main
//! that moves on.

use tokio::time::Instant;

use super::*;
use crate::model::card::{CANNOT, WAITS};
use crate::model::declared::{FRESH_FOR, WAIT};
use crate::model::size::choose;

const NAME: &str = "Qwen/Qwen3.6-27B-FP8";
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
        "Tenir's last answer in #1 stands for now: Hugging Face gave no answer about `Qwen/Qwen3.6-27B-FP8` that Tenir can use"
    );
    assert_eq!(desk.said(&change).await.len(), 1);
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
    let last = |said: &str| said.contains("This is Tenir's last word here");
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

/// A file that does not read for another reason: the gate says why on the
/// pull request, and the status does too.
#[tokio::test]
async fn a_file_that_does_not_read_is_named_in_the_status() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let (change, file) = desk.bare().await;
    let odd = ANSWERED.replace("prompt: 2300", "prompt: many");
    desk.push(&change, FILE, &format!("{file}{odd}"));
    let status = desk.tick().await;
    assert!(
        status.starts_with("Tenir waits in #1 for a file that it can read: workloads/support/support-assistant/workload.yaml"),
        "{status}"
    );
    assert!(status.contains("prompt"), "{status}");
    assert!(desk.said(&change).await.is_empty());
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

// The card.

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
    let mut all = String::new();
    let cases = [
        ("nothing missing", PINNED.to_owned()),
        ("nothing missing, with CRLF", PINNED.replace('\n', "\r\n")),
        ("in braces", braces),
        ("a value on a line of its own", folded),
        ("a document that ends before the file does", ended),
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
        said[1].starts_with("`support/support-assistant` is accepted already, and Tenir cannot change an accepted model yet: what is accepted stays as it is."),
        "{}",
        said[1]
    );
    let head = desk.keeper.host.change(&change).await.unwrap().head;
    let status = desk.keeper.declared.said(change.number, &head).unwrap();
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
    insta::assert_snapshot!("accepts_nothing", all);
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
