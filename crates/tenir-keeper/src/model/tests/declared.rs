// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Declared models on the local host, with their checkpoints in memory: what
//! Tenir says on each pull request, word for word, and what it leaves alone.
//! Beside each one, a model of the same team is accepted and serves.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tenir_api::actions::{DeclaredModel, model_declaration};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeRef, Files, Gate, GitHost};
use tenir_packs::Index;
use tenir_record::agent::Caller;
use tenir_record::values::ModelSource;
use tenir_record::{Name, Snapshot};

use super::super::reads::{NoToken, Reading, Reads, Wanted, read_with};
use super::*;
use crate::model::card::without_what_it_rests_on;
use crate::model::declared::served;
use crate::{GitDir, Keeper, RecordSource};

mod answers;

const QWEN: &str = "hf://Qwen/Qwen3.6-27B-FP8";
const CHAT: &str = "chat:
  shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
";
/// The support assistant: a chat, long documents, and a batch that can wait.
const TRAFFIC: &str = "chat:
  shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
documents:
  shape: { prompt: 30000-100000, output: 300 }
  slo: { ttft: 5s, tpot: 80ms, goodput: 95% }
batch:
  shape: { prompt: 1500, sharedPrefix: 400, output: 120 }
  sheddable: true
";

const CHARTER: &str = r#"kind: Charter
version: v1alpha1
cluster: lab
bot: tenir[bot]
people:
  ops: [avery]
  teams:
    growth: [alice]
    support: [sam]
mayRun:
  - { type: task, sandbox: gvisor }
  - { type: model, sandbox: none }
gpus:
  nvidia-h100-80gb:
    nodes: { cloud.google.com/gke-accelerator: nvidia-h100-80gb }
    memory: 80Gi
    perNode: 1
    cpuPerGpu: "20"
    memoryPerGpu: 200Gi
  nvidia-l4:
    nodes: { cloud.google.com/gke-accelerator: nvidia-l4 }
    memory: 24Gi
    perNode: 1
    cpuPerGpu: "7"
    memoryPerGpu: 50Gi
allocations:
  growth: { cpu: "1", memory: 2Gi, atOnce: 1 }
  support: { cpu: "1", memory: 2Gi, atOnce: 1, gpus: { nvidia-h100-80gb: 6, nvidia-l4: 1 }, proofs: { gpuHoursPerWeek: 12 } }
  draft: { cpu: "1", memory: 2Gi, atOnce: 1, expiresAfter: 72h }
callers:
  support:
    teams: [growth]
    namespaces: [support-apps]
mustReuse:
  registry: ghcr.io/acme/agents
authority:
  workload-same-version: alone
  platform-patch: alone
  platform-upgrade: ask
  platform-install: ask
  platform-swap: ask
  platform-remove: ask
  reach: ask
  allocation: ask
  team: ask
  model-climb: alone
  model-expose: ask
"#;

/// The model that serves already: it holds one of support's six H100s.
const SERVES: &str = r#"kind: Workload
version: v1alpha1
type: model
team: support
model:
  source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
  name: search
serve:
  callers: ["pod:support-apps/search"]
traffic:
  chat:
    shape: { prompt: 2000, output: 300 }
    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
allocation: { gpus: { nvidia-h100-80gb: 1 } }
"#;

const PLATFORM: &str = r#"kind: Platform
version: v1alpha1
cluster: lab
release: 0.9.0
components: []
models:
  - team: support
    name: search
    servedName: search
    callers: ["pod:support-apps/search"]
    classes:
      - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
"#;

/// Hugging Face, and the Secret with its token.
struct Fake {
    /// Each model as it is read without a token, and with one.
    models: Mutex<BTreeMap<String, (InMemory, InMemory)>>,
    token: Mutex<Result<String, NoToken>>,
    reads: Mutex<usize>,
    /// Held by each read that goes on now.
    going: Arc<()>,
    hangs: Mutex<bool>,
}

impl Fake {
    fn with(models: &[(&str, InMemory, InMemory)]) -> Arc<Self> {
        let models = models
            .iter()
            .map(|(name, open, signed)| {
                let signed = signed.clone().with_credential();
                ((*name).to_owned(), (open.clone(), signed))
            })
            .collect();
        Arc::new(Self {
            models: Mutex::new(models),
            token: Mutex::new(Err(NoToken::NotThere)),
            reads: Mutex::new(0),
            going: Arc::default(),
            hangs: Mutex::new(false),
        })
    }

    /// The support assistant's model alone, which anyone can read.
    fn qwen() -> Arc<Self> {
        Self::with(&[("Qwen/Qwen3.6-27B-FP8", qwen_27b(), qwen_27b())])
    }

    fn set(&self, name: &str, source: InMemory) {
        let both = (source.clone(), source.with_credential());
        self.models.lock().unwrap().insert(name.to_owned(), both);
    }

    fn reads(&self) -> usize {
        *self.reads.lock().unwrap()
    }

    /// How many reads go on now.
    fn going(&self) -> usize {
        Arc::strong_count(&self.going) - 1
    }
}

impl Reads for Fake {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
        *self.reads.lock().unwrap() += 1;
        let hangs = *self.hangs.lock().unwrap();
        let found = self.models.lock().unwrap().get(&wanted.model).cloned();
        let (open, signed) = found.unwrap_or_else(|| {
            let none = InMemory::new(&wanted.model, "c0").failing(SourceError::NoRepository);
            (none.clone(), none.with_credential())
        });
        let going = self.going.clone();
        Box::pin(async move {
            let _going = going;
            if hangs {
                std::future::pending::<()>().await;
            }
            read_with(
                wanted,
                "tenir-lab",
                |token| {
                    Ok(match token {
                        None => open.clone(),
                        Some(_) => signed.clone(),
                    })
                },
                |_| async { self.token.lock().unwrap().clone() },
            )
            .await
        })
    }
}

/// A record with a keeper, and people who open pull requests on it.
struct Desk {
    dir: TempDir,
    /// What main held at first.
    record: Files,
    keeper: Keeper<LocalHost, GitDir>,
    fake: Arc<Fake>,
}

fn files(charter: &str) -> Files {
    [
        ("charter/lab.yaml", charter),
        ("workloads/support/search/workload.yaml", SERVES),
        ("platform/lab/platform.yaml", PLATFORM),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_owned(), Some(text.as_bytes().to_vec())))
    .collect()
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

/// The gate's answer to a pull request, as it will be once models are ready.
fn gate(input: &tenir_githost::local::GateInput<'_>) -> Gate {
    let read = |at: &tenir_githost::Revision| Snapshot::from_git(input.repository, &at.0).unwrap();
    let ((base, base_errors), (head, head_errors)) = (read(input.base), read(input.head));
    let report = tenir_charter::evaluate::verdict_as_if_models_were_served(
        tenir_charter::Revision {
            snapshot: &base,
            errors: &base_errors,
        },
        tenir_charter::Revision {
            snapshot: &head,
            errors: &head_errors,
        },
        tenir_charter::Request {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            rendered: true,
            now: crate::now(),
        },
        &Index::builtin().unwrap(),
    );
    if report.passed {
        Gate::Passed
    } else {
        Gate::Pending
    }
}

impl Desk {
    fn new(charter: &str, fake: Arc<Fake>) -> Self {
        Self::on(&files(charter), fake)
    }

    fn on(record: &Files, fake: Arc<Fake>) -> Self {
        let dir = TempDir::new().unwrap();
        LocalHost::create(dir.path(), record, "tenir[bot]", identity(), Box::new(gate)).unwrap();
        let keeper = Self::start(&dir, &fake);
        Self {
            dir,
            record: record.clone(),
            keeper,
            fake,
        }
    }

    fn start(dir: &TempDir, fake: &Arc<Fake>) -> Keeper<LocalHost, GitDir> {
        let host = LocalHost::open(dir.path(), "tenir[bot]", identity(), Box::new(gate)).unwrap();
        let source = GitDir(host.repository().to_owned());
        let packs = Index::builtin().unwrap();
        let mut keeper = Keeper::new(Name::new("lab").unwrap(), host, source, packs)
            .with_checkpoints(fake.clone());
        keeper.declared.as_if_served = true;
        keeper.draft_again_after = Duration::ZERO;
        keeper
    }

    /// The keeper stops, and another one starts on the same record.
    fn restart(&mut self) {
        self.keeper = Self::start(&self.dir, &self.fake);
    }

    fn declare(&self, source: &str, callers: &[&str], traffic: &str) -> ChangeRef {
        self.declare_as("sam", source, callers, traffic)
    }

    fn declare_as(&self, who: &str, source: &str, callers: &[&str], traffic: &str) -> ChangeRef {
        let change = model_declaration(&DeclaredModel {
            source: ModelSource::parse(source).unwrap(),
            team: Name::new("support").unwrap(),
            name: Name::new("support-assistant").unwrap(),
            callers: callers.iter().map(|c| Caller::parse(c).unwrap()).collect(),
            traffic: (!traffic.is_empty()).then(|| traffic.to_owned()),
        })
        .unwrap();
        self.keeper.host.open_change_as(change, who).unwrap()
    }

    /// The support assistant, with all that its team knows.
    fn assistant(&self) -> ChangeRef {
        self.declare(QWEN, &CALLERS, TRAFFIC)
    }

    /// The workload file at the pull request's head.
    async fn file(&self, change: &ChangeRef) -> String {
        let head = self.keeper.host.change(change).await.unwrap().head;
        let (record, _) = self.keeper.source.record(&head).await.unwrap();
        String::from_utf8(record.files[FILE].clone()).unwrap()
    }

    fn push(&self, change: &ChangeRef, path: &str, text: &str) {
        let files = [(path.to_owned(), Some(text.as_bytes().to_vec()))].into();
        self.keeper
            .host
            .push_to_change_as(change, files, "sam")
            .unwrap();
    }

    /// What main holds from now on in `path`.
    async fn on_main(&self, path: &str, text: &str) {
        let change = tenir_githost::NewChange {
            branch: format!("main-{}", path.replace(['/', '.'], "-")),
            title: "A change of main".into(),
            body: String::new(),
            files: [(path.to_owned(), Some(text.as_bytes().to_vec()))].into(),
        };
        let host = &self.keeper.host;
        // What the charter says is for ops to change, and what is placed is
        // for Tenir.
        let who = if path.starts_with("charter/") {
            "avery"
        } else if path.starts_with("platform/") {
            "tenir[bot]"
        } else {
            "sam"
        };
        let change = host.open_change_as(change, who).unwrap();
        host.approve(&change, who).unwrap();
        host.merge(&change).await.unwrap();
    }

    /// One tick's part for the models, and then the status it shows of the
    /// assistant.
    async fn tick(&self) -> String {
        self.keeper.forget_open();
        let head = self.keeper.host.head().await.unwrap();
        let (record, errors) = self.keeper.source.record(&head).await.unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let charter = record.charters.values().next().unwrap();
        self.keeper
            .draft_models(&record, &head, charter)
            .await
            .unwrap();
        // What serves is as it was, and Tenir opened nothing.
        for path in [
            "platform/lab/platform.yaml",
            "workloads/support/search/workload.yaml",
        ] {
            let was = self.record.get(path).cloned().flatten();
            assert_eq!(record.files.get(path), was.as_ref(), "{path}");
        }
        assert_eq!(self.keeper.host.head().await.unwrap(), head);
        let open = self.keeper.host.all_open_changes().await.unwrap();
        assert!(open.iter().all(|c| c.author != "tenir[bot]"), "{open:#?}");

        self.status().await
    }

    /// The status of the assistant, before Tenir answers anything new: what
    /// it says first after a push or a restart.
    async fn status(&self) -> String {
        self.view("support/support-assistant").await.0
    }

    /// The status of a workload, and the rows of the card beside it.
    async fn view(&self, workload: &str) -> (String, usize) {
        self.keeper.forget_open();
        let head = self.keeper.host.head().await.unwrap();
        let (record, _) = self.keeper.source.record(&head).await.unwrap();
        self.keeper.observe(&record).await;
        let views = self.keeper.views.lock().unwrap();
        let views = &views.as_ref().unwrap().workloads;
        let view = views.iter().find(|v| v.workload == workload);
        view.map(|v| (v.because.clone(), v.card.len()))
            .unwrap_or_default()
    }

    /// What `tenir accept` commits for the workload of `path`, or why it
    /// accepts nothing.
    async fn accept(&self, change: &ChangeRef, path: &str) -> Result<Files, String> {
        let host = &self.keeper.host;
        let head = host.change(change).await.unwrap().head;
        let comments = host.comments(change).await.unwrap();
        tenir_api::host::draft_lacking(host.repository(), &comments, "tenir[bot]", &head, path)
            .map_err(|e| e.to_string())
    }

    /// Tenir's comments on the pull request, with the commits of this
    /// record named alike in every run.
    async fn said(&self, change: &ChangeRef) -> Vec<String> {
        let head = self.keeper.host.change(change).await.unwrap().head;
        let main = self.keeper.host.head().await.unwrap();
        let comments = self.keeper.host.comments(change).await.unwrap();
        comments
            .into_iter()
            .filter(|c| c.author == "tenir[bot]")
            .map(|c| c.body.replace(&head.0, "<head>").replace(&main.0, "<main>"))
            .map(|body| without_what_it_rests_on(&body))
            .collect()
    }

    async fn only(&self, change: &ChangeRef) -> String {
        let said = self.said(change).await;
        assert_eq!(said.len(), 1, "{said:#?}");
        said.into_iter().next().unwrap()
    }
}

const FILE: &str = "workloads/support/support-assistant/workload.yaml";
const VPN: &str = "workloads/support/support-assistant/scenarios/vpn/scenario.yaml";
const SCENARIO: &str = "kind: Scenario\nversion: v1alpha1\nmessages:\n  - { role: user, content: \"How do I reset my VPN token?\" }\ncheck: { output: \"(?i)token\" }\n";
const CALLERS: [&str; 2] = ["growth/triage", "pod:support-apps/assistant"];

/// The card without the drafted file, which other tests read.
fn above_the_file(card: &str) -> &str {
    card.split("<!-- tenir:card-main")
        .next()
        .unwrap()
        .trim_end()
}

#[tokio::test]
async fn with_all_that_its_team_knows_the_first_answer_is_the_whole_card() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    let status = desk.tick().await;
    insta::assert_snapshot!("the_card", desk.only(&change).await);
    assert_eq!(status, "Tenir drafted it in #1; nobody has accepted it");

    // Nothing moved, so nothing is said again, nor read again.
    let status = desk.tick().await;
    assert_eq!(status, "Tenir drafted it in #1; nobody has accepted it");
    assert_eq!(desk.said(&change).await.len(), 1);
    assert_eq!(desk.fake.reads(), 1);
}

#[tokio::test]
async fn the_team_accepts_the_card_as_it_accepts_any_other() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.tick().await;
    let host = &desk.keeper.host;
    assert_eq!(host.change(&change).await.unwrap().gate, Gate::Pending);

    let lacking = |head: tenir_githost::Revision, comments: Vec<tenir_githost::Comment>| {
        tenir_api::host::draft_lacking(host.repository(), &comments, "tenir[bot]", &head, FILE)
    };
    let head = host.change(&change).await.unwrap().head;
    let comments = host.comments(&change).await.unwrap();
    let draft = lacking(head, comments).unwrap();
    assert_eq!(draft.keys().collect::<Vec<_>>(), [FILE]);
    host.push_to_change_as(&change, draft, "sam").unwrap();
    host.approve(&change, "sam").unwrap();
    assert_eq!(host.change(&change).await.unwrap().gate, Gate::Passed);
    // The card is of this very file: nothing new to say, after a restart
    // either.
    desk.tick().await;
    desk.restart();
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 1);

    // A model that the card did not read is not accepted with it.
    let host = &desk.keeper.host;
    let other = desk
        .file(&change)
        .await
        .replace("a56219b8202864dc6d3e565be5ff1eea01f54cb4", "main");
    desk.push(&change, FILE, &other);
    let head = host.change(&change).await.unwrap().head;
    let comments = host.comments(&change).await.unwrap();
    let why =
        tenir_api::host::draft_lacking(host.repository(), &comments, "tenir[bot]", &head, FILE)
            .unwrap_err();
    insta::assert_snapshot!("accept_of_another_model", why);
    // Tenir reads the new one, and its card follows.
    desk.tick().await;
    assert_eq!(desk.said(&change).await.len(), 2);
}

#[tokio::test]
async fn what_only_the_team_knows_is_asked_once() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare(QWEN, &[], "");
    let status = desk.tick().await;
    insta::assert_snapshot!("asks_for_both", desk.only(&change).await);
    insta::assert_snapshot!("asks_for_both_status", status);

    // They answer one half: Tenir asked for the rest already.
    let file = desk.file(&change).await;
    let with_callers = format!("{file}serve: {{ callers: [growth/triage] }} # the triage agent\n");
    desk.push(&change, FILE, &with_callers);
    let status = desk.tick().await;
    desk.restart();
    assert_eq!(desk.tick().await, status);
    insta::assert_snapshot!("asks_for_the_rest_status", status);
    assert_eq!(desk.said(&change).await.len(), 1);

    // The other half, and the card follows, with their words as they wrote
    // them.
    let whole = format!(
        "{with_callers}traffic:\n  chat:\n    shape: {{ prompt: 2300, output: 250 }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }}\n"
    );
    desk.push(&change, FILE, &whole);
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2);
    let drafted = tenir_githost::drafted::Draft::read(&said[1]).unwrap();
    insta::assert_snapshot!(
        "the_drafted_file",
        String::from_utf8_lossy(&drafted.files[FILE])
    );
}

#[tokio::test]
async fn only_what_is_missing_is_asked() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare(QWEN, &[], CHAT);
    let status = desk.tick().await;
    let mut said = format!("{status}\n\n{}\n\n----\n", desk.only(&change).await);

    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare(QWEN, &CALLERS, "");
    let status = desk.tick().await;
    let _ = write!(said, "{status}\n\n{}", desk.only(&change).await);
    insta::assert_snapshot!("asks_for_one", said);
}

/// The charter with `from` in place of `to`.
fn charter(changes: &[(&str, &str)]) -> String {
    changes
        .iter()
        .fold(CHARTER.to_owned(), |charter, (from, to)| {
            assert!(charter.contains(from), "{from}");
            charter.replace(from, to)
        })
}

/// [`files`] with no model on the platform.
fn unplaced(charter: &str) -> Files {
    let mut record = files(charter);
    let (none_placed, _) = PLATFORM.split_once("models:").unwrap();
    let path = "platform/lab/platform.yaml".to_owned();
    record.insert(path, Some(none_placed.into()));
    record
}

const SHARE: &str = "gpus: { nvidia-h100-80gb: 6, nvidia-l4: 1 }";
const NO_SHARE: (&str, &str) = (
    ", gpus: { nvidia-h100-80gb: 6, nvidia-l4: 1 }, proofs: { gpuHoursPerWeek: 12 }",
    "",
);
const WITH_SECRET: &str =
    "checkpoints: { storageClass: standard-rwx, readSecret: hf-token }\nauthority:";

/// Each thing that stops a model: one sentence on its pull request and in
/// its status, said once, and the model that serves stays as it is.
#[tokio::test]
async fn a_model_that_cannot_be_served_gets_one_sentence() {
    let gated = || {
        let open = qwen_27b().failing_reads(SourceError::Gated);
        Fake::with(&[("Qwen/Qwen3.6-27B-FP8", open.clone(), open)])
    };
    let one = |source: InMemory| Fake::with(&[("x/y", source.clone(), source)]);
    let pickled = with_config(LLAMA, &[("pytorch_model.bin", b"x")]);
    let secret = charter(&[("authority:", WITH_SECRET)]);
    let conversation = "chat:\n  shape: { prompt: 9000, sharedPrefix: 1000, output: 2000, turns: 40, gap: 60s }\n  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\n";
    let long = "documents:\n  shape: { prompt: 300000, output: 300 }\n  slo: { ttft: 5s, tpot: 80ms, goodput: 95% }\n";
    let no_key = gated();
    *no_key.token.lock().unwrap() = Err(NoToken::NoKey);
    let no_access = gated();
    *no_access.token.lock().unwrap() = Ok("hf_x".into());
    let nowhere = Fake::with(&[(
        "Qwen/Qwen3.6-27B-FP8",
        qwen_27b().failing_reads(SourceError::Gated),
        qwen_27b(),
    )]);
    *nowhere.token.lock().unwrap() = Ok("hf_x".into());
    let no_class = charter(&[(
        "authority:",
        "checkpoints: { readSecret: hf-token }\nauthority:",
    )]);
    let small = charter(&[
        (SHARE, "gpus: { nvidia-l4: 1 }"),
        ("memory: 80Gi", "memory: 24Gi"),
    ]);
    let no_gpu = {
        let (before, rest) = CHARTER.split_once("gpus:\n").unwrap();
        let (_, after) = rest.split_once("allocations:\n").unwrap();
        format!("{before}allocations:\n{after}").replace(NO_SHARE.0, NO_SHARE.1)
    };

    let cases: Vec<(&str, String, Arc<Fake>, &str, &str)> = vec![
        ("does not fit any GPU", small, Fake::qwen(), QWEN, TRAFFIC),
        (
            "no such revision",
            CHARTER.into(),
            Fake::qwen(),
            "hf://Qwen/Qwen3.6-27B-FP8:v2",
            TRAFFIC,
        ),
        (
            "no safetensors",
            CHARTER.into(),
            one(pickled),
            "hf://x/y",
            TRAFFIC,
        ),
        (
            "no such model, or private",
            CHARTER.into(),
            Fake::qwen(),
            "hf://x/z",
            TRAFFIC,
        ),
        (
            "gated, and the charter names no Secret",
            CHARTER.into(),
            gated(),
            QWEN,
            TRAFFIC,
        ),
        (
            "gated, and the Secret is not there",
            secret.clone(),
            gated(),
            QWEN,
            TRAFFIC,
        ),
        (
            "gated, and the Secret holds no token",
            secret.clone(),
            no_key,
            QWEN,
            TRAFFIC,
        ),
        (
            "gated, and the token's account has no access",
            secret.clone(),
            no_access,
            QWEN,
            TRAFFIC,
        ),
        (
            "gated, no place to keep it, and no model placed",
            no_class.clone(),
            nowhere.clone(),
            QWEN,
            TRAFFIC,
        ),
        (
            "gated, no place to keep it, and a model placed",
            no_class,
            nowhere,
            QWEN,
            TRAFFIC,
        ),
        (
            "too long a prompt",
            CHARTER.into(),
            Fake::qwen(),
            QWEN,
            long,
        ),
        (
            "too long a conversation",
            CHARTER.into(),
            Fake::qwen(),
            QWEN,
            conversation,
        ),
        (
            "no answer from Hugging Face",
            CHARTER.into(),
            Fake::with(&[(
                "Qwen/Qwen3.6-27B-FP8",
                qwen_27b().failing(SourceError::NoAnswer("503".into())),
                qwen_27b(),
            )]),
            QWEN,
            TRAFFIC,
        ),
        ("no GPU in the charter", no_gpu, Fake::qwen(), QWEN, TRAFFIC),
        (
            "no model may run",
            charter(&[("  - { type: model, sandbox: none }\n", "")]),
            Fake::qwen(),
            QWEN,
            TRAFFIC,
        ),
    ];
    let mut all = String::new();
    for (case, charter, fake, source, traffic) in cases {
        let record = if case.contains("no model placed") {
            unplaced(&charter)
        } else {
            files(&charter)
        };
        let mut desk = Desk::on(&record, fake);
        let change = desk.declare(source, &CALLERS, traffic);
        let status = desk.tick().await;
        let said = desk.only(&change).await;
        // What to do next fits what stops it: each cure that the sentence
        // names is still open after it.
        let in_the_file = ["`model.source`", "hoose ", "declare a shorter"];
        let in_the_file = in_the_file.iter().any(|w| said.contains(w));
        let by_others = said.contains("ask ops") || said.contains("ask for access");
        if said.contains("there is nothing to push here") {
            assert!(!in_the_file && by_others, "{case}: {said}");
        }
        if said.contains("Change the file in this pull request") {
            assert!(!by_others, "{case}: {said}");
        }
        let _ = write!(all, "## {case}\n\n{said}\n\nstatus: {status}\n\n\n");
        // It stays said once: on the next tick, and after a restart.
        desk.tick().await;
        desk.restart();
        assert_eq!(desk.tick().await, status, "{case}");
        assert_eq!(desk.said(&change).await.len(), 1, "{case}");
    }
    insta::assert_snapshot!("cannot", all);
}

#[tokio::test]
async fn a_file_that_asks_for_what_cannot_be_gets_one_sentence() {
    let mut all = String::new();
    let cases = [
        ("an object store", "s3://acme-models/qwen3-6-27b", ""),
        ("a volume", "pvc://acme-models/qwen3-6-27b", ""),
        (
            "too few GPUs",
            QWEN,
            "allocation: { gpus: { nvidia-l4: 1 } }\n",
        ),
        (
            "a GPU nobody described",
            QWEN,
            "allocation: { gpus: { nvidia-a100: 1 } }\n",
        ),
    ];
    let two = charter(&[(
        "memory: 24Gi\n    perNode: 1",
        "memory: 24Gi\n    perNode: 4",
    )]);
    for (case, source, more) in cases {
        let desk = Desk::new(&two, Fake::qwen());
        let change = desk.assistant();
        let file = desk.file(&change).await.replace(QWEN, source);
        desk.push(&change, FILE, &format!("{file}{more}"));
        let status = desk.tick().await;
        let _ = write!(
            all,
            "## {case}\n\n{}\n\nstatus: {status}\n\n\n",
            desk.only(&change).await
        );
    }
    insta::assert_snapshot!("cannot_by_the_file", all);
}

/// A model that is accepted already gets the card of what it changes to, which
/// says what stays while the new version is tried.
#[tokio::test]
async fn a_change_of_an_accepted_model_has_a_card() {
    let mut all = String::new();
    let theirs = "workloads/support/search/workload.yaml";
    let one = "nvidia-h100-80gb: 1";
    let two = SERVES.replace(one, "nvidia-h100-80gb: 2");
    let longest = two.replace("prompt: 2000", "prompt: 130000");
    let cases = [
        ("faster", SERVES.replace("ttft: 1s", "ttft: 500ms")),
        (
            "another model, with room for both",
            two.replace(
                "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                QWEN,
            ),
        ),
        (
            "the settings that serve, and another promise",
            longest.replace("ttft: 1s", "ttft: 500ms"),
        ),
        (
            "another caller and another name",
            SERVES
                .replace("support-apps/search", "support-apps/find")
                .replace("name: search", "name: find"),
        ),
    ];
    // Another version is tried beside the one that serves, for that file.
    let tried = PLATFORM.to_owned()
        + "      - id: 393dd8ea
        source: hf://Qwen/Qwen3-8B:1111111111111111111111111111111111111111
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 0
        phase: proving
";
    // Its callers move to that one, and then all of them are there.
    let serves = tried.replace("phase: proving", "phase: serving");
    let moving = serves
        .replace(
            "replicas: 1\n        weight: 100",
            "replicas: 2\n        weight: 50",
        )
        .replace("weight: 0", "weight: 50");
    let held = serves
        .replace(
            "weight: 100\n        phase: serving",
            "weight: 0\n        phase: leaving",
        )
        .replace(
            "weight: 0\n        phase: serving",
            "weight: 100\n        phase: serving",
        );
    let third = SERVES.replace(one, "nvidia-h100-80gb: 2").replace(
        "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
        QWEN,
    );
    let on_its_way = [
        ("another one, while the callers move", moving, third.clone()),
        ("another one, while the last is held", held.clone(), third),
        ("what served before, while it is held", held, two.clone()),
    ];
    let alone = cases.map(|(case, file)| (case, PLATFORM.to_owned(), file));
    let more = SERVES.replace(one, "nvidia-h100-80gb: 3");
    let nothing_new = [
        ("more GPUs, and nothing else", PLATFORM.to_owned(), more),
        ("what serves again, while another is tried", tried, two),
    ];
    let cases = alone.into_iter().chain(nothing_new).chain(on_its_way);
    for (case, platform, file) in cases {
        let mut record = files(CHARTER);
        let at = "platform/lab/platform.yaml".to_owned();
        record.insert(at, Some(platform.into_bytes()));
        let desk = Desk::on(&record, Fake::qwen());
        let revision = "9c925d64d72725edaf899c6cb9c377fd0709d9c5";
        let small = fixture("qwen3.6-27b-fp8", "Qwen/Qwen3-8B", revision);
        desk.fake.set("Qwen/Qwen3-8B", small);
        let change = tenir_githost::NewChange {
            branch: "other".into(),
            title: "Another version".into(),
            body: String::new(),
            files: [(theirs.to_owned(), Some(file.into_bytes()))].into(),
        };
        let change = desk.keeper.host.open_change_as(change, "sam").unwrap();
        desk.tick().await;
        desk.tick().await;
        let _ = write!(all, "## {case}\n\n{}\n\n\n", desk.only(&change).await);
    }
    insta::assert_snapshot!("a_change_of_an_accepted_model", all);
}

#[tokio::test]
async fn what_ops_must_give_is_on_the_card() {
    let mut all = String::new();
    let taken = "gpus: { nvidia-h100-80gb: 1, nvidia-l4: 1 }";
    let one_left = "gpus: { nvidia-h100-80gb: 2 }";
    let two_a_node = "memory: 48Gi\n    perNode: 4";
    let cases = [
        ("no GPU is free in the share", charter(&[(SHARE, taken)])),
        ("one is free", charter(&[(SHARE, one_left)])),
        ("no share of any GPU", charter(&[NO_SHARE])),
        (
            "a share of a GPU that does not hold it",
            charter(&[(SHARE, "gpus: { nvidia-l4: 4 }")]),
        ),
        (
            "no budget for proofs",
            charter(&[(", proofs: { gpuHoursPerWeek: 12 }", "")]),
        ),
        (
            "ops settled the rest, the team's first model with it",
            charter(&[
                ("platform-install: ask", "platform-install: alone"),
                ("  team: ask", "  team: alone"),
            ]),
        ),
        ("the team's first model", CHARTER.to_owned()),
        (
            "nobody may bring the team's first model",
            charter(&[("  team: ask", "  team: never")]),
        ),
        (
            "nobody may give more",
            charter(&[
                (SHARE, taken),
                ("allocation: ask", "allocation: never"),
                ("platform-install: ask", "platform-install: never"),
            ]),
        ),
        (
            "a copy on two smaller GPUs, too close to tell",
            charter(&[(
                "memory: 80Gi\n    perNode: 1",
                "memory: 20Gi\n    perNode: 2",
            )]),
        ),
        (
            "a caller that the charter does not name",
            charter(&[("    namespaces: [support-apps]\n", "")]),
        ),
        (
            "four GPUs of the same size on a node",
            charter(&[
                ("memory: 24Gi\n    perNode: 1", two_a_node),
                (SHARE, "gpus: { nvidia-l4: 3 }"),
            ]),
        ),
    ];
    for (case, charter) in cases {
        let record = if case.contains("first model") {
            unplaced(&charter)
        } else {
            files(&charter)
        };
        let desk = Desk::on(&record, Fake::qwen());
        let change = desk.assistant();
        let status = desk.tick().await;
        assert_eq!(status, "Tenir drafted it in #1; nobody has accepted it");
        let card = desk.only(&change).await;
        let _ = write!(all, "## {case}\n\n{}\n\n\n", above_the_file(&card));
    }
    insta::assert_snapshot!("cards_for_ops", all);
}

/// The cluster had its own cert-manager and KServe, so Tenir's platform lists
/// neither. The charter may name its Prometheus too.
#[tokio::test]
async fn ops_are_not_asked_for_an_install_that_is_done() {
    let own = "mustReuse:\n  prometheus: http://prometheus.monitoring.svc:9090";
    let own = charter(&[("mustReuse:", own)]);
    for (charter, packs, asked) in [
        (CHARTER, &["model-door", "prometheus"][..], false),
        (CHARTER, &["model-door"][..], true),
        (&own, &["model-door"][..], false),
        (&own, &[][..], true),
    ] {
        let mut components = "components:\n".to_owned();
        for pack in packs {
            let _ = writeln!(
                components,
                "  - {{ name: {pack}, pack: {pack}, version: v1, reason: Models need it. }}"
            );
        }
        if packs.is_empty() {
            components = "components: []\n".to_owned();
        }
        let mut record = files(charter);
        record.insert(
            "platform/lab/platform.yaml".to_owned(),
            Some(PLATFORM.replace("components: []\n", &components).into()),
        );
        let desk = Desk::on(&record, Fake::qwen());
        let change = desk.assistant();
        desk.tick().await;
        let card = desk.only(&change).await;
        let says = card.contains("approve the install of what serves models");
        assert_eq!(says, asked, "{packs:?}\n{card}");
    }
}

#[tokio::test]
async fn a_sign_in_that_works_is_on_the_card_only_where_ops_have_more_to_do() {
    let fake = Fake::with(&[(
        "Qwen/Qwen3.6-27B-FP8",
        qwen_27b().failing_reads(SourceError::Gated),
        qwen_27b(),
    )]);
    let desk = Desk::new(&charter(&[("authority:", WITH_SECRET)]), fake.clone());
    let change = desk.assistant();
    let status = desk.tick().await;
    assert!(status.contains("is not in `tenir-lab`"), "{status}");

    // Ops make the Secret, and Tenir goes on by itself.
    *fake.token.lock().unwrap() = Ok("hf_x".into());
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2, "{said:#?}");
    assert!(
        said[1].contains("make the Secret hf-token in tenir-models-support too"),
        "{}",
        said[1]
    );
}

#[tokio::test]
async fn scenarios_are_on_the_card_with_how_many_must_pass() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.assistant();
    desk.push(&change, VPN, SCENARIO);
    desk.tick().await;
    let card = desk.only(&change).await;
    insta::assert_snapshot!("a_card_with_a_scenario", above_the_file(&card));
    let drafted = tenir_githost::drafted::Draft::read(&card).unwrap();
    let file = String::from_utf8_lossy(&drafted.files[FILE]).into_owned();
    assert!(file.ends_with("pass: 1 of 1\n"), "{file}");
}

#[tokio::test]
async fn no_answer_is_asked_again_and_said_once() {
    let away = qwen_27b().failing(SourceError::NoAnswer("503".into()));
    let fake = Fake::with(&[("Qwen/Qwen3.6-27B-FP8", away.clone(), away)]);
    let desk = Desk::new(CHARTER, fake.clone());
    let change = desk.assistant();
    for reads in 1..4 {
        desk.tick().await;
        assert_eq!(fake.reads(), reads);
        assert_eq!(desk.said(&change).await.len(), 1);
    }
    fake.set("Qwen/Qwen3.6-27B-FP8", qwen_27b());
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2);
    assert!(said[1].starts_with("```text\nsupport-assistant · proposed\n"));
}

#[tokio::test]
async fn a_team_that_changes_its_file_is_answered_again() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare("hf://Qwen/Qwen3.6-27B-FP8:v2", &[], "");
    desk.tick().await;
    let file = desk.file(&change).await;
    desk.push(&change, FILE, &file.replace(":v2", ""));
    desk.tick().await;
    // A wrong revision again, while the question is open: when it is mended,
    // the question is not asked twice.
    desk.push(&change, FILE, &file);
    desk.tick().await;
    desk.push(&change, FILE, &file.replace(":v2", ""));
    desk.tick().await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 4, "{said:#?}");
    assert_eq!(said[0], said[2]);
    assert!(said[1].contains("```yaml"));
    insta::assert_snapshot!("goes_on_after_a_stop", said[3]);

    // And a file that changes after its card gets a card of its own.
    let whole = format!(
        "{}serve: {{ callers: [growth/triage] }}\ntraffic:\n  chat:\n    shape: {{ prompt: 2300, output: 250 }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }}\n",
        file.replace(":v2", "")
    );
    desk.push(&change, FILE, &whole);
    desk.tick().await;
    desk.push(&change, FILE, &whole.replace("ttft: 1s", "ttft: 2s"));
    desk.tick().await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 6);
    assert!(
        said[5].contains("the first token within 2 s"),
        "{}",
        said[5]
    );
}

#[tokio::test]
async fn a_card_is_made_again_once_main_no_longer_says_the_same() {
    let desk = Desk::new(
        &charter(&[(SHARE, "gpus: { nvidia-h100-80gb: 3 }")]),
        Fake::qwen(),
    );
    let change = desk.assistant();
    desk.tick().await;
    assert!(
        desk.only(&change)
            .await
            .contains("up to 2 nvidia-h100-80gb of support's 3")
    );

    // Another model of the team is accepted, and takes one of the two.
    let other = SERVES.replace("name: search", "name: ranking");
    desk.on_main("workloads/support/ranking/workload.yaml", &other)
        .await;
    desk.tick().await;
    desk.tick().await;
    let said = desk.said(&change).await;
    assert_eq!(said.len(), 2);
    assert!(
        said[1].contains("up to 1 nvidia-h100-80gb of support's 3"),
        "{}",
        said[1]
    );
}

#[tokio::test]
async fn someone_who_is_not_on_the_team_is_told_once_and_nothing_is_read() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    let change = desk.declare_as("mallory", QWEN, &CALLERS, TRAFFIC);
    desk.tick().await;
    desk.tick().await;
    let said = desk.only(&change).await;
    assert!(said.starts_with("mallory is not a member of support in the charter"));
    assert_eq!(desk.fake.reads(), 0);
}

/// The keeper's own tick reaches the declared models, among all that it does.
#[tokio::test]
async fn a_whole_tick_posts_the_card() {
    // Without a platform there is nothing rendered that a tick would mend
    // first.
    let mut record = files(CHARTER);
    record.retain(|path, _| path.starts_with("charter/"));
    let desk = Desk::on(&record, Fake::qwen());
    let change = desk.assistant();
    let status = desk.keeper.tick().await;
    let failed = matches!(status, crate::Status::Failed { .. });
    assert!(!failed, "{status:?}");
    let said = desk.only(&change).await;
    assert!(said.starts_with("```text\nsupport-assistant · proposed\n"));
    desk.keeper.tick().await;
    assert_eq!(desk.only(&change).await, said);
}

/// Hugging Face that never answers takes a moment of each tick, and no more.
#[tokio::test(start_paused = true)]
async fn a_slow_answer_holds_up_nothing() {
    let desk = Desk::new(CHARTER, Fake::qwen());
    *desk.fake.hangs.lock().unwrap() = true;
    let change = desk.assistant();
    let status = desk.tick().await;
    assert_eq!(status, "Tenir is reading the model's files in #1");
    desk.tick().await;
    assert_eq!(desk.fake.reads(), 1);
    assert!(desk.said(&change).await.is_empty());
}

/// The keeper follows the gate: what the gate refuses, it does not answer,
/// and the status says that models are not ready, not that Tenir is at work.
#[tokio::test]
async fn nothing_is_said_of_a_model_until_the_gate_takes_models() {
    let mut desk = Desk::new(CHARTER, Fake::qwen());
    desk.keeper.declared.as_if_served = false;
    let change = desk.assistant();
    let status = desk.tick().await;
    let (head, _) = {
        let head = desk.keeper.host.change(&change).await.unwrap().head;
        desk.keeper.source.record(&head).await.unwrap()
    };
    assert_eq!(served(), tenir_charter::models::refusals(&head).is_empty());
    if !served() {
        assert_eq!(status, tenir_charter::models::NOT_READY);
        assert!(desk.said(&change).await.is_empty());
        assert_eq!(desk.fake.reads(), 0);
    }
}
