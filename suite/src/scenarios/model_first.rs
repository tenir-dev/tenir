// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One model on its way, by the keeper alone: declared, accepted, fetched and
//! started, on a cluster that has nothing yet and whose charter allows
//! nothing but models. Then its file stops being accepted, and it leaves.
//!
//! 1. A person of the team declares a small open model at a pinned commit,
//!    with a caller, a class with a promise and one that is refused first.
//!    The card on the pull request says what it would be.
//! 2. They accept it. The keeper puts in place what models run on, and the
//!    model, by pull requests of its own that pass the gate.
//! 3. A Job fetches the files from Hugging Face into a volume, and no pod
//!    holds a GPU meanwhile. The keeper stops and starts again in the middle,
//!    and the same Job goes on.
//! 4. The server starts and reads ready, and only its proof is answered.
//! 5. Declarations that Tenir cannot serve, and one that finds no GPU free,
//!    each get one comment that says why and what to do next. Nothing opens on
//!    the platform for them, and the placed model's pods stay as they are.
//! 6. The model's file is taken out, and everything of it leaves. What models
//!    run on stays until ops let it go: Tenir opens a pull request that begins
//!    to take it out, and the scenario ends there.
//!
//! All the way, the scenario reads `tenir status` after each tick of the
//! keeper and holds it to what the team should read ([`Words`]).
//!
//! What stands in for something else:
//!
//! - The Git host is the suite's local one, as in the other scenarios of the
//!   keeper: its pull requests are files, and its gate is the judgement of
//!   `tenir verify`, with the packs of this run. Nobody is asked at a
//!   keyboard: the suite approves in the name of `avery`, whom the charter
//!   names as ops, whatever the gate leaves to ops, and the person of the team
//!   is `sam`, for whom it runs `tenir declare`, `accept` and `retire`.
//! - The keeper runs in the suite's own process, as the keeper's account in
//!   the cluster. It carries Tenir itself on the platform, as `tenir keeper`
//!   does, so that Argo CD applies to that account what the record gives it
//!   and nothing else does. Only the Deployment `tenir-keeper` is left out,
//!   which would be a second keeper. It stops by being dropped and starts by
//!   being made anew from the same Git host, which takes from it what the end
//!   of its pod would: everything it held in memory.
//! - llm-d's inference simulator stands in for the model server, on a GPU that
//!   does not exist. It reads no weights, so that the server can use the files
//!   is not shown; that they are the model's own is, by the fetch.
//!
//! Tenir ships with models off, and no setting of it turns them on. So the
//! scenario needs a checkout that `suite/cluster/models-on.sh` has changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, ChangeStatus, Files, GitHost};
use tenir_keeper::Status;
use tenir_keeper::for_models::{ClusterForModels, asked};
use tenir_keeper::model::on_cluster::Cluster as ModelsOnCluster;
use tenir_keeper::model::reads::ClusterReads;
use tenir_keeper::plan::Inputs;
use tenir_keeper::runs::ClusterRuns;
use tenir_keeper::state::Shared;
use tenir_packs::render::model_door::models_namespace;
use tenir_packs::render::model_fetch::{FETCH_JOB_LABEL, Fetch, fetch_guard, fetch_job};
use tenir_packs::render::{door, model_door};
use tenir_record::model::PlacedModel;
use tenir_record::{Name, Snapshot};

use super::common::{self, ArgoImages, SuiteKeeper, lab};
use super::model::argo::{self, APPLICATIONS, settled};
use super::model::heard::{Refusals, Through, is_refused};
use super::model::watch::{Load, Trace, pods, watched};
use super::model::words::{State, Words};
use super::model::{self, Callers, Served, minutes};
use super::task::{endpoints, run as command, tenir};
use crate::cluster::{Cluster, wait_until};
use crate::keeper::{tick_once, waited_for_ops};
use crate::record::{self, Record};
use crate::{images, packs as suite_packs};

const TEAM: &str = "support";
const MODEL: &str = "qwen3";
/// Open to everyone, two files of weights, 4.1 GB in all.
const SOURCE: &str = "hf://Qwen/Qwen3-1.7B:70d244cc86ccca08cf5af4e1e306ecf908b1ad5e";
/// The team's person, and ops, as the charter names them.
const PERSON: &str = "sam";
const OPS: &str = "avery";
const BOT: &str = "tenir[bot]";
const CALLER: &str = "pod:support-apps/assistant";

const CHARTER: &str = "charter/lab.yaml";

/// The class of volumes for models' files, and where its volume is on the
/// node (`suite/cluster/models-up.sh`).
const CLASS: &str = "suite-checkpoints";
const ON_THE_NODE: &str = "/var/lib/tenir-suite/checkpoints";
/// The user of Tenir's image, which fetches.
const FETCHES_AS: i64 = 10_001;

const GPU: &str = "nvidia.com/gpu";
const KEEPER: &str = "system:serviceaccount:tenir-system:tenir-keeper";

/// What the keeper reads of what models run on, and of the models, in every
/// namespace.
const READS: [&str; 14] = [
    "llminferenceservices.serving.kserve.io",
    "llminferenceserviceconfigs.serving.kserve.io",
    "inferenceservices.serving.kserve.io",
    "inferencepools.inference.networking.k8s.io",
    "inferenceobjectives.llm-d.ai",
    "certificates.cert-manager.io",
    "issuers.cert-manager.io",
    "applications.argoproj.io",
    "jobs.batch",
    "deployments.apps",
    "pods",
    "persistentvolumeclaims",
    "events",
    "nodes",
];
/// What the keeper does in the namespace of a team's models to fetch files.
const FETCHES_WITH: [(&str, &[&str]); 6] = [
    ("create", &["jobs.batch"]),
    ("get", &["jobs.batch"]),
    ("list", &["jobs.batch"]),
    ("delete", &["jobs.batch"]),
    ("list", &["pods"]),
    ("get", &["pods", "--subresource=log"]),
];

/// What the team promises its callers.
const TRAFFIC: &str = "\
chat:
  shape: { prompt: 2000, sharedPrefix: 1500, output: 300 }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
batch:
  shape: { prompt: 4000, output: 500 }
  sheddable: true
";

/// What agents alone need: none of its images is copied.
const NOT_FOR_MODELS: [&str; 4] = ["agent-substrate", "worker-pool", "ax", "door"];

/// How long the keeper waits between two looks when nothing moves.
const PAUSE: Duration = Duration::from_secs(1);

/// A declaration that Tenir cannot serve, and what its comment has to say.
struct Bad {
    name: &'static str,
    source: &'static str,
    /// Why, and what to do next.
    says: [&'static str; 3],
}

/// Each reason why the files alone say no.
const REFUSED: [Bad; 4] = [
    Bad {
        name: "too-large",
        source: "hf://Qwen/Qwen2.5-72B-Instruct",
        says: [
            "of GPU memory",
            "Choose a smaller or more compressed version of the model",
            "Tenir looks again by itself",
        ],
    },
    Bad {
        name: "no-revision",
        source: "hf://Qwen/Qwen3-1.7B:no-such-revision",
        says: [
            "has no revision",
            "use a branch, a tag or a full commit from the model's page",
            "Change the file in this pull request, and Tenir looks again.",
        ],
    },
    Bad {
        name: "no-safetensors",
        source: "hf://facebook/opt-125m",
        says: [
            "Tenir serves only weights in safetensors files",
            "convert it to one",
            "Tenir looks again by itself",
        ],
    },
    Bad {
        name: "signs-in",
        source: "hf://google/gemma-3-1b-it",
        says: [
            "is open only to accounts that were given access",
            "Tenir has no Hugging Face token",
            "ask for access",
        ],
    },
];

/// One that fits, while the team's other model holds all of its GPUs: no
/// refusal but a card, that asks ops for more.
const NO_GPU_FREE: Bad = Bad {
    name: "one-more",
    source: "hf://Qwen/Qwen3-0.6B",
    says: [
        "of support's 2, its other models leave none",
        "Needs ops:",
        "give support more in the charter",
    ],
};

/// The titles of what the keeper opens for the model itself.
fn titles() -> [String; 3] {
    [
        format!("Place {TEAM}/{MODEL} on lab"),
        format!("Start {TEAM}/{MODEL} on lab, now that its files are there"),
        format!("Take {TEAM}/{MODEL} off lab"),
    ]
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    ensure!(
        tenir_charter::models::SERVED,
        "this checkout serves no models, as Tenir ships: run suite/cluster/models-on.sh before the suite is built"
    );
    let argo = ["get", "namespace", "argocd", "--ignore-not-found", "-o"];
    ensure!(
        cluster
            .kubectl(&[&argo[..], &["name"]].concat())?
            .trim()
            .is_empty(),
        "this cluster has an Argo CD already, and model-first begins on an empty one: suite/cluster/down.sh, then suite/cluster/models-up.sh"
    );
    watched(cluster, "model-first", async |trace, load| {
        scenario(cluster, trace, load).await
    })
    .await
}

async fn scenario(cluster: &Cluster, trace: &Trace, load: &Load) -> anyhow::Result<()> {
    trace.part("the images");
    suite_packs::simulated_engine(
        &std::env::var("TENIR_SUITE_ENGINE").context("TENIR_SUITE_ENGINE is not set")?,
    )?;
    suite_packs::without_the_keeper()?;
    let packs = common::packs()?;
    let files = common::charters_at_the_cluster_registry(record_files()?)?;
    let charters = Snapshot::from_files(present(&files)).0.charters;
    let mirror = charters
        .get(&lab())
        .and_then(|c| c.registry())
        .and_then(|r| r.mirror())
        .context("the charter names no mirror")?;
    images::copy_all(&tenir_packs::mirror::release_copies(
        &packs.without(&NOT_FOR_MODELS),
        mirror,
        true,
    ))?;

    trace.part("Tenir, installed");
    trace.step("1-declared");
    trace.keep(&files);
    let made = Record::create(&files)?;
    model::again("publishing the record", || async { made.publish(cluster) }).await?;
    common::install_tenir_alone(
        cluster,
        &inputs()?.keeper_image,
        ArgoImages::Installed,
        Some(&charter_file(cluster, &files)?),
    )?;
    let mut world = World::start(cluster, trace, made).await?;

    trace.part("the model, declared");
    let change = world.declare(MODEL, SOURCE).await?;
    world.until(State::Declared, minutes(5)).await?;
    let card = world.comment(&change, minutes(5)).await?;
    trace.seen("card.md", &card);
    is_a_card(&card)?;
    trace.say("CHECKED: the card says what the model would be, who calls it, what it promises, and which class is refused first");

    trace.part("what models run on, by the keeper");
    world.accept(&change).await?;
    world.until(State::Placing, minutes(25)).await?;
    // Its own pull request is open and not merged yet, or it has just been.
    world.applied(&APPLICATIONS, minutes(10)).await?;
    let brought = model::brought_for_agents(cluster)?;
    ensure!(
        brought.is_empty(),
        "the platform for models has what only agents need: {}",
        brought.join(", ")
    );
    may(
        cluster,
        trace,
        "the keeper reads what models run on",
        || {
            let verbs = ["get", "list"].into_iter();
            verbs.flat_map(|verb| READS.map(|kind| vec![verb, kind, "--all-namespaces"]))
        },
    )?;
    world.refusals.may_read();
    trace.say("CHECKED: the keeper put in place what models run on; every application of Argo CD, that of tasks and agents too, is applied and healthy with no model there; nothing that only agents need is on the cluster");

    trace.part("the files, fetched");
    trace.step("2-fetching");
    world.until(State::Fetching, minutes(10)).await?;
    let fetch = world.one_fetch()?;
    let namespace = models_namespace(&Name::new(TEAM)?);
    may(cluster, trace, "the keeper fetches models' files", || {
        FETCHES_WITH.iter().map(|(verb, what)| {
            let within = ["--namespace", &namespace];
            [&[*verb], *what, &within[..]].concat()
        })
    })?;
    no_gpu_is_held(cluster, trace)?;
    world.starts_again().await?;
    world.tick().await?;
    ensure!(
        world.words.reached(State::Fetching) && world.one_fetch()? == fetch,
        "after its start the keeper goes on with another fetch, or says \"{}\"",
        world.words.now()
    );
    trace.say(format!(
        "CHECKED: the keeper stopped while the files were fetched, and started again: the same Job goes on, and the status says \"{}\"",
        world.words.now()
    ));
    world.guard_admits_this_fetch_alone(trace)?;
    world.until(State::FilesThere, minutes(20)).await?;
    ensure!(
        world.fetches.len() == 1,
        "the files were fetched {} times",
        world.fetches.len()
    );
    files_on_the_node(cluster, trace)?;

    trace.part("the server, to ready");
    trace.step("3-proving");
    world.until(State::BeingProven, minutes(15)).await?;
    let head = world.head()?;
    let version = world.placed()?.versions[0].id.clone();
    let served = Served::in_record(&world.bare, &packs, TEAM, MODEL, Some(&version))?;
    // The team was told that the server is ready: its pods have to be.
    if let Err(why) = model::ready(cluster, &served) {
        trace.say(format!("TOO EARLY: the team was told so, and {why}"));
        world.too_early = Some(why);
        wait_until("the model's server is ready", minutes(5), || async {
            Ok(model::ready(cluster, &served))
        })
        .await?;
    }
    settled(cluster, &head, &APPLICATIONS, minutes(5)).await?;
    let held = gpus_held(&all_pods(cluster)?);
    ensure!(held == 1, "the model holds {held} GPUs, and is to hold one");
    trace.say("CHECKED: the server is ready and holds one GPU");
    let callers = Callers::start(cluster, trace, &served)?;
    model::proven(cluster, trace, &served, &callers).await?;

    trace.part("declarations that Tenir cannot serve");
    trace.step("4-refused");
    for bad in &REFUSED {
        let line = world.answered(bad).await?;
        ensure!(
            line.starts_with("Tenir cannot serve it as #"),
            "the status of {} says \"{line}\"",
            bad.name
        );
    }
    let line = world.answered(&NO_GPU_FREE).await?;
    ensure!(
        line.starts_with("Tenir drafted it in #"),
        "the status of {} says \"{line}\"",
        NO_GPU_FREE.name
    );

    trace.part("the model, taken off");
    trace.step("5-gone");
    // The suite's own pod is no part of the model.
    cluster.kubectl(&[
        "-n",
        &served.namespace,
        "delete",
        "pod",
        &callers.beside.name,
        "--wait=true",
    ])?;
    world.retire().await?;
    world.until(State::Leaving, minutes(5)).await?;
    world.gone(minutes(10)).await?;
    everything_left(cluster, trace, &served.namespace).await?;
    let platform = common::head_record(&world.bare)?
        .platforms
        .remove(&lab())
        .context("the record has no platform.yaml")?;
    let routes = model_door::routes_version(&platform, &packs);
    model::door_holds(cluster, trace, &routes).await?;
    let address = format!("{TEAM}/{MODEL}");
    let class = &served.priorities()[0].0;
    let (named, called) = (&callers.named, served.called());
    model::refused(
        trace,
        named,
        &address,
        &called,
        class,
        404,
        "model_not_found",
    )?;
    world.applied(&APPLICATIONS, minutes(5)).await?;
    trace.say(
        "CHECKED: with no model there again, every application of Argo CD is applied and healthy",
    );
    // Until here the keeper stood still, since it goes on to take out what
    // models run on.
    world.until(State::Gone, minutes(2)).await?;

    world.judged()?;
    load.told(
        trace,
        "one model from its declaration to its end",
        Duration::ZERO,
    );
    Ok(())
}

/// The record before anything is declared: the charter of `model-served`,
/// with a class of volumes that Tenir may fetch models' files into.
fn record_files() -> anyhow::Result<Files> {
    let mut files = common::model_served_files()?;
    files.retain(|path, _| !path.starts_with("workloads/"));
    let charter = files
        .get(CHARTER)
        .and_then(|bytes| bytes.clone())
        .with_context(|| format!("the fixture has no {CHARTER}"))?;
    let charter = String::from_utf8(charter)?;
    // Its opening comment is about the other scenario.
    let rules: Vec<&str> = charter
        .lines()
        .skip_while(|line| line.starts_with('#'))
        .collect();
    let charter = format!(
        "{}\ncheckpoints:\n  storageClass: {CLASS}\n",
        rules.join("\n")
    );
    files.insert(CHARTER.to_owned(), Some(charter.into_bytes()));
    Ok(files)
}

fn present(files: &Files) -> BTreeMap<String, Vec<u8>> {
    files
        .iter()
        .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
        .collect()
}

/// What `tenir declare` and the scenario ask of a team's file.
fn declaration<'a>(name: &'a str, source: &'a str, traffic: &'a str, at: &'a str) -> Vec<&'a str> {
    vec![
        "declare",
        "--model",
        source,
        "--team",
        TEAM,
        "--name",
        name,
        "--caller",
        CALLER,
        "--traffic",
        traffic,
        "--local",
        at,
        "--as",
        PERSON,
    ]
}

/// Whether a comment is the card of the model, with what the team has to
/// know before it accepts.
fn is_a_card(card: &str) -> anyhow::Result<()> {
    let commit = SOURCE.rsplit(':').next().unwrap_or_default();
    let missing: Vec<&str> = [
        &commit[..12],
        "Called by:",
        "support-apps/assistant",
        "Keeps true:",
        "refused first when there is not",
    ]
    .into_iter()
    .filter(|words| !card.contains(words))
    .collect();
    ensure!(
        missing.is_empty(),
        "the card does not say {missing:?}:\n{card}"
    );
    ensure!(
        !card.contains("In the way"),
        "something is in the model's way:\n{card}"
    );
    Ok(())
}

/// The keeper on the record of the scenario, and what was seen of it.
struct World<'c> {
    cluster: &'c Cluster,
    trace: &'c Trace,
    reader: &'static Reader,
    writer: Writer,
    keeper: SuiteKeeper<'static, 'c>,
    bare: PathBuf,
    dir: TempDir,
    traffic: PathBuf,
    shared: Shared,
    /// Where `tenir status` asks the keeper.
    url: String,
    words: Words,
    /// The titles of the pull requests that the keeper opened.
    opened: Vec<String>,
    /// Every fetch that was ever seen, by its Job's uid.
    fetches: BTreeSet<String>,
    /// What Argo CD held against its applications on the way.
    errors: BTreeSet<String>,
    /// What the cluster refused the keeper.
    refusals: Refusals,
    /// What was not ready yet when the team was told that the server is.
    too_early: Option<String>,
}

impl<'c> World<'c> {
    async fn start(
        cluster: &'c Cluster,
        trace: &'c Trace,
        record: Record,
    ) -> anyhow::Result<World<'c>> {
        // The keeper borrows the reader for as long as the scenario runs.
        let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
        let writer = cluster.keeper_writer(Scope::tenir()).await?;
        let Record { host, dir } = record;
        let bare = host.repository().to_owned();
        let traffic = cluster.work.join("model-first").join("traffic.yaml");
        trace.write("traffic.yaml", TRAFFIC);
        let refusals = Refusals::default();
        let keeper = keeper_on(cluster, reader, &writer, host, &refusals)?;
        let shared = Shared::new("lab");
        let url = endpoints(shared.clone(), runs(reader, &writer)).await?;
        Ok(World {
            cluster,
            trace,
            reader,
            writer,
            keeper,
            bare,
            dir,
            traffic,
            shared,
            url,
            words: Words::default(),
            opened: Vec::new(),
            fetches: BTreeSet::new(),
            errors: BTreeSet::new(),
            refusals,
            too_early: None,
        })
    }

    /// The keeper stops, and starts again with nothing in its memory: neither
    /// its own, nor what it answers `tenir status` with.
    async fn starts_again(&mut self) -> anyhow::Result<()> {
        let host = LocalHost::open(self.dir.path(), BOT, record::identity(), record::gate())?;
        self.keeper = keeper_on(
            self.cluster,
            self.reader,
            &self.writer,
            host,
            &self.refusals,
        )?;
        self.shared = Shared::new("lab");
        self.url = endpoints(self.shared.clone(), runs(self.reader, &self.writer)).await?;
        self.trace.say("the keeper stopped and started again");
        Ok(())
    }

    fn local(&self) -> String {
        self.dir.path().display().to_string()
    }

    fn head(&self) -> anyhow::Result<String> {
        command(
            "git",
            &["-C", &self.bare.display().to_string(), "rev-parse", "main"],
        )
    }

    fn placed(&self) -> anyhow::Result<PlacedModel> {
        placed_in(&common::head_record(&self.bare)?)
            .with_context(|| format!("the platform does not place {TEAM}/{MODEL}"))
    }

    /// What `tenir status` says of a model, without its name and its state.
    /// Nothing while the keeper knows no such model.
    fn status(&self, name: &str) -> Option<String> {
        let workload = format!("{TEAM}/{name}");
        let said = tenir(&["status", &workload, "--keeper", &self.url]).ok()?;
        because(&said, &workload)
    }

    /// One tick of the keeper, and what the team reads after it. Fails at once
    /// when the keeper may not do something, or could not read it.
    async fn tick(&mut self) -> anyhow::Result<()> {
        let (status, pause) = tick_once(&self.keeper, self.cluster, OPS)
            .await
            .with_context(|| format!("the status said \"{}\"", self.words.now()))?;
        self.shared.record(status.clone()).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(record) = self.keeper.last_record() {
            self.shared.record_snapshot(record).await;
        }
        if let Some(line) = self.status(MODEL).and_then(|line| self.words.hear(&line)) {
            self.trace.say(format!("STATUS: {line}"));
        }
        // What the keeper is at, whatever it is, and what failed.
        let (at, failed) = match &status {
            Status::Failed { error } => (error.clone(), is_refused(error)),
            other => {
                let other = format!("{other:?}");
                let forbidden = other.to_lowercase().contains("forbidden");
                (other, forbidden)
            }
        };
        ensure!(!failed, "the keeper says: {at}");
        if let Some(refused) = self.refusals.first() {
            bail!("the cluster refuses the keeper: {refused}");
        }
        ensure!(
            !is_refused(self.words.now()),
            "the team reads: {}",
            self.words.now()
        );
        self.fetches.extend(fetches(self.cluster)?.into_keys());
        for error in argo::errors(self.cluster).unwrap_or_default() {
            if self.errors.insert(error.clone()) {
                self.trace.say(format!("ARGO CD: {error}"));
            }
        }
        let idle = matches!(status, Status::Idle { .. });
        if let Status::Opened { title, .. } = status {
            self.opened.push(title);
        }
        if pause || idle {
            tokio::time::sleep(PAUSE).await;
        }
        Ok(())
    }

    /// Ticks until the team was told of `state`.
    async fn until(&mut self, state: State, limit: Duration) -> anyhow::Result<()> {
        let began = Instant::now();
        while !self.words.reached(state) {
            self.tick().await?;
            ensure!(
                began.elapsed() < limit,
                "nobody was told of {state:?} within {} s; the status says \"{}\"",
                limit.as_secs(),
                self.words.now()
            );
        }
        Ok(())
    }

    /// Waits until Argo CD holds main as it is now, applied and healthy. The
    /// keeper stands still meanwhile, so main does not move.
    async fn applied(&self, applications: &[&str], limit: Duration) -> anyhow::Result<()> {
        settled(self.cluster, &self.head()?, applications, limit).await
    }

    /// `tenir declare` in the person's name, and the pull request it opened.
    async fn declare(&self, name: &str, source: &str) -> anyhow::Result<ChangeStatus> {
        let before = self.open().await?;
        let (traffic, local) = (self.traffic.display().to_string(), self.local());
        let said = tenir(&declaration(name, source, &traffic, &local))?;
        self.trace.say(format!("DECLARED: {}", one_line(&said)));
        self.open()
            .await?
            .into_iter()
            .find(|c| c.author == PERSON && before.iter().all(|b| b.change != c.change))
            .with_context(|| format!("tenir declare opened no pull request: {said}"))
    }

    async fn open(&self) -> anyhow::Result<Vec<ChangeStatus>> {
        Ok(self.keeper.host.all_open_changes().await?)
    }

    /// What Tenir answers on a pull request: one comment, and no second one in
    /// two more ticks.
    async fn comment(&mut self, on: &ChangeStatus, limit: Duration) -> anyhow::Result<String> {
        let began = Instant::now();
        while self.said_on(&on.change).await?.is_empty() {
            self.tick().await?;
            ensure!(
                began.elapsed() < limit,
                "Tenir does not answer \"{}\" within {} s",
                on.title,
                limit.as_secs()
            );
        }
        for _ in 0..2 {
            self.tick().await?;
        }
        let mut said = self.said_on(&on.change).await?;
        ensure!(
            said.len() == 1,
            "Tenir says {} things of \"{}\":\n{}",
            said.len(),
            on.title,
            said.join("\n----\n")
        );
        Ok(said.remove(0))
    }

    async fn said_on(&self, change: &ChangeRef) -> anyhow::Result<Vec<String>> {
        let comments = self.keeper.host.comments(change).await?;
        let of_tenir = comments.into_iter().filter(|c| c.author == BOT);
        Ok(of_tenir.map(|c| c.body).collect())
    }

    /// `tenir accept` in the person's name. What the gate leaves to ops is
    /// approved in theirs.
    async fn accept(&self, change: &ChangeStatus) -> anyhow::Result<()> {
        let workload = format!("{TEAM}/{MODEL}");
        let local = self.local();
        let accept = ["accept", &workload, "--local", &local, "--as", PERSON];
        let mut said = tenir(&accept);
        self.trace.say(format!("ACCEPTED: {}", told(&said)));
        if !self.is_accepted()? {
            self.keeper.host.approve(&change.change, OPS)?;
            said = tenir(&accept);
            self.trace
                .say(format!("ACCEPTED, once ops approved: {}", told(&said)));
        }
        said?;
        ensure!(self.is_accepted()?, "main does not hold {workload}");
        self.publish().await
    }

    /// `tenir retire` in the person's name.
    async fn retire(&self) -> anyhow::Result<()> {
        let workload = format!("{TEAM}/{MODEL}");
        let local = self.local();
        let said = tenir(&["retire", &workload, "--local", &local, "--as", PERSON])?;
        self.trace.say(format!("RETIRED: {}", one_line(&said)));
        ensure!(!self.is_accepted()?, "main still holds {workload}: {said}");
        self.publish().await
    }

    fn is_accepted(&self) -> anyhow::Result<bool> {
        let record = common::head_record(&self.bare)?;
        let path = format!("workloads/{TEAM}/{MODEL}/workload.yaml");
        Ok(record.files.contains_key(&path))
    }

    async fn publish(&self) -> anyhow::Result<()> {
        model::again("publishing the record", || async {
            record::publish(&self.bare, self.cluster)
        })
        .await
    }

    /// The uid of the one fetch that is there.
    fn one_fetch(&self) -> anyhow::Result<String> {
        let there = fetches(self.cluster)?;
        ensure!(
            there.len() == 1,
            "there are {} fetches: {:?}",
            there.len(),
            there.values()
        );
        Ok(there.into_keys().next().expect("one fetch"))
    }

    /// Asks the cluster, as the keeper, to create the fetch that is there and
    /// others like it, without creating any. Kubernetes asks its guards before
    /// it looks whether there is a Job of that name: so the fetch's own ends
    /// at the name, and each other one has to end at the guard.
    fn guard_admits_this_fetch_alone(&self, trace: &Trace) -> anyhow::Result<()> {
        let record = common::head_record(&self.bare)?;
        let model = placed_in(&record).context("the platform places no model")?;
        let platform = &record.platforms[&lab()];
        let image = door::tenir_image(platform, &common::packs()?);
        let job = fetch_job(&Fetch {
            model: &model,
            version: &model.versions[0],
            charter: &record.charters[&lab()],
            tenir_image: &image,
            signs_in: false,
        })
        .map_err(anyhow::Error::msg)?;
        let job = serde_json::to_value(&job)?;
        let create = |job: &Value| {
            let dry = ["create", "--dry-run=server", "--validate=false"];
            let as_keeper = format!("--as={KEEPER}");
            let args = [&dry[..], &[&as_keeper, "-f", "-"]].concat();
            self.cluster
                .kubectl_with(&args, Some(job.to_string().as_bytes()))
        };
        let own = told(&create(&job));
        ensure!(
            own.contains("already exists"),
            "the fetch that runs is not the one that Tenir would start again: {own}"
        );
        let guard = fetch_guard(&Name::new(TEAM)?);
        for (what, other) in others(&job) {
            let answer = create(&other);
            ensure!(
                answer.is_err() && told(&answer).contains(&guard),
                "a Job with {what} is not stopped by the guard {guard}: {}",
                told(&answer)
            );
            trace.say(format!("a Job with {what}: {}", told(&answer)));
        }
        trace.say(format!(
            "CHECKED: the guard {guard} lets the keeper start this fetch, and none of the {} others that differ from it",
            others(&job).len()
        ));
        Ok(())
    }

    /// Declares what Tenir cannot place, checks its answer and that nothing
    /// moved for it, and closes the pull request. Gives what the status said.
    async fn answered(&mut self, bad: &Bad) -> anyhow::Result<String> {
        let (head, before) = (self.head()?, of_the_model(self.cluster)?);
        let opened = self.opened.len();
        let change = self.declare(bad.name, bad.source).await?;
        let comment = self.comment(&change, minutes(4)).await?;
        self.trace.seen(&format!("{}.md", bad.name), &comment);
        let missing: Vec<&str> = bad
            .says
            .into_iter()
            .filter(|words| !comment.contains(words))
            .collect();
        ensure!(
            missing.is_empty(),
            "Tenir's answer on {} does not say {missing:?}:\n{comment}",
            bad.name
        );
        let line = self.status(bad.name).unwrap_or_default();
        self.trace.say(format!("STATUS of {}: {line}", bad.name));
        let of_tenir: Vec<String> = self
            .open()
            .await?
            .into_iter()
            .filter(|c| c.author == BOT)
            .map(|c| c.title)
            .collect();
        ensure!(
            of_tenir.is_empty() && self.opened.len() == opened && self.head()? == head,
            "the platform moved for {}: {of_tenir:?}, {:?}",
            bad.name,
            &self.opened[opened..]
        );
        let after = of_the_model(self.cluster)?;
        ensure!(
            before == after,
            "the placed model's pods changed for {}: {before:?} became {after:?}",
            bad.name
        );
        self.keeper.host.close(&change.change)?;
        self.trace.say(format!(
            "CHECKED: {} ({}) gets one comment with the reason and the next step, and nothing moves for it",
            bad.name, bad.source
        ));
        Ok(line)
    }

    /// Ticks until main places no model any more.
    async fn gone(&mut self, limit: Duration) -> anyhow::Result<()> {
        let began = Instant::now();
        while placed_in(&common::head_record(&self.bare)?).is_some() {
            self.tick().await?;
            ensure!(
                began.elapsed() < limit,
                "the platform still places the model after {} s; the status says \"{}\"",
                limit.as_secs(),
                self.words.now()
            );
        }
        Ok(())
    }

    /// What the whole way has to have been, once it is over.
    fn judged(&self) -> anyhow::Result<()> {
        for line in self.words.told() {
            self.trace.say(format!("THE TEAM READ, for {line}"));
        }
        for error in &self.errors {
            self.trace
                .say(format!("ARGO CD said on the way, and no longer: {error}"));
        }
        let mut wrong = self.words.wrong();
        for title in titles() {
            let times = self.opened.iter().filter(|t| **t == title).count();
            if times != 1 {
                wrong.push(format!("\"{title}\" was opened {times} times"));
            }
        }
        if self.fetches.len() != 1 {
            wrong.push(format!("{} fetches were started", self.fetches.len()));
        }
        if let Some(why) = &self.too_early {
            wrong.push(format!(
                "the team was told that the server is ready, and {why}"
            ));
        }
        if !wrong.is_empty() {
            bail!("{}", wrong.join("; "));
        }
        // Ops let in what the platform runs, and the team's first model with
        // its namespace and its GPUs. The rest is Tenir's alone.
        let [place, ..] = titles();
        waited_for_ops(&|title| common::a_build_step_for_ops(title) || title == place)?;
        self.trace.say(format!(
            "CHECKED: the team read each state in its own words, in order; each change was opened once and the files were fetched once. The keeper opened: {}",
            self.opened.join("; ")
        ));
        Ok(())
    }
}

/// The keeper as `tenir keeper` puts it together for models: it reads the
/// files of declared models, what models run on and the fetches, each with
/// its own account.
fn keeper_on<'c>(
    cluster: &'c Cluster,
    reader: &'static Reader,
    writer: &Writer,
    host: LocalHost,
    refusals: &Refusals,
) -> anyhow::Result<SuiteKeeper<'static, 'c>> {
    let keeper = common::keeper_on(cluster, reader, host, inputs()?)?;
    let for_models = Through {
        asks: ClusterForModels {
            reader: reader.clone(),
            asked: asked(&keeper.packs, "argocd"),
        },
        refusals: refusals.clone(),
    };
    let on_cluster = Through {
        asks: ModelsOnCluster {
            reader: reader.clone(),
            writer: writer.clone(),
        },
        refusals: refusals.clone(),
    };
    Ok(keeper
        .with_checkpoints(Arc::new(ClusterReads {
            client: reader.read_only_client(),
            namespace: "tenir-system".to_owned(),
        }))
        .with_for_models(Arc::new(for_models))
        .with_models_on(Arc::new(on_cluster)))
}

/// What `tenir keeper` starts with: it carries Tenir itself, whose rights
/// the record then holds and Argo CD applies.
fn inputs() -> anyhow::Result<Inputs> {
    Ok(Inputs {
        also: vec!["tenir".into()],
        ..common::inputs()?
    })
}

/// The record's charter as a file, for `tenir install`.
fn charter_file(cluster: &Cluster, files: &Files) -> anyhow::Result<PathBuf> {
    let charter = files.get(CHARTER).and_then(Option::as_ref);
    let at = cluster.work.join("model-first").join("charter.yaml");
    std::fs::write(&at, charter.context("the record has no charter")?)?;
    Ok(at)
}

/// Asks the cluster whether the keeper's account may do each of `asks`, as
/// `kubectl auth can-i` takes them. The scenario itself gives it no right.
fn may<'a, I: Iterator<Item = Vec<&'a str>>>(
    cluster: &Cluster,
    trace: &Trace,
    what_for: &str,
    asks: impl Fn() -> I,
) -> anyhow::Result<()> {
    let as_keeper = format!("--as={KEEPER}");
    let mut not = Vec::new();
    for ask in asks() {
        let said = cluster.kubectl(&[&["auth", "can-i"], &ask[..], &[&as_keeper]].concat());
        // For a no, kubectl fails.
        if !said.as_ref().is_ok_and(|said| said.trim() == "yes") {
            not.push(format!("{}: {}", ask.join(" "), told(&said)));
        }
    }
    ensure!(
        not.is_empty(),
        "{KEEPER} has not every right with which {what_for}: {}",
        not.join("; ")
    );
    trace.say(format!(
        "CHECKED: the cluster gives the keeper's account the {} rights with which {what_for}",
        asks().count()
    ));
    Ok(())
}

fn runs(reader: &Reader, writer: &Writer) -> ClusterRuns {
    ClusterRuns {
        reader: reader.clone(),
        writer: writer.clone(),
    }
}

fn placed_in(record: &Snapshot) -> Option<PlacedModel> {
    let models = &record.platforms.get(&lab())?.models;
    models
        .iter()
        .find(|m| m.team.as_str() == TEAM && m.name.as_str() == MODEL)
        .cloned()
}

/// The first line of `tenir status` of one workload, after its state.
fn because(said: &str, workload: &str) -> Option<String> {
    let line = said.lines().next()?;
    let (_, because) = line
        .strip_prefix(workload)?
        .strip_prefix(" is ")?
        .split_once(": ")?;
    Some(because.to_owned())
}

/// What a command said, whichever way it ended, in one line.
fn told(said: &anyhow::Result<String>) -> String {
    match said {
        Ok(said) => one_line(said),
        Err(e) => one_line(&format!("{e:#}")),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The Jobs that fetch models' files: each one's uid, and its name.
fn fetches(cluster: &Cluster) -> anyhow::Result<BTreeMap<String, String>> {
    let label = format!("{}={}", FETCH_JOB_LABEL.0, FETCH_JOB_LABEL.1);
    let list = cluster.kubectl(&["get", "jobs", "-A", "-l", &label, "-o", "json"])?;
    let list: Value = serde_json::from_str(&list)?;
    let jobs = list["items"].as_array().into_iter().flatten();
    Ok(jobs
        .filter_map(|job| {
            let word = |field: &str| Some(job["metadata"][field].as_str()?.to_owned());
            Some((word("uid")?, word("name")?))
        })
        .collect())
}

fn all_pods(cluster: &Cluster) -> anyhow::Result<Value> {
    Ok(serde_json::from_str(
        &cluster.kubectl(&["get", "pods", "-A", "-o", "json"])?,
    )?)
}

/// How many GPUs the pods that are not done ask for: as many as nobody else
/// can have.
fn gpus_held(pods: &Value) -> u64 {
    let pods = pods["items"].as_array().into_iter().flatten();
    pods.filter(|pod| {
        !["Succeeded", "Failed"].contains(&pod["status"]["phase"].as_str().unwrap_or_default())
    })
    .flat_map(|pod| {
        ["initContainers", "containers"].map(|list| {
            let of_list = pod["spec"][list].as_array().into_iter().flatten();
            of_list
                .filter_map(|c| {
                    let asked = &c["resources"]["requests"][GPU];
                    asked.as_str()?.parse::<u64>().ok()
                })
                .sum::<u64>()
        })
    })
    .sum()
}

/// While the files are fetched: the pod of the fetch runs as Tenir's user, no
/// pod asks for a GPU, and no server is there yet.
fn no_gpu_is_held(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let pods = all_pods(cluster)?;
    let held = gpus_held(&pods);
    ensure!(
        held == 0,
        "{held} GPUs are held while the files are fetched"
    );
    let label = FETCH_JOB_LABEL;
    let fetches: Vec<&Value> = pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| pod["metadata"]["labels"][label.0] == label.1)
        .collect();
    ensure!(
        !fetches.is_empty()
            && fetches
                .iter()
                .all(|p| p["spec"]["securityContext"]["runAsUser"] == FETCHES_AS),
        "the fetch does not run as {FETCHES_AS}: {fetches:?}"
    );
    let servers = cluster.kubectl(&[
        "get",
        "llminferenceservices.serving.kserve.io",
        "-A",
        "-o",
        "name",
    ])?;
    ensure!(
        servers.trim().is_empty(),
        "a server is there before its files: {servers}"
    );
    trace.say(format!(
        "CHECKED: while the files are fetched, by the user {FETCHES_AS}, no pod of the cluster asks for a GPU, and no server is there"
    ));
    Ok(())
}

/// Jobs that differ from the fetch in one thing, each of which the keeper's
/// right alone would let it start.
fn others(job: &Value) -> Vec<(&'static str, Value)> {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut other = job.clone();
        change(&mut other);
        other
    };
    let container = "/spec/template/spec/containers/0";
    let set = |at: String, value: Value| {
        with(&move |job: &mut Value| {
            let (parent, field) = at.rsplit_once('/').expect("a path");
            job.pointer_mut(parent).expect("the fetch's Job has it")[field] = value.clone();
        })
    };
    vec![
        (
            "another name",
            set("/metadata/name".into(), json!("another")),
        ),
        (
            "another image",
            set(format!("{container}/image"), json!("busybox:1.37")),
        ),
        (
            "a command of its own",
            set(format!("{container}/command"), json!(["sleep", "1"])),
        ),
        (
            "another model's files",
            with(&|job| {
                let args = job.pointer_mut(&format!("{container}/args"));
                let args = args.and_then(Value::as_array_mut).expect("arguments");
                for arg in args.iter_mut().filter(|a| **a == SOURCE) {
                    *arg = json!("hf://Qwen/Qwen3-0.6B:c1899de289a04d12100db370d81485cdf75e47ca");
                }
            }),
        ),
        (
            "a GPU",
            set(format!("{container}/resources/limits"), {
                let mut limits = job
                    .pointer(&format!("{container}/resources/limits"))
                    .cloned()
                    .unwrap_or_default();
                limits[GPU] = json!("1");
                limits
            }),
        ),
        (
            "a Secret of the team",
            set(
                format!("{container}/env"),
                json!([{ "name": "KEY", "valueFrom": { "secretKeyRef": { "name": "a-key", "key": "key" } } }]),
            ),
        ),
        (
            "another account",
            set(
                "/spec/template/spec/serviceAccountName".into(),
                json!("default"),
            ),
        ),
    ]
}

/// Once the files are there: they are in a folder of the volume, written by
/// the fetch's own user into a folder of the node that was root's, and what
/// let the fetch out is its policy as it stands on the cluster.
fn files_on_the_node(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let node = cluster.kubectl(&["get", "nodes", "-o", "jsonpath={.items[0].metadata.name}"])?;
    let seen = command(
        "docker",
        &[
            "exec",
            node.trim(),
            "find",
            ON_THE_NODE,
            "-mindepth",
            "1",
            "-printf",
            "%U:%G %m %s %P\\n",
        ],
    )?;
    trace.seen("files-on-the-node.txt", &seen);
    are_the_files(&seen)?;
    let policy = cluster.kubectl(&[
        "-n",
        &models_namespace(&Name::new(TEAM)?),
        "get",
        "networkpolicy",
        tenir_packs::render::model_fetch::FETCH_ACCOUNT,
        "-o",
        "json",
    ])?;
    let policy: Value = serde_json::from_str(&policy)?;
    trace.seen("fetch-policy.json", &policy.to_string());
    let ports: Vec<u64> = policy["spec"]["egress"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rule| rule["ports"].as_array())
        .flatten()
        .filter_map(|port| port["port"].as_u64())
        .collect();
    ensure!(
        ports == [53, 53, 443],
        "the fetch's policy lets it out at {ports:?}"
    );
    trace.say("CHECKED: under a policy that lets it out at 53 and 443 alone, the fetch followed Hugging Face to where the files are, and wrote them into the volume as its own user");
    Ok(())
}

/// Whether the list has the model's configuration and both files of weights,
/// whole and the fetch's.
fn are_the_files(seen: &str) -> anyhow::Result<()> {
    let (mut config, mut weights) = (0, Vec::new());
    for line in seen.lines() {
        let mut words = line.splitn(4, ' ');
        let (Some(owner), Some(_), Some(size), Some(path)) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            continue;
        };
        let Some((folder, file)) = path.split_once('/') else {
            continue;
        };
        if !SOURCE.contains(&format!(":{folder}")) {
            continue;
        }
        ensure!(
            owner.starts_with(&format!("{FETCHES_AS}:")),
            "{path} is {owner}'s"
        );
        if file == "config.json" {
            config += 1;
        } else if file.ends_with(".safetensors") {
            weights.push(size.parse::<u64>()?);
        }
    }
    weights.sort_unstable();
    ensure!(
        config == 1 && weights == [622_329_984, 3_441_185_608],
        "the model's files are not there as Hugging Face lists them:\n{seen}"
    );
    Ok(())
}

/// The pods of the team's models, as they are now, but for the suite's own.
fn of_the_model(cluster: &Cluster) -> anyhow::Result<BTreeMap<String, model::watch::Pod>> {
    let within = format!("{}/", models_namespace(&Name::new(TEAM)?));
    let mut there = pods(cluster)?;
    there.retain(|name, _| name.starts_with(&within));
    ensure!(!there.is_empty(), "no pod of the model is there");
    Ok(there)
}

/// Waits until nothing of the model is on the cluster, and no GPU is held.
async fn everything_left(cluster: &Cluster, trace: &Trace, namespace: &str) -> anyhow::Result<()> {
    const KINDS: &str = "llminferenceservices.serving.kserve.io,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai,persistentvolumeclaims,deployments,jobs,pods,services";
    wait_until("nothing of the model is left", minutes(10), || async {
        let left = match cluster.kubectl(&["-n", namespace, "get", KINDS, "-o", "name"]) {
            Ok(left) => one_line(&left),
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        Ok(if left.is_empty() { Ok(()) } else { Err(left) })
    })
    .await?;
    let held = gpus_held(&all_pods(cluster)?);
    ensure!(held == 0, "{held} GPUs are still held");
    trace.say(
        "CHECKED: the model's server, router, volume and Services are gone, and no GPU is held",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Snapshot {
        let files = record_files().expect("the fixture");
        let (record, errors) = Snapshot::from_files(present(&files));
        assert!(errors.is_empty(), "{errors:?}");
        record
    }

    /// Nothing is declared yet, and the charter lets Tenir fetch into the
    /// class that `suite/cluster/models-up.sh` makes.
    #[test]
    fn the_record_begins_with_a_charter_alone() {
        let record = record();
        assert!(record.workloads.is_empty() && record.platforms.is_empty());
        let charter = &record.charters[&lab()];
        let class = charter.checkpoint_class().expect("a class of volumes");
        assert_eq!(class.to_string(), CLASS);
        let up = include_str!("../../cluster/models-up.sh");
        assert!(up.contains(&format!("metadata: {{ name: {CLASS} }}")));
        assert!(up.contains(ON_THE_NODE));
    }

    #[test]
    fn a_status_is_read_from_its_first_line() {
        let said = "support/qwen3 is waiting: placed on lab: its files are being fetched\n  more";
        assert_eq!(
            because(said, "support/qwen3").as_deref(),
            Some("placed on lab: its files are being fetched")
        );
        assert_eq!(because(said, "support/qwen"), None);
    }

    #[test]
    fn a_gpu_is_held_until_its_pod_is_done() {
        let pod = |phase: &str, gpus: &str| {
            json!({
                "spec": { "containers": [
                    { "resources": { "requests": { GPU: gpus, "cpu": "1" } } },
                    { "resources": {} },
                ] },
                "status": { "phase": phase },
            })
        };
        let pods =
            json!({ "items": [pod("Pending", "1"), pod("Running", "2"), pod("Succeeded", "4")] });
        assert_eq!(gpus_held(&pods), 3);
        assert_eq!(gpus_held(&json!({ "items": [] })), 0);
    }

    #[test]
    fn the_files_are_whole_and_the_fetch_s_own() {
        let list = |owner: &str, size: u64| {
            format!(
                "{owner} 755 4096 70d244cc86cc\n{owner} 644 726 70d244cc86cc/config.json\n{owner} 644 {size} 70d244cc86cc/model-00001-of-00002.safetensors\n{owner} 644 622329984 70d244cc86cc/model-00002-of-00002.safetensors\n"
            )
        };
        are_the_files(&list("10001:10001", 3_441_185_608)).expect("the files");
        assert!(are_the_files(&list("0:0", 3_441_185_608)).is_err());
        assert!(are_the_files(&list("10001:10001", 9)).is_err());
        assert!(are_the_files("").is_err());
    }
}
