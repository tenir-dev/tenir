// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper leaves of a model that it takes off: a note, by which the
//! model's callers read at the door that it was retired, and which the keeper
//! drops by itself. The gate judges each change as it would in a build that
//! serves models. Nothing here runs on a cluster.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use k8s_openapi::api::batch::v1::Job;
use tempfile::TempDir;
use tenir_cluster::for_models::{Seen, Served, There};
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost};
use tenir_keeper::adopt::Found as OnTheCluster;
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
use tenir_keeper::model::reads::{Found, Reading, Reads, Wanted};
use tenir_keeper::model::{CacheType, Checkpoint, Kept, KvCache};
use tenir_keeper::plan::{ForModels, Inputs, plan};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::RetiredModel;
use tenir_record::platform::{Component, Platform};
use tenir_record::values::Date;
use tenir_record::{Name, Snapshot};

const CALLERS: &str = "platform/lab/models/door/network-policy.yaml";
const ROUTES: &str = "platform/lab/models/door/door-routes.yaml";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// Argo CD, which applies every commit at once.
#[derive(Clone)]
struct Applies;

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            synced: true,
            revision: Some(revision.to_owned()),
            healthy: true,
            message: None,
        })
    }

    async fn target(&self, _: &AppRef) -> Result<Target, tenir_cluster::Error> {
        Ok(Target {
            revision: "main".into(),
            keeps_a_pin: true,
            synced: None,
        })
    }

    async fn pin(&self, _: &AppRef, _: &str) -> Result<(), tenir_cluster::Error> {
        Ok(())
    }
}

/// Every step's check passes.
struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: step.id.to_string(),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }]
    }

    async fn survey(&self, _: &Name, _: &Component, _: &Pack) -> OnTheCluster {
        OnTheCluster::Nothing
    }
}

/// What the cluster has of what models run on: nothing that is not Tenir's.
struct ForThem;

fn seen() -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        keda: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class: Some("standard".into()),
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: Served::Read(Vec::new()),
        scaled: Served::default(),
    }
}

impl ReadForModels for ForThem {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(async { Ok(seen()) })
    }
}

/// Hugging Face: every model there is the same small one.
struct Hub;

impl Reads for Hub {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
        let kept = vec![Kept {
            layers: 36,
            heads: 8,
            head_bytes: 512,
            last: None,
        }];
        Box::pin(async move {
            Ok(Found {
                checkpoint: Checkpoint {
                    model: wanted.model.clone(),
                    commit: wanted.revision.clone(),
                    files: Vec::new(),
                    weight_files: Vec::new(),
                    only_safetensors: true,
                    weights_bytes: 16_381_516_776,
                    least_weights_bytes: 16_381_516_776,
                    stored_bytes: 16_381_516_776,
                    architecture: "Qwen3ForCausalLM".into(),
                    layer_types: Vec::new(),
                    heads: 32,
                    kv_heads: 8,
                    head_dim: 128,
                    longest_context: 40_960,
                    mtp_layers: 0,
                    quantization: None,
                    kv: KvCache {
                        of_layers: 36,
                        of_type: Some(CacheType::Bits16),
                        most: kept.clone(),
                        least: kept,
                        state: false,
                        unsure: None,
                    },
                },
                signed_in: false,
            })
        })
    }
}

/// A cluster on which no fetch runs, and every server starts.
struct Quiet;

impl OnCluster for Quiet {
    fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async {
            Ok(Fetches {
                jobs: Vec::new(),
                there: Default::default(),
            })
        })
    }

    fn log<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, String> {
        Box::pin(async { Err("no such pod".to_owned()) })
    }

    fn start<'a>(&'a self, _: &'a Name, _: &'a Job) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn delete<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn node_answers<'a>(&'a self, _: &'a str) -> Answer<'a, Option<bool>> {
        Box::pin(async { Ok(Some(true)) })
    }

    fn server<'a>(&'a self, _: &'a Name, _: &'a str, _: u32) -> Answer<'a, Server> {
        Box::pin(async { Ok(Server::Ready) })
    }
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.9.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: None,
        gitops_present: false,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

/// `record` with `files` laid over it.
fn with(record: &Snapshot, files: &Files) -> Snapshot {
    let mut all = record.files.clone();
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => all.insert(path.clone(), bytes.clone()),
            None => all.remove(path),
        };
    }
    let (record, errors) = Snapshot::from_files(all);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// The day `ago` days before today.
fn day(ago: i64) -> Date {
    let today = jiff::Timestamp::now().strftime("%Y-%m-%d").to_string();
    let today: jiff::civil::Date = today.parse().unwrap();
    let day = today.checked_sub(jiff::Span::new().days(ago));
    Date::parse(&day.unwrap().to_string()).unwrap()
}

/// The note of a model that `growth` retired `ago` days ago.
fn note(name: &str, caller: &str, ago: i64) -> RetiredModel {
    let day = day(ago);
    let text = format!(
        "{{ team: growth, name: {name}, callers: [\"{caller}\"], retired: {} }}",
        day.as_str()
    );
    serde_saphyr::from_str(&text).unwrap()
}

/// The record of a cluster with everything that models run on, with
/// `growth/answers` accepted, and placed where `placed` says so. `notes` are
/// those of earlier models.
fn record(placed: bool, notes: Vec<RetiredModel>) -> Snapshot {
    let trees = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let read = |name: &str| {
        let (tree, errors) = Snapshot::from_dir(&trees.join(name)).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        tree
    };
    let tree = read("models-with-volumes");
    let tasks = tree.files.keys().filter(|path| {
        path.starts_with("workloads/") && !path.starts_with("workloads/growth/answers/")
    });
    let tree = with(&tree, &tasks.map(|path| (path.clone(), None)).collect());
    let packs = Index::builtin().unwrap();
    let inputs = Inputs {
        for_models: Some(ForModels::Read(Box::new(seen()))),
        ..inputs()
    };
    let mut platform = tree.platforms[&lab()].clone();
    let planned = plan(&tree, &lab(), &packs, &inputs).components.into_iter();
    platform.components = planned.map(|p| p.component).collect();
    platform.models.clear();
    if placed {
        let mut entry = read("models-serving").platforms[&lab()].models[0].clone();
        entry.volume_size = tree.charters[&lab()].volume_size(&entry.versions);
        platform.models.push(entry);
    }
    platform.retired_models = notes;
    with(
        &tree,
        &platform_files(&tree, &lab(), &packs, &platform).unwrap(),
    )
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// The gate as `tenir verify` runs it, in a build that serves models. It
/// takes its time while `slow` says so.
fn gate(slow: &Arc<Mutex<bool>>) -> Box<GateFn> {
    let slow = slow.clone();
    let packs = Index::builtin().unwrap();
    Box::new(move |input| {
        if *slow.lock().unwrap() {
            return Gate::Pending;
        }
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: now(),
        };
        let (base, head) = (&input.base.0, &input.head.0);
        let judged =
            tenir_packs::gate::judge(input.repository, base, head, asked, &packs, &|_, _| {
                Vec::new()
            });
        let mut report = match judged {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        // This build refuses every model, and that alone is not judged here.
        report
            .errors
            .retain(|e| !e.message.starts_with("models are not ready"));
        report.passed = report.errors.is_empty() && report.verdicts.iter().all(|v| v.allowed());
        match tenir_packs::gate::said(&report) {
            Said::Passed => Gate::Passed,
            Said::Waiting | Said::Failed(_) => Gate::Failed {
                summary: report.to_text(),
            },
        }
    })
}

struct World {
    dir: TempDir,
    bare: PathBuf,
    slow: Arc<Mutex<bool>>,
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
}

impl World {
    fn of(record: &Snapshot) -> Self {
        let dir = TempDir::new().unwrap();
        let files = record.files.iter();
        let files = files.map(|(path, bytes)| (path.clone(), Some(bytes.clone())));
        let slow = Arc::new(Mutex::new(false));
        let host = LocalHost::create(
            dir.path(),
            &files.collect(),
            "tenir[bot]",
            identity("tenir[bot]"),
            gate(&slow),
        )
        .unwrap();
        let bare = host.repository().to_owned();
        let packs = Index::builtin().unwrap();
        let mut keeper = Keeper::new(lab(), host, GitDir(bare.clone()), packs)
            .with(Applies, Passes, inputs())
            .with_for_models(Arc::new(ForThem))
            .with_models_on(Arc::new(Quiet));
        keeper.declared.reads = Some(Arc::new(Hub));
        Self {
            dir,
            bare,
            slow,
            keeper,
        }
    }

    fn slow(&self, slow: bool) {
        *self.slow.lock().unwrap() = slow;
    }

    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        self.at(&head.0)
    }

    fn at(&self, revision: &str) -> Snapshot {
        let (record, errors) = Snapshot::from_git(&self.bare, revision).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    async fn platform(&self) -> Platform {
        self.main().await.platforms[&lab()].clone()
    }

    /// Commits `files` straight to `branch`.
    fn commit(&self, branch: &str, files: &Files) {
        let dir = TempDir::new().unwrap();
        let work = Workdir::clone(
            self.bare.to_str().unwrap(),
            &dir.path().join("work"),
            identity("avery"),
        )
        .unwrap();
        work.checkout(branch).unwrap();
        work.commit(files, "Another commit").unwrap();
        work.push(branch).unwrap();
    }

    /// The team retires the model.
    async fn retire(&self) {
        let main = self.main().await;
        let folder = "workloads/growth/answers/";
        let files = main.files.keys().filter(|path| path.starts_with(folder));
        self.commit("main", &files.map(|path| (path.clone(), None)).collect());
    }

    /// The team changes its model's file.
    async fn edit(&self, changes: &[(&str, &str)]) {
        let path = "workloads/growth/answers/workload.yaml";
        let main = self.main().await;
        let mut text = String::from_utf8(main.files[path].clone()).unwrap();
        for (was, is) in changes {
            assert!(text.contains(was), "{text}");
            text = text.replace(was, is);
        }
        let file = Some(text.into_bytes());
        self.commit("main", &Files::from([(path.to_owned(), file)]));
    }

    /// What `tenir status` says of the model.
    fn says(&self) -> String {
        let views = self.keeper.last_views().unwrap().workloads;
        let answers = views.iter().find(|v| v.workload == "growth/answers");
        answers.unwrap().because.clone()
    }

    async fn tick(&self) -> Status {
        let status = self.keeper.tick().await;
        assert!(
            !matches!(status, Status::Invalid { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        status
    }

    /// The text of a pull request.
    fn body(&self, change: &ChangeStatus) -> String {
        let file = format!("pulls/{}.json", change.change.number);
        let pull = std::fs::read(self.dir.path().join(file)).unwrap();
        let pull: serde_json::Value = serde_json::from_slice(&pull).unwrap();
        pull["body"].as_str().unwrap().to_owned()
    }

    async fn open(&self) -> Vec<ChangeStatus> {
        self.keeper.host.all_open_changes().await.unwrap()
    }

    /// Ticks until main's platform is as `done` says, with every approval
    /// that a change waits for.
    async fn until(&self, done: impl Fn(&Platform) -> bool) -> Platform {
        let mut all = Vec::new();
        for _ in 0..8 {
            let platform = self.platform().await;
            if done(&platform) {
                return platform;
            }
            all.push(self.tick().await);
            for change in self.open().await {
                self.keeper.host.approve(&change.change, "avery").unwrap();
            }
        }
        panic!("{all:#?}\n{:#?}", self.open().await);
    }
}

/// The model goes, and what is left of it is who may read that it is gone. A
/// note that is over goes with that change, and no change is made for it
/// before.
#[tokio::test(flavor = "multi_thread")]
async fn a_retired_model_leaves_a_note_and_an_old_one_goes() {
    let (young, old) = (
        note("drafts", "pod:drafts-apps/writer", 30),
        note("notes", "pod:notes-apps/writer", 31),
    );
    let world = World::of(&record(true, vec![young.clone(), old]));
    for _ in 0..3 {
        world.tick().await;
    }
    assert!(world.open().await.is_empty());
    assert_eq!(world.platform().await.retired_models.len(), 2);

    let entry = world.platform().await.models[0].clone();
    world.retire().await;
    world.tick().await;
    let [change] = &world.open().await[..] else {
        panic!("one change is open")
    };
    let said = format!("- `growth/notes`, retired on {}", day(31).as_str());
    let body = world.body(change);
    assert!(body.contains(&said), "{body}");
    assert!(!body.contains("growth/drafts"), "{body}");
    let platform = world.until(|p| p.models.is_empty()).await;
    let left = RetiredModel {
        team: entry.team.clone(),
        name: entry.name.clone(),
        callers: entry.callers.clone(),
        retired: day(0),
    };
    assert_eq!(platform.retired_models, [left, young]);

    let main = world.main().await;
    let file = |path: &str| String::from_utf8(main.files[path].clone()).unwrap();
    let callers = file(CALLERS);
    assert!(callers.contains("metadata.name: helpdesk"), "{callers}");
    assert!(callers.contains("metadata.name: drafts-apps"), "{callers}");
    assert!(!callers.contains("notes-apps"), "{callers}");
    let routes = file(ROUTES);
    let said = format!(
        "The model growth/answers was retired on {}",
        day(0).as_str()
    );
    assert!(routes.contains(&said), "{routes}");
    // Nothing of the model's own is left.
    let of_the_team = |path: &&String| path.contains("tenir-models-growth");
    assert_eq!(main.files.keys().find(of_the_team), None);

    // The note keeps nothing that models ran on: with no model left, Tenir
    // removes that, and makes no other change.
    for _ in 0..3 {
        world.tick().await;
    }
    let open = world.open().await.into_iter().map(|c| c.title);
    assert_eq!(
        open.collect::<Vec<_>>(),
        ["Remove prometheus v3.17.0: the prometheus step"]
    );
}

/// A change that has waited since the day before is still the same change: it
/// merges as it was judged, with the day it was made.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_waits_over_midnight_keeps_its_day() {
    let world = World::of(&record(true, Vec::new()));
    world.slow(true);
    world.retire().await;
    world.tick().await;
    let open = world.open().await;
    let [change] = open.as_slice() else {
        panic!("{open:#?}")
    };
    assert_eq!(change.title, "Take growth/answers off lab");

    // As if it had been made yesterday.
    let head = world.at(&change.head.0);
    let mut platform = head.platforms[&lab()].clone();
    platform.retired_models[0].retired = day(1);
    let packs = Index::builtin().unwrap();
    let files = platform_files(&head, &lab(), &packs, &platform).unwrap();
    world.commit(&change.change.branch, &files);
    let readme = String::from_utf8(world.main().await.files["README.md"].clone()).unwrap();
    let aside = Some(format!("{readme}\nAside.\n").into_bytes());
    world.commit("main", &Files::from([("README.md".to_owned(), aside)]));
    let head = world.open().await[0].head.clone();

    world.slow(false);
    world.keeper.host.approve(&change.change, "avery").unwrap();
    let status = world.tick().await;
    assert!(matches!(status, Status::Merged { .. }), "{status:?}");
    let merged = world.keeper.host.change(&change.change).await.unwrap();
    assert_eq!(merged.head, head, "it was not built again");
    let platform = world.platform().await;
    assert!(platform.models.is_empty());
    assert_eq!(platform.retired_models[0].retired, day(1));
}

/// The team wants the model back under its name: the note goes in the change
/// that places it.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_comes_back_takes_its_note_with_it() {
    let other = note("drafts", "pod:drafts-apps/writer", 2);
    let notes = vec![note("answers", "pod:helpdesk/web", 3), other.clone()];
    let world = World::of(&record(false, notes));
    let platform = world.until(|p| !p.models.is_empty()).await;
    assert_eq!(platform.models[0].name.as_str(), "answers");
    assert_eq!(platform.retired_models, [other]);
    assert_eq!(platform.former_callers, []);
}

/// The former callers of a platform, each with the day.
fn former(platform: &Platform) -> Vec<(String, Date)> {
    let former = platform.former_callers.iter();
    former
        .map(|f| (f.caller.to_string(), f.dropped.clone()))
        .collect()
}

/// It comes back with other callers: the one before still reaches the door for
/// the rest of the note's days, and reads there that it may not call it.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_comes_back_without_a_caller_still_tells_it() {
    let world = World::of(&record(
        false,
        vec![note("answers", "pod:drafts-apps/writer", 3)],
    ));
    let platform = world.until(|p| !p.models.is_empty()).await;
    assert!(platform.retired_models.is_empty());
    let dropped = [("pod:drafts-apps/writer".to_owned(), day(3))];
    assert_eq!(former(&platform), dropped);
    let main = world.main().await;
    let file = |path: &str| String::from_utf8(main.files[path].clone()).unwrap();
    assert!(file(CALLERS).contains("metadata.name: drafts-apps"));
    assert!(file(ROUTES).contains("system:serviceaccount:drafts-apps:writer"));
}

/// The team lets another pod in instead of the one that it had.
const OTHER_CALLER: (&str, &str) = ("pod:helpdesk/web", "pod:elsewhere/web");

/// A model that goes on serving drops a caller, in a change that its team
/// alone has to want.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_is_dropped_leaves_a_note() {
    let world = World::of(&record(true, Vec::new()));
    world.edit(&[OTHER_CALLER]).await;
    let platform = world.until(|p| !p.former_callers.is_empty()).await;
    assert_eq!(former(&platform), [("pod:helpdesk/web".to_owned(), day(0))]);
    let callers = platform.models[0].callers.iter().map(ToString::to_string);
    assert!(
        callers
            .collect::<Vec<_>>()
            .contains(&"pod:elsewhere/web".to_owned())
    );
    let main = world.main().await;
    let callers = String::from_utf8(main.files[CALLERS].clone()).unwrap();
    assert!(callers.contains("metadata.name: helpdesk"), "{callers}");
}

/// While the change of its callers waits, is refused or is closed, the status
/// says who still gets in, and what else the file asks for.
#[tokio::test(flavor = "multi_thread")]
async fn the_status_says_who_gets_in_until_the_callers_change() {
    let world = World::of(&record(true, Vec::new()));
    let served = world.platform().await.models[0].served_name.clone();
    let told = format!(
        "serves its callers on lab at `https://door.tenir-models.svc/growth/answers/v1` from a pod and at `https://workloads.tenir-models.svc/growth/answers/v1` from a task or an agent that names it under reach.models. Tenir has not looked yet at what they get, and does so by itself. Its file now lets in pod:elsewhere/web, and no longer pod:helpdesk/web, which the door still admits until the change is merged. Its file calls it `replies` by now, and calls still have to name it `{served}`: growth takes that back, or declares the model again under another name. "
    );
    world.slow(true);
    world
        .edit(&[OTHER_CALLER, ("name: answers", "name: replies")])
        .await;
    world.tick().await;
    let open = world.open().await;
    let [change] = open.as_slice() else {
        panic!("{open:#?}")
    };
    let writes = "Tenir writes its callers alone into the platform in #";
    let waits = world.says();
    assert!(waits.starts_with(&format!("{told}{writes}")), "{waits}");
    // Somebody has it let in others than the file, which the gate refuses.
    let head = world.at(&change.head.0);
    let mut platform = head.platforms[&lab()].clone();
    platform.models[0].callers.truncate(1);
    let packs = Index::builtin().unwrap();
    let files = platform_files(&head, &lab(), &packs, &platform).unwrap();
    world.commit(&change.change.branch, &files);
    world.slow(false);
    world.tick().await;
    let refused = world.says();
    assert!(refused.starts_with(&format!("{told}{writes}")), "{refused}");
    let gate = &world.open().await[0].gate;
    assert!(matches!(gate, Gate::Failed { .. }), "{gate:?}");
    world.keeper.host.close(&change.change).unwrap();
    world.tick().await;
    let closed = world.says();
    assert!(closed.starts_with(&told), "{closed}");
    assert!(
        closed.contains(
            ", which writes its callers alone into the platform, was closed without a merge."
        ),
        "{closed}"
    );
}

/// Who may call a model that serves does not wait for what else its file asks
/// for by now, in the same commit or in one before. The server of the version
/// that is next is still there from before in this cluster, so that one waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_goes_whatever_else_the_file_asks_for() {
    let promise = ("ttft: 1s", "ttft: 500ms");
    let source = (
        "9c925d64d72725edaf899c6cb9c377fd0709d9c5",
        "1111111111111111111111111111111111111111",
    );
    let name = ("name: answers", "name: replies");
    // One conversation of it is more than the load generator's memory.
    let unsendable = (
        "{ prompt: 2000, sharedPrefix: 1500, output: 300 }",
        "{ prompt: 200000, sharedPrefix: 1000, output: 10, turns: 100, gap: 1s }",
    );
    for (what, asks) in [
        (promise, "asks for another version by now"),
        (source, "asks for another version by now"),
        (name, "calls it `replies` by now"),
        (unsendable, "asks for another version by now"),
    ] {
        for at_once in [true, false] {
            let world = World::of(&record(true, Vec::new()));
            let before = world.platform().await.models[0].clone();
            if at_once {
                world.edit(&[what, OTHER_CALLER]).await;
            } else {
                world.edit(&[what]).await;
                world.tick().await;
                assert!(world.open().await.is_empty(), "{asks}");
                world.edit(&[OTHER_CALLER]).await;
            }
            let platform = world.until(|p| !p.former_callers.is_empty()).await;
            assert_eq!(former(&platform), [("pod:helpdesk/web".to_owned(), day(0))]);
            let mut after = platform.models[0].clone();
            let callers = std::mem::replace(&mut after.callers, before.callers.clone());
            assert_eq!(after, before, "nothing else of it changed");
            let callers: Vec<_> = callers.iter().map(ToString::to_string).collect();
            assert!(!callers.contains(&OTHER_CALLER.0.to_owned()), "{callers:?}");
            assert!(callers.contains(&OTHER_CALLER.1.to_owned()), "{callers:?}");
            // And it is over: the rest is said, and makes no change yet.
            world.tick().await;
            assert!(world.open().await.is_empty(), "{asks}");
            let said = world.says();
            let not_yet = format!(". Its file {asks}");
            assert!(said.contains(&not_yet), "{said}");
        }
    }
}
