// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pages of a model from the day it is declared to the day it is retired,
//! as a person of its team reads them, in one snapshot. What the keeper says
//! in each state is copied from its own snapshots; the record beside it is
//! `fixtures/records/trees/models-serving` with the entry of that state. A new
//! state belongs here.

mod common;

use std::collections::BTreeMap;

use common::standin::{self, runs, views};
use common::{World, get, post, reading, sign_in, world_at};
use tenir_keeper::state::{CardLine, ChangeLine, DecisionView, Views, WorkloadState, WorkloadView};
use tenir_record::Snapshot;
use tenir_record::charter::WorkloadType;

const MODEL: &str = "growth/answers";
const TREE: &str = "fixtures/records/trees/models-serving";
const PLATFORM: &str = "platform/lab/platform.yaml";
/// What every status of one that serves begins with.
const SERVES: &str = "serves its callers on lab at `https://door.tenir-models.svc/growth/answers/v1` from a pod and at `https://workloads.tenir-models.svc/growth/answers/v1` from a task or an agent that names it under reach.models";

/// The numbers behind a verdict, as the keeper has them on the card.
const NUMBERS: [(&str, &str); 6] = [
    (
        "chat",
        "99.41% of its 1204 calls got the first token within 1s, and 99.7% got the next ones within 50ms each; 99% is promised (13:50 to 14:50 UTC)",
    ),
    (
        "batch",
        "95% of its 250 calls got the first token within 1s, and the next ones within 60ms each; nothing is promised (13:50 to 14:50 UTC)",
    ),
    (
        "chat, before",
        "99.41% of its 1204 calls got the first token within 1s, and 99.7% got the next ones within 50ms each; 99% is promised (13:00 to 14:00 UTC)",
    ),
    (
        "chat, before",
        "99.41% of its 1204 calls got the first token within 1s, and 99.7% got the next ones within 50ms each; 99% is promised (12:00 to 13:00 UTC)",
    ),
    (
        "all classes",
        "1866 calls answered, 12 refused for what the caller sent, 0 failed (13:50 to 14:50 UTC)",
    ),
    (
        "proof",
        "growth/answers@5e4673b0 keeps what growth/answers promises to the class chat, alone at its lowest load and while all classes are sent",
    ),
];

/// The card that Tenir posts with a draft, as the keeper reads it back.
const CARD: &str = "```text
answers · proposed
Serves:          Qwen/Qwen3-8B from Hugging Face, at commit 9c925d64d72725edaf899c6cb9c377fd0709d9c5
Called by:       growth/answers-eval · support/triage · pods of helpdesk/web · nobody else
                 support/triage calls it once workloads/support/triage/workload.yaml has growth/answers under reach.models, which team support adds
Called at:       https://door.tenir-models.svc/growth/answers/v1 from a pod
                 https://workloads.tenir-models.svc/growth/answers/v1 from a task or an agent that names it under reach.models
                 with the model name answers and the header Tenir-Class: chat or batch
Keeps true:      chat: the first token within 1 s, then one every 50 ms, for 99% of calls
                 batch: answered when there is room, refused first when there is not
May use:         up to 2 nvidia-h100-80gb of growth's 2: 1 to serve, 1 to try a new version beside it
Still to prove:  every promise above, on 1 GPU, before a caller is let in
Ops later:       approve growth's first model: its namespace and its GPU quota
Asks you first:  before it changes the model, its revision, a promise or who may call it
Runs on:         KServe · llm-d router · vLLM · Tenir's door · no sandbox
```";

const MISSES: &str = "answers misses what it promises, so nobody may call it: chat: 91% within its times at its lowest load, 99% promised. growth chooses how it goes on. It changes the promise of a class or the shape of its calls in `workloads/growth/answers/workload.yaml`, or it asks ops for a larger GPU than `nvidia-h100-80gb`, and names that one in `allocation.gpus` instead. Either way Tenir proves the model again by itself.";

const PROMISE: &str = "answers serves its callers, and did not keep what it promises them in the last two full hours that could be judged. chat is promised 99%. From 12:00 to 13:00 UTC, 90% of its 57600 calls got the first token within 1s. From 13:00 to 14:00 UTC, 90% of its 57600 calls got the first token within 1s. What should be done about it?";

/// The entry of a version on the platform.
fn version(id: &str, replicas: u32, weight: u32, phase: &str) -> String {
    let router = if id == "5e4673b0" {
        "blind"
    } else {
        "cacheAware"
    };
    format!(
        "      - id: \"{id}\"\n        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5\n        gpu: {{ type: nvidia-h100-80gb, count: 1 }}\n        maxModelLen: 131072\n        router: {router}\n        replicas: {replicas}\n        weight: {weight}\n        phase: {phase}\n"
    )
}

/// A state of the model: what the keeper says, and what the record has.
struct State {
    view: WorkloadView,
    files: BTreeMap<String, Vec<u8>>,
    changes: Vec<ChangeLine>,
}

impl State {
    /// `because`, with the platform file as the fixture has it.
    fn new(state: WorkloadState, because: &str) -> Self {
        let record = standin::record_of(TREE);
        Self {
            view: WorkloadView {
                workload: MODEL.into(),
                kind: Some(WorkloadType::Model),
                state,
                because: because.into(),
                card: Vec::new(),
                change: None,
                decisions: Vec::new(),
            },
            files: record.files,
            changes: Vec::new(),
        }
    }

    fn serves(state: WorkloadState, rest: &str) -> Self {
        Self::new(state, &format!("{SERVES}{rest}")).with_numbers()
    }

    fn with_numbers(mut self) -> Self {
        let lines = NUMBERS.iter().map(|(label, value)| CardLine {
            label: (*label).into(),
            value: (*value).into(),
        });
        self.view.card = lines.collect();
        self
    }

    /// With these versions in place of the one that serves.
    fn versions(mut self, versions: &[String], stopped: bool) -> Self {
        let text = String::from_utf8(self.files[PLATFORM].clone()).unwrap();
        let (head, _) = text.split_once("    versions:\n").unwrap();
        let stopped = if stopped { "    stopped: true\n" } else { "" };
        let fetching = versions.iter().any(|v| v.contains("phase: fetching"));
        let volume = if fetching {
            "    volumeSize: 100Gi\n"
        } else {
            ""
        };
        let text = format!(
            "{head}{volume}{stopped}    versions:\n{}",
            versions.concat()
        );
        self.files.insert(PLATFORM.into(), text.into_bytes());
        self
    }

    /// With no model on the platform, and `rest` in its file.
    fn nowhere(mut self, rest: &str) -> Self {
        let text =
            format!("kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.9.0\n{rest}");
        self.files.insert(PLATFORM.into(), text.into_bytes());
        self
    }

    fn and_on_the_platform(mut self, rest: &str) -> Self {
        let platform = self.files.get_mut(PLATFORM).unwrap();
        platform.extend_from_slice(rest.as_bytes());
        self
    }

    /// Its folder is not on main: not yet, or no more.
    fn without_its_file(mut self) -> Self {
        let folder = format!("workloads/{MODEL}/");
        self.files.retain(|path, _| !path.starts_with(&folder));
        self
    }

    fn change(mut self, number: u64, title: &str) -> Self {
        self.view.change = Some(number);
        self.changes.push(ChangeLine {
            number,
            title: title.into(),
            author: "tenir[bot]".into(),
            gate: "pending".into(),
            gate_run: None,
        });
        self
    }

    /// With the entry of the proof that version `id` passed.
    fn proven(self, id: &str) -> Self {
        self.with_proof(
            id,
            "keeps what growth/answers promises to the class chat,\n  alone at its lowest load and while all classes are sent",
            "keeps its promise up to 3.7 a minute, reckoned as 1 in flight at most",
            ("passed", "done"),
        )
    }

    fn with_proof(mut self, id: &str, says: &str, chat: &str, ends: (&str, &str)) -> Self {
        let (result, outcome) = ends;
        let entry = format!(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Prove growth/answers\nreason: >-\n  growth/answers@{id} {says}\nclass: workload-same-version\nundo: none\nrule: {{ field: authority.workload-same-version, authority: alone }}\nworkloads: [growth/answers]\nopenedAt: \"2026-11-21T06:00:00Z\"\nsteps:\n- id: chat\n  summary: \"chat: {chat}\"\n  startedAt: \"2026-11-21T06:00:00Z\"\n  finishedAt: \"2026-11-21T06:40:53Z\"\n  result: {result}\noutcome: {outcome}\n"
        );
        let path = format!("changelog/lab/prove-growth-answers-{id}-1.yaml");
        self.files.insert(path, entry.into_bytes());
        self
    }

    /// With this said of the calls of its class chat in the last hour.
    fn chat(mut self, got: &str) -> Self {
        self.view.card[0].value = format!("{got}; 99% is promised (13:50 to 14:50 UTC)");
        self
    }

    /// With a decision for its team that waits.
    fn asked(
        mut self,
        id: &str,
        question: &str,
        options: &[(&str, &str, &str)],
        then: &str,
    ) -> Self {
        let quoted = |text: &str| serde_json::to_string(text).unwrap();
        let options: String = options
            .iter()
            .map(|(id, summary, cost)| {
                format!(
                    "  - {{ id: {id}, summary: {}, cost: {} }}\n",
                    quoted(summary),
                    quoted(cost)
                )
            })
            .collect();
        let decision = format!(
            "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: {{ team: growth }}\ncause: model/growth/answers\nabout: growth/answers\nquestion: {}\noptions:\n{options}fallback: {}\nopenedAt: 2026-12-24T14:05:00Z\n",
            quoted(question),
            quoted(then)
        );
        self.files
            .insert(format!("decisions/{id}.yaml"), decision.into_bytes());
        self.view.decisions = vec![DecisionView {
            id: id.into(),
            owner: "growth".into(),
            question: question.into(),
            fallback: then.into(),
            opened_at: "2026-12-24T14:05:00Z".into(),
        }];
        self
    }

    /// A console whose keeper says this.
    async fn console(self) -> World {
        let (record, errors) = Snapshot::from_files(self.files);
        assert!(errors.is_empty(), "{errors:#?}");
        let views = Views {
            matters: Vec::new(),
            decisions: Vec::new(),
            workloads: vec![self.view],
            changes: self.changes,
            ..views()
        };
        let keeper = standin::serve_snapshot(runs(), views, record).await;
        world_at(&keeper, false).await
    }
}

/// A page as HTML, and what a person reads of it below the header.
async fn page(world: &World, login: &str, path: &str) -> (String, String) {
    let cookie = sign_in(world, login).await;
    let answer = get(&world.app, path, &[("__Host-tenir", &cookie)]).await;
    assert_eq!(answer.status, axum::http::StatusCode::OK, "{path}");
    let read = reading(&answer.body);
    let from = read.find(" Search Ask\n").unwrap() + " Search Ask\n".len();
    let to = read.find("\nAsk Tenir\n").unwrap();
    (answer.body, read[from..to].to_owned())
}

/// The states of its life, in their order.
fn life() -> Vec<(&'static str, State)> {
    use WorkloadState::{Kept, Proposed, Retired, Unmet};
    let first = |weight, phase| [version("5e4673b0", 1, weight, phase)];
    let two = |older: (u32, &str), newer: (u32, &str)| {
        [
            version("5e4673b0", 1, older.0, older.1),
            version("34942485", 1, newer.0, newer.1),
        ]
    };
    let mut card = State::new(Proposed, "Tenir drafted it in #7; nobody has accepted it")
        .nowhere("")
        .without_its_file()
        .change(7, "Declare growth/answers");
    let rows = tenir_api::card::rows(CARD).into_iter();
    card.view.card = rows
        .map(|(label, value)| CardLine { label, value })
        .collect();
    vec![
        (
            "It waits for what only its team knows",
            State::new(Proposed, "Tenir waits in #7 for its team to say who calls it, what its calls look like, and what they are promised")
                .nowhere("")
                .without_its_file()
                .change(7, "Declare growth/answers"),
        ),
        (
            "It cannot be served as it is declared",
            State::new(Proposed, "Tenir cannot serve it as #7 declares it: `Qwen/Qwen3-8B` is open only to accounts that were given access, and Tenir has no Hugging Face token; ask for access on the model's page, then ask ops to put a token of that account in a Secret and name it in the charter as `checkpoints.readSecret`")
                .nowhere("")
                .without_its_file()
                .change(7, "Declare growth/answers"),
        ),
        ("It has a card", card),
        (
            "It is accepted, and waits for ops",
            State::new(Unmet, "accepted: Tenir places it on lab after #11, which waits for ops (avery) to approve it").nowhere(""),
        ),
        (
            "Its files are fetched",
            State::new(Unmet, "placed on lab: its files are being fetched, 12.3 of 16.4 GB so far")
                .versions(&first(0, "fetching"), false),
        ),
        (
            "It waits for a GPU",
            State::new(Unmet, "placed on lab: its files are there, and its server is starting. It waits: every `nvidia-h100-80gb` of the cluster is taken. It goes on by itself once one is free on one node. Ops stop something that holds one, or add a node, if it should not wait. The scheduler says: `0/3 nodes are available: 1 Insufficient nvidia.com/gpu, 2 node(s) didn't match Pod's node affinity/selector`")
                .versions(&first(0, "proving"), false),
        ),
        (
            "It is proven, part by part",
            State::new(Unmet, "placed on lab: it is being proven, and nobody may call it before that is over. Tenir sends it the calls of its class chat alone, part 1 of 3. From now on it takes 1 hour and 55 minutes at most, when no part has to run again")
                .versions(&first(0, "proving"), false),
        ),
        (
            "It misses its promise, and its team is asked",
            State::new(Unmet, &format!("placed on lab: its server is stopped, and holds no GPU, though 1 `nvidia-h100-80gb` still counts in the share of growth, so that it can come back. {MISSES} Or growth answers with `tenir decide proof-growth-answers-5e4673b0-1 retry`, which tries it again as it is, or `tenir decide proof-growth-answers-5e4673b0-1 leave`"))
                .versions(&first(0, "proving"), true)
                .with_proof(
                    "5e4673b0",
                    "misses what growth/answers promises to the class chat,\n  alone at its lowest load",
                    "91% within its times at its lowest load, 99% promised",
                    ("failed", "failed"),
                )
                .asked(
                    "proof-growth-answers-5e4673b0-1",
                    MISSES,
                    &[
                        ("retry", "Start its server and prove it again, with the same promise.", "It takes 1 `nvidia-h100-80gb` again for as long as that takes, and most likely ends the same way."),
                        ("leave", "Leave its server stopped.", "Nobody can call the model. Its file stays accepted, and what was fetched of it stays."),
                    ],
                    "Nobody can call answers, and it holds no GPU.",
                ),
        ),
        (
            "It was just opened",
            State::new(Unmet, &SERVES.replacen("serves its callers on lab at", "it keeps what it promises, and its callers come in on lab, at", 1))
                .and_says(", once the door in front of models knows its address. That takes a moment, and nobody has to do anything")
                .proven("5e4673b0"),
        ),
        (
            "It is kept",
            State::serves(Kept, ". chat got what it is promised in the hour until 14:50 UTC").proven("5e4673b0"),
        ),
        (
            "Too few call it to tell",
            State::serves(Kept, ". chat had 12 calls in the hour until 14:50 UTC, too few to tell; it kept its promise when last judged, 13:00 to 14:00 UTC").proven("5e4673b0")
                .chat("100% of its 12 calls got the first token within 1s, and 100% got the next ones within 50ms each"),
        ),
        (
            "Tenir cannot see it",
            State::new(Unmet, &format!("{SERVES}. Tenir has not seen what they get since 13:20 UTC: Prometheus at `http://prometheus.monitoring.svc:9090` does not answer: none came within 10 seconds; chat kept its promise when last judged, 12:20 to 13:20 UTC. After an hour without sight the model counts as unmet: ops look at it")).proven("5e4673b0"),
        ),
        (
            "A promise is not kept, and its team is asked",
            State::serves(Unmet, ". chat has missed its promise since 12:00 UTC: too few of its calls got the first token in time. growth says what to do with `tenir decide promise-growth-answers-5e4673b0-1 <option>`: `promise`, `gpus` or `leave`")
                .proven("5e4673b0")
                .chat("96.2% of its 1204 calls got the first token within 1s, and 99.7% got the next ones within 50ms each")
                .asked(
                    "promise-growth-answers-5e4673b0-1",
                    PROMISE,
                    &[
                        ("promise", "Promise its callers less.", "Tenir does not prove another promise for a version that serves yet."),
                        ("leave", "Leave it as it is.", "Its callers go on getting less than they are promised. Tenir asks again in 30 days if it is still so."),
                    ],
                    "answers serves on as it is.",
                ),
        ),
        (
            "Tenir proposes the shape of its calls",
            State::serves(Kept, ". chat got what it is promised in the hour until 14:50 UTC")
                .proven("5e4673b0")
                .change(21, "Set the shape of growth/answers to what its callers send"),
        ),
        (
            "A new version is tried beside it",
            State::serves(Unmet, ". chat got what it is promised in the hour until 14:50 UTC. Its new version 34942485: its files are there, and Tenir starts its server in #12")
                .proven("5e4673b0")
                .versions(&two((100, "serving"), (0, "proving")), false),
        ),
        (
            "Its callers move to the new version",
            State::serves(Unmet, ". chat got what it is promised in the hour until 14:50 UTC. Its new version 34942485 passed its proof, and answers 50 of 100 calls by now. What the callers get is told of version 5e4673b0, until the new one answers all. Tenir sends it more of the calls in #12")
                .proven("5e4673b0")
                .versions(&two((50, "serving"), (50, "serving")), false),
        ),
        (
            "The new version has taken over",
            State::serves(Unmet, ". chat got what it is promised in the hour until 14:50 UTC. Its version 34942485 answers every new call, and version 5e4673b0 ends those that it had begun. Tenir takes the older one away in #12")
                .proven("34942485")
                .versions(&two((0, "leaving"), (100, "serving")), false),
        ),
        (
            "It lets a caller in no more",
            State::serves(Kept, ". chat got what it is promised in the hour until 14:50 UTC")
                .proven("5e4673b0")
                .and_on_the_platform("formerCallers:\n  - { team: growth, name: answers, caller: \"pod:batch-apps/nightly\", dropped: 2026-12-18 }\n"),
        ),
        (
            "It is being retired",
            State::new(Retired, "no longer accepted: Tenir is taking it off lab in #12").without_its_file().proven("5e4673b0"),
        ),
        (
            "It is retired",
            State::new(Retired, "its file is gone from the record")
                .nowhere("retiredModels:\n  - team: growth\n    name: answers\n    callers: [support/triage, \"pod:helpdesk/web\"]\n    retired: 2026-12-20\n")
                .without_its_file()
                .proven("5e4673b0"),
        ),
    ]
}

impl State {
    fn and_says(mut self, rest: &str) -> Self {
        self.view.because.push_str(rest);
        self
    }
}

#[tokio::test]
async fn the_life_of_a_model() {
    let mut all = String::new();
    for (name, state) in life() {
        let world = state.console().await;
        let (html, read) = page(&world, "alice", &format!("/workloads/{MODEL}")).await;
        all.push_str(&format!("## {name}\n\n{read}\n\n\n"));
        // What a task has and a model does not.
        for word in [
            "scenario",
            "not drafted its card",
            "Run now",
            "Change its image",
            "Next run",
            "No chart",
            "It has not run",
            "kvCache",
            "cacheAware",
            "`",
        ] {
            assert!(!read.contains(word), "{name}: {word}\n{read}");
        }
        assert!(!html.contains(">·"), "{name}: a part starts with a dot");
    }
    insta::assert_snapshot!(all.trim());
}

/// The list and the front page have the line of `tenir status`, word for word.
#[tokio::test]
async fn home_and_the_search_have_the_line_of_the_status() {
    for (name, state) in life() {
        let line = state.view.because.replace('`', "");
        let world = state.console().await;
        let (_, read) = page(&world, "alice", "/").await;
        assert!(read.contains(&line), "{name}\n{line}\n{read}");
        let (_, read) = page(&world, "alice", "/search?q=answers").await;
        assert!(read.replace('`', "").contains(&line), "{name}: {read}");
    }
}

#[tokio::test]
async fn what_leads_somewhere_is_a_link() {
    let states = life();
    let of = |name: &str| states.iter().position(|(n, _)| *n == name).unwrap();
    let (waits, asked) = (
        of("It is accepted, and waits for ops"),
        of("A promise is not kept, and its team is asked"),
    );
    for (n, (name, state)) in states.into_iter().enumerate() {
        if n != waits && n != asked {
            continue;
        }
        let world = state.console().await;
        let (html, _) = page(&world, "alice", &format!("/workloads/{MODEL}")).await;
        let html = common::decoded(&html);
        let link = if n == waits {
            r##"<a href="/changes/11">#11</a>"##
        } else {
            r#"<a href="/decisions/promise-growth-answers-5e4673b0-1"><code>tenir decide promise-growth-answers-5e4673b0-1 &lt;option&gt;</code></a>"#
        };
        assert!(html.contains(link), "{name}: {html}");
    }
}

/// What a question about a model says stands on its own page a sentence at a
/// time, and in a list as its first one.
#[tokio::test]
async fn a_question_about_a_model_is_read_on_a_phone() {
    let id = "promise-growth-answers-5e4673b0-1";
    let states = life().into_iter();
    let mut asked =
        states.filter(|(_, state)| state.files.contains_key(&format!("decisions/{id}.yaml")));
    let world = asked.next().unwrap().1.console().await;
    let (html, read) = page(&world, "alice", &format!("/decisions/{id}")).await;
    insta::assert_snapshot!("the_question_about_a_promise", read);
    let first = "answers serves its callers, and did not keep what it promises them in the last two full hours that could be judged";
    assert!(html.contains(&format!("<h1>{first}</h1>")), "{html}");
    let (_, read) = page(&world, "alice", "/decisions").await;
    assert!(read.contains(&format!("{first} · waits for you")), "{read}");
    assert!(!read.contains("chat is promised 99%"), "{read}");
}

#[tokio::test]
async fn ops_see_the_gpus_of_each_team() {
    let (_, state) = life()
        .into_iter()
        .find(|(n, _)| *n == "It is kept")
        .unwrap();
    let world = state.console().await;
    let (_, read) = page(&world, "avery", "/platform").await;
    let line = "growth | 1 CPU, 2Gi memory, 1 at once, 2 × nvidia-h100-80gb and 4 × nvidia-l4 | 1 CPU, 2Gi memory, 1 at once, 2 × nvidia-h100-80gb and 1 × nvidia-l4, by its workloads at their most";
    assert!(read.contains(line), "{read}");
    assert!(
        read.contains("claims | 1 CPU, 2Gi memory, 1 at once | "),
        "{read}"
    );
}

/// A person of another team reads the same page, and may accept nothing.
#[tokio::test]
async fn accepting_a_model_is_its_team_s_to_do() {
    for (login, words) in [
        (
            "alice",
            "run tenir accept growth/answers, with --cluster lab",
        ),
        ("carol", "Accepting it is its team's to do."),
    ] {
        let (_, state) = life()
            .into_iter()
            .find(|(n, _)| *n == "It has a card")
            .unwrap();
        let world = state.console().await;
        let (_, read) = page(&world, login, &format!("/workloads/{MODEL}")).await;
        assert!(read.contains(words), "{login}: {read}");
    }
}

/// What goes and who still calls it are said before a model is retired.
#[tokio::test]
async fn a_model_is_retired_after_one_more_question() {
    let (_, state) = life()
        .into_iter()
        .find(|(n, _)| *n == "It is kept")
        .unwrap();
    let world = state.console().await;
    let cookie = sign_in(&world, "alice").await;
    let shown = get(
        &world.app,
        &format!("/workloads/{MODEL}"),
        &[("__Host-tenir", &cookie)],
    )
    .await;
    let html = common::decoded(&shown.body);
    let form = html.split(r#"name="form" value=""#).nth(1).unwrap();
    let form = form.split('"').next().unwrap();
    let asked = [
        ("form", form),
        ("nonce", "n"),
        ("kind", "retire"),
        ("workload", MODEL),
    ];
    let answer = post(&world.app, "/act", Some(&cookie), &asked).await;
    let read = reading(&answer.body);
    assert!(read.contains("Retire growth/answers?"), "{read}");
    assert!(
        read.contains("What goes: version 5e4673b0, which serves on 1 copy"),
        "{read}"
    );
    assert!(read.contains("Who still calls it: "), "{read}");
}
