// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One model on its way, by the keeper alone: declared, accepted, fetched and
//! started, on a cluster that has nothing yet and whose charter allows
//! nothing but models. There it is proven, opened to its callers and called.
//! Then its file stops being accepted, and it leaves.
//!
//! 1. A person of the team declares a small open model at a pinned commit,
//!    with a caller, a class with a promise and one that is refused first.
//!    The card on the pull request says what it would be.
//! 2. They accept it. The keeper puts in place what models run on, and the
//!    model, by pull requests of its own that pass the gate.
//! 3. A Job fetches the files from Hugging Face into a volume, and until they
//!    are there no pod holds a GPU. The keeper stops and starts again in the
//!    middle, and the same Job goes on. The keeper has the rights that this
//!    asks for and none of those next to them, and its fetches reach nothing
//!    but names and port 443.
//! 4. The server starts and reads ready. The keeper proves it: one Job after
//!    another sends the calls of each class alone, and then those of all. Until
//!    that is over only the proof is answered. The keeper stops and starts again
//!    in the middle of a Job: the same one goes on, and each runs once.
//! 5. One change opens the model, with what the proof measured and what it
//!    cost in the changelog. No person approves it, though ops had to approve
//!    the change that placed the model. The caller that the file names is
//!    answered at the address that the status gives, and one that it does not
//!    name is refused there.
//! 6. The model is kept by what its callers get. Until one calls, the
//!    status says that nobody has since it opened. Then the caller that the file
//!    names asks for more streamed answers than a judgment needs, at a load far
//!    under the one that the proof found, and the status counts them as the
//!    caller does, with none of the proof's, and says kept. The keeper stops and starts again: it does not
//!    say kept before it has looked, and says it again after a look or two.
//! 7. Declarations that Tenir cannot serve, and one that finds no GPU free,
//!    each get one comment that says why and what to do next. Nothing opens on
//!    the platform for them, the model's pods stay as they are, its caller is
//!    still answered, and it is still kept.
//! 8. Prometheus goes away. The model answers all the time, and the status says
//!    since when Tenir cannot see and that ops look at it, and nothing against
//!    the model: it stays kept, since the last verdict stands for an hour.
//!    Prometheus comes back, and the calls of the time between are counted too.
//! 9. The model's file is taken out. Before that `tenir retire` says, with the
//!    keeper's count, how many calls the model answered and when the last one
//!    was, which is what its caller had, and none of the proof's is among them;
//!    and what goes and which GPUs come back, as the cluster has them. Then
//!    everything of the model leaves, with the namespace of the team's models.
//!    The volume keeps its files, since its
//!    class says so, and what models run on is still there: Tenir opens a pull
//!    request that begins to take it out, with Prometheus, and the scenario
//!    ends there. Nobody approves it. The model's caller reads at the door
//!    that it was retired, when, and which team to ask.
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
//!   the cluster. That account has the rights that `tenir install` prints,
//!   which the suite applies, and then those of the record, which Argo CD
//!   applies: the keeper carries Tenir itself on the platform, as `tenir
//!   keeper` does. The scenario gives it no other. Only the Deployment
//!   `tenir-keeper` is left out, which would be a second keeper. It stops by
//!   being dropped and starts by being made anew from the same Git host, which
//!   takes from it what the end of its pod would: everything it held in memory.
//! - llm-d's inference simulator stands in for the model server, on a GPU that
//!   does not exist. It reads no weights, so that the server can use the files
//!   is not shown; that they are the model's own is, by the fetch.
//! - So the numbers of the proof say nothing of the model or of a GPU. The
//!   simulator waits 200 ms, then gives a token each 20 ms, to eight requests
//!   at once, whatever the prompt is ([`TRAFFIC`]). What they show is that the
//!   calls went through the door to the server and back, that the load rose
//!   until it was more than eight at once can take, and that what was measured
//!   is what the record has. The node's four processors do everything else at
//!   the same time, and the load generator's delays are on top.
//! - The keeper's own way to Prometheus is not shown: from outside the cluster
//!   it asks through a port-forward ([`FromOutside`]). The questions and what
//!   it makes of the answers are its own.
//!
//! What is not shown: a promise that is not kept. Tenir asks the team about it
//! after two full hours of the clock with calls enough, and nothing here can
//! shorten them. `crates/tenir-keeper/tests/prove_model.rs` tests it, with a
//! Prometheus of its own (`a_promise_that_is_not_kept_is_asked_about_once`,
//! `a_server_that_is_away_is_no_promise_that_was_missed`), and so do the tests of
//! `crates/tenir-keeper/src/model/live/`, which judge days of calls. Nor is it
//! shown that a model is unmet once Tenir could not see for a whole hour.
//!
//! Tenir ships with models off, and no setting of it turns them on. So the
//! scenario needs a checkout that `suite/cluster/models-on.sh` has changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, ChangeStatus, Files, GitHost};
use tenir_keeper::Status;
use tenir_keeper::for_models::{ClusterForModels, asked};
use tenir_keeper::model::live::ENOUGH;
use tenir_keeper::model::on_cluster::Cluster as ModelsOnCluster;
use tenir_keeper::model::reads::ClusterReads;
use tenir_keeper::plan::Inputs;
use tenir_keeper::runs::ClusterRuns;
use tenir_keeper::state::Shared;
use tenir_packs::render::model_door::models_namespace;
use tenir_packs::render::model_fetch::{FETCH_JOB_LABEL, Fetch, fetch_guard, fetch_job};
use tenir_packs::render::model_proof::proof_guard;
use tenir_packs::render::{door, model_door};
use tenir_record::model::{PlacedModel, RetiredModel};
use tenir_record::values::WorkloadRef;
use tenir_record::{Id, Name, Snapshot};

use super::common::{self, ArgoImages, SuiteKeeper, lab};
use super::model::argo::{self, APPLICATIONS, settled};
use super::model::caller::Caller;
use super::model::card::{Card, Got, in_time};
use super::model::heard::{IN_A_ROW, Refusals, Through, is_forbidden};
use super::model::leaving::{self, Had, Holds};
use super::model::prometheus::{self, FromOutside};
use super::model::watch::{Load, Trace, pods, watched};
use super::model::words::{
    State, Told, Words, as_told, asks_again, fails, is_of, part_of_the_proof, passes,
};
use super::model::{self, Callers, Served, minutes, proof};
use super::task::{endpoints, run as command, tenir};
use crate::cluster::{Cluster, wait_until};
use crate::keeper::{tick_once, waited_for_ops};
use crate::record::{self, IN_CLUSTER_URL, Record};
use crate::{images, packs as suite_packs};

// The scenario beside it that begins with a model that serves. Not a doc
// comment: the links in the module's own would then be looked up here.
#[path = "model_refused.rs"]
pub(super) mod refused;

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
/// namespace. It may read `inferenceservices` too, which Tenir's KServe does
/// not bring: of a kind that the cluster does not have, `kubectl auth can-i`
/// asks for another right, and says no.
const READS: [&str; 13] = [
    "llminferenceservices.serving.kserve.io",
    "llminferenceserviceconfigs.serving.kserve.io",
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

/// What stands next to those rights, and the keeper must not have: a Job
/// anywhere else, the Secrets of the team, and the pods of its models. The
/// second word is a namespace, that of the team's models when it is empty.
const NEVER: [(&str, &str, &str); 8] = [
    ("create", "default", "jobs.batch"),
    ("create", "kserve", "jobs.batch"),
    ("delete", "default", "jobs.batch"),
    ("get", "", "secrets"),
    ("list", "", "secrets"),
    ("create", "", "secrets"),
    ("delete", "", "pods"),
    ("create", "", "pods"),
];

/// What the team promises its callers.
///
/// The load of a proof and its length come from the promise: a stage takes the
/// time of a hundred answers that only just keep it, one after another, and
/// each next one doubles the load for a minute at least. So answers are short
/// here. One that keeps this promise takes 1.95 s at most, and a stage at the
/// lowest load 195 s. With answers of 300 and 500 tokens the proof would take
/// more than two hours.
///
/// The simulator gives such an answer in 0.58 s, and eight at once: it keeps
/// the promise with room up to about 14 requests a second, and the sixth stage
/// sends 16. Its own count of a prompt is not the tokenizer's, and was a third
/// more at most in thousands of prompts that were made as the proof makes them.
/// So the longest call here is a little over 1,024 tokens, for which Tenir
/// gives the server 2,048.
const TRAFFIC: &str = "\
chat:
  shape: { prompt: 500, sharedPrefix: 300, output: 20 }
  slo: { ttft: 1s, tpot: 50ms, goodput: 95% }
batch:
  shape: { prompt: 1100, output: 20 }
  sheddable: true
";

/// What [`TRAFFIC`] promises to its one class with a promise: the first token
/// and each next one within so many seconds, for so many percent of its calls.
const PROMISED: &str = "chat";
const FIRST: f64 = 1.0;
const EACH: f64 = 0.05;
const GOODPUT: f64 = 95.0;

/// What the caller asks for so that Tenir can judge: so many answers in one
/// run of its pod's shell, and so many runs, with a tick of the keeper between
/// them. It asks for one after the other, about one a second, and that is a
/// tenth of what the proof finds that the server can take.
const AT_A_TIME: usize = 20;
const TIMES: usize = 6;

/// How often the keeper looks at what callers get, how often when it could not
/// see, and what one look may take with the ticks around it.
const LOOKS_EACH: u64 = 5;
const LOOKS_AGAIN: Duration = Duration::from_secs(60);
const A_LOOK: Duration = Duration::from_secs(45);

/// How long after the end of the proof Tenir begins to count the calls of a
/// model, so that none of the proof's is among them, and a little more.
const COUNTS_AFTER: Duration = Duration::from_secs(65);

/// The longest that the whole proof may take here: three times what its Jobs
/// are reckoned to take.
const PROOF_WITHIN: u64 = 70;

/// What agents alone need: none of its images is copied.
const NOT_FOR_MODELS: [&str; 4] = ["agent-substrate", "worker-pool", "ax", "door"];

/// The components of the platform that only models need.
const FOR_MODELS: [&str; 4] = ["cert-manager", "kserve", "model-door", "prometheus"];

/// How long the keeper waits between two looks when nothing moves.
const PAUSE: Duration = Duration::from_secs(1);
/// And while a Job of the proof runs: each look takes some of the processors
/// that the server and the load generator need.
const PAUSE_WHILE_PROVEN: Duration = Duration::from_secs(5);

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
        source: "hf://Qwen/Qwen2.5-72B-Instruct:495f39366efef23836d0cfae4fbe635880d2be31",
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
        source: "hf://facebook/opt-125m:27dcfa74d334bc871f3234de431e71c6eeba5dd6",
        says: [
            "Tenir serves only weights in safetensors files",
            "convert it to one",
            "Tenir looks again by itself",
        ],
    },
    Bad {
        name: "signs-in",
        source: "hf://google/gemma-3-1b-it:dcc83ea841ab6100d6b47a070329e1ba4cf78752",
        says: [
            "is open only to accounts that were given access",
            "Tenir has no Hugging Face token",
            "ask for access",
        ],
    },
];

/// Another open model, which nobody places.
const ANOTHER: &str = "hf://Qwen/Qwen3-0.6B:c1899de289a04d12100db370d81485cdf75e47ca";

/// One that fits, while the team's other model holds all of its GPUs: no
/// refusal but a card, that asks ops for more.
const NO_GPU_FREE: Bad = Bad {
    name: "one-more",
    source: ANOTHER,
    says: [
        "of support's 2, its other models leave none",
        "Needs ops:",
        "give support more in the charter",
    ],
};

/// The titles of what the keeper opens for the model itself.
fn titles() -> [String; 4] {
    [
        format!("Place {TEAM}/{MODEL} on lab"),
        format!("Start {TEAM}/{MODEL} on lab, now that its files are there"),
        format!("Open {TEAM}/{MODEL} on lab to its callers"),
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
    may_not(cluster, trace, &namespace)?;
    world.starts_again().await?;
    let line = world.says_after_its_start(State::Fetching).await?;
    ensure!(
        world.one_fetch()? == fetch,
        "after its start the keeper goes on with another fetch"
    );
    trace.say(format!(
        "CHECKED: the keeper stopped while the files were fetched, and started again: the same Job goes on, and the new keeper says \"{line}\""
    ));
    world.guard_admits_this_fetch_alone(trace)?;
    world.until(State::FilesThere, minutes(20)).await?;
    trace.say(format!(
        "CHECKED: no pod of the cluster asked for a GPU in any of the {} looks, one after each tick of the keeper, until the files were there",
        world.looks
    ));
    world.fetched_once()?;
    files_on_the_node(cluster, trace)?;
    fetches_reach_the_hub_alone(cluster, trace, &namespace).await?;

    trace.part("the server, to ready");
    trace.step("3-proving");
    // The sentence that is read of it says that the first Job is made.
    world.until(State::BeingProven, minutes(15)).await?;
    let head = world.head()?;
    let placed = world.placed()?;
    let version = &placed.versions[0];
    let on_trial = Served::in_record(&world.bare, &packs, TEAM, MODEL, Some(&version.id))?;
    // The team was told that the server is ready: its pods have to be.
    if let Err(why) = model::ready(cluster, &on_trial) {
        trace.say(format!("TOO EARLY: the team was told so, and {why}"));
        world.too_early = Some(why);
        wait_until("the model's server is ready", minutes(5), || async {
            Ok(model::ready(cluster, &on_trial))
        })
        .await?;
    }
    settled(cluster, &head, &APPLICATIONS, minutes(5)).await?;
    let held = gpus_held(&all_pods(cluster)?);
    ensure!(held == 1, "the model holds {held} GPUs, and is to hold one");
    trace.say("CHECKED: the server is ready and holds one GPU");

    trace.part("the proof, by the keeper");
    let callers = Callers::start(cluster, trace, &on_trial)?;
    let parts = proof::parts(&placed, version);
    let opened = world.opened.len();
    let runs = world.runs(&parts[0])?;
    proof::sends(cluster, &on_trial.namespace, &parts[0], minutes(10)).await?;
    model::proven(cluster, trace, &on_trial, &callers).await?;
    world.starts_again().await?;
    let line = world.says_after_its_start(State::BeingProven).await?;
    ensure!(
        world.runs(&parts[0])? == runs,
        "after its start the keeper goes on with another Job than {runs}"
    );
    trace.say(format!(
        "CHECKED: the keeper stopped while {} ran, and started again: the same Job goes on, and the new keeper says \"{line}\"",
        parts[0]
    ));
    // It says nothing of its callers before it has looked, and then it says
    // that the model is kept: its proof stands as long as they are few.
    world.until(State::Kept, minutes(PROOF_WITHIN)).await?;
    world.proofs.keep(cluster, trace, &on_trial.namespace);
    world.proven_in(&placed, &parts)?;
    let [_, _, open, _] = titles();
    ensure!(
        world.opened[opened..] == [open.clone()],
        "from the start of the proof until the model serves, the keeper opened {:?}, and is to open \"{open}\" alone",
        &world.opened[opened..]
    );
    let entry = world.entry_of_the_proof(&placed, &version.id)?;
    trace.say(format!(
        "CHECKED: one change, \"{open}\", let the callers in, with the entry {entry} in the changelog: it has what was measured of each class alone and beside the other, what the server said of itself, and what that cost"
    ));

    trace.part("the model, open to its callers");
    trace.step("4-serving");
    let serving = Served::in_record(&world.bare, &packs, TEAM, MODEL, None)?;
    let told = address_in(world.words.now()).unwrap_or_default();
    let called = format!("https://{}/{}/v1", model_door::HOST, serving.address);
    ensure!(
        told == called,
        "the team reads that the model is at {told:?}, and it is at {called}"
    );
    world.applied(&APPLICATIONS, minutes(5)).await?;
    world.calls_count(&entry).await?;
    model::serves(cluster, trace, &serving, &callers).await?;
    trace.say(format!(
        "CHECKED: at {told}, as the status gives it, {CALLER} is answered, and an account that the file does not name is refused"
    ));

    trace.part("the model, kept by what its callers get");
    trace.step("5-kept");
    let asks = Asks {
        caller: &callers.named,
        address: &serving.address,
        called: serving.called(),
    };
    world.kept_by_its_callers(&asks).await?;
    world.kept_after_a_start(&asks).await?;

    trace.part("declarations that Tenir cannot serve");
    trace.step("6-refused");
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
    let class = &serving.priorities()[0].0;
    let answer = callers
        .named
        .streams(&serving.address, &serving.called(), class)
        .await?;
    world.tick().await?;
    let card = world.card()?;
    ensure!(
        card.is_kept(),
        "after the declarations that Tenir cannot serve, the status says {}",
        card.told()
    );
    trace.say(format!(
        "CHECKED: the model still answers its caller after them, and is still kept: {}",
        answer.said
    ));

    trace.part("Prometheus, away and back");
    trace.step("7-unseen");
    let last = world.without_prometheus(&asks).await;
    // The node takes pods again, whatever came of it.
    let back = prometheus::give_back(cluster);
    let last = last?;
    back?;
    world.sees_again(&asks, &serving, &last).await?;

    trace.part("the model, taken off");
    trace.step("8-gone");
    // The suite's own pod is no part of the model.
    cluster.kubectl(&[
        "-n",
        &serving.namespace,
        "delete",
        "pod",
        &callers.beside.name,
        "--wait=true",
    ])?;
    let had = [&callers.named, &callers.stranger, &callers.beside];
    let had = Had::of(&callers.named, &serving.address, &had)?;
    world.retire(&had, &called, &serving.namespace).await?;
    world.until(State::Leaving, minutes(5)).await?;
    world.gone(minutes(10)).await?;
    everything_left(cluster, trace, &serving.namespace).await?;
    let platform = common::head_record(&world.bare)?
        .platforms
        .remove(&lab())
        .context("the record has no platform.yaml")?;
    let routes = model_door::routes_version(&platform, &packs);
    model::door_holds(cluster, trace, &routes).await?;
    let [note] = platform.retired_models.as_slice() else {
        bail!("the record notes {:?} as retired", platform.retired_models);
    };
    former_caller(trace, &callers.named, &on_trial, note)?;
    world.applied(&APPLICATIONS, minutes(5)).await?;
    trace.say(
        "CHECKED: with no model there again, every application of Argo CD is applied and healthy",
    );
    // Until here the keeper stood still, since it goes on to take out what
    // models run on.
    world.until(State::Gone, minutes(2)).await?;
    world.takes_the_platform_out(&packs, minutes(2)).await?;

    world.judged()?;
    load.told(
        trace,
        "one model from its declaration to its end",
        Duration::ZERO,
    );
    Ok(())
}

/// What the model's caller reads once the model is gone, at its address and at
/// that of its version, which is `served`'s: that it was retired, when, and
/// whom to ask. `note` is what the record keeps of the model for that.
fn former_caller(
    trace: &Trace,
    caller: &Caller<'_>,
    served: &Served,
    note: &RetiredModel,
) -> anyhow::Result<()> {
    let class = &served.priorities()[0].0;
    let of_the_model = format!("{TEAM}/{MODEL}");
    let words = format!(
        "The model {of_the_model} was retired on {}: ask the team {TEAM} which model takes its place.",
        note.retired.as_str()
    );
    for address in [&of_the_model, &served.address] {
        let answer = caller.ask(address, &served.called(), class)?;
        let who = format!("{}/{} at {address}", caller.namespace, caller.name);
        ensure!(
            answer.status == 404
                && answer.refusal() == "model_retired"
                && answer.body().contains(&words),
            "the model is gone, and {who} got: {}",
            answer.told()
        );
        trace.say(format!("CHECKED: {who} reads at once: {words}"));
    }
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

/// Who asks the model that serves, and where.
struct Asks<'a> {
    caller: &'a Caller<'a>,
    address: &'a str,
    called: String,
}

impl Asks<'_> {
    /// So many answers of the class with a promise, one after the other.
    fn times(&self, times: usize) -> anyhow::Result<()> {
        self.caller
            .keeps_asking(self.address, &self.called, PROMISED, times)
    }

    /// How many answers of that class the caller has had.
    fn had(&self) -> usize {
        self.caller.times(PROMISED).len()
    }
}

/// What a team reads until somebody calls the model.
const NOBODY_CALLED: &str = "Nobody has called it since it opened; its proof stands";

/// Whether a sentence says that a class has too few calls to be judged.
fn says_too_few(line: &str) -> bool {
    [NOBODY_CALLED, " had no calls", "too few to tell"]
        .iter()
        .any(|words| line.contains(words))
}

/// What is wrong with what the status says while Prometheus is away, which has
/// to tell since when, what does not answer and whose turn it is, and nothing
/// against the model. `last` is the end of the last hour that Tenir saw: it
/// takes that answer in a moment later, which is what it says.
fn wrong_while_blind(line: &str, last: &str) -> Vec<String> {
    let since = line.split_once(" what they get since ");
    let since = since.and_then(|(_, after)| minute_of(after));
    let is_then = since.zip(minute_of(last)).is_some_and(|(since, last)| {
        // The day has 1,440 minutes, and may end in between.
        (since + 1_440 - last) % 1_440 <= 2
    });
    let since = (!is_then).then(|| format!("it does not say since when, which is {last}"));
    let missing = ["Prometheus", "ops look at"]
        .into_iter()
        .filter(|words| !line.to_lowercase().contains(&words.to_lowercase()))
        .map(|words| format!("it does not say \"{words}\""));
    let against = [
        (line.contains("missed"), "that a promise was missed"),
        (says_too_few(line), "that there are too few calls"),
        (line.contains("unmet"), "that the model is unmet"),
    ];
    let against = against.into_iter().filter(|(is, _)| *is);
    let against = against.map(|(_, what)| format!("it says {what}"));
    since.into_iter().chain(missing).chain(against).collect()
}

/// The minute of the day that `text` begins with, as `08:11 UTC` does.
fn minute_of(text: &str) -> Option<u32> {
    let (hour, minute) = text.get(..5)?.split_once(':')?;
    Some(hour.parse::<u32>().ok()? * 60 + minute.parse::<u32>().ok()?)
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
    /// Every Job of the proof that was ever seen.
    proofs: proof::Jobs,
    /// What Argo CD held against its applications on the way.
    errors: BTreeSet<String>,
    /// What the cluster refused the keeper.
    refusals: Refusals,
    /// What was not ready yet when the team was told that the server is.
    too_early: Option<String>,
    /// How many ticks in a row failed.
    failed: u32,
    /// How often no pod held a GPU, before the files were there.
    looks: u32,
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
        let shared = shared_with(&keeper);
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
            proofs: proof::Jobs::default(),
            errors: BTreeSet::new(),
            refusals,
            too_early: None,
            failed: 0,
            looks: 0,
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
        self.shared = shared_with(&self.keeper);
        self.url = endpoints(self.shared.clone(), runs(self.reader, &self.writer)).await?;
        self.trace.say("the keeper stopped and started again");
        Ok(())
    }

    /// What the team reads of the keeper that just started: the sentence of
    /// `state`, asked of it alone. Before that it may say only what else may
    /// be read of the state.
    async fn says_after_its_start(&mut self, state: State) -> anyhow::Result<String> {
        for _ in 0..10 {
            self.tick().await?;
            let Some(line) = self.status(MODEL) else {
                continue;
            };
            if is_of(state, false, &line) {
                return Ok(line);
            }
            ensure!(
                is_of(state, true, &line) || passes(&line),
                "after its start, while the model is at {state:?}, the keeper says \"{line}\""
            );
        }
        bail!("in ten ticks after its start the keeper did not say that the model is at {state:?}")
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
        Some(self.state_and_line(name)?.1)
    }

    fn state_and_line(&self, name: &str) -> Option<(String, String)> {
        let workload = format!("{TEAM}/{name}");
        let said = tenir(&["status", &workload, "--keeper", &self.url]).ok()?;
        state_and_because(&said, &workload)
    }

    /// The same of the model, with the numbers in its card.
    fn card(&self) -> anyhow::Result<Card> {
        let workload = format!("{TEAM}/{MODEL}");
        Card::of(&tenir(&[
            "status", &workload, "--json", "--keeper", &self.url,
        ])?)
    }

    /// Ticks until `is` finds in the card what it looks for, and gives that.
    async fn until_the_card<T>(
        &mut self,
        what: &str,
        limit: Duration,
        mut is: impl FnMut(&Card) -> anyhow::Result<Option<T>>,
    ) -> anyhow::Result<(Card, T)> {
        let began = Instant::now();
        loop {
            self.tick().await?;
            let card = self.card()?;
            if let Some(found) = is(&card)? {
                return Ok((card, found));
            }
            ensure!(
                began.elapsed() < limit,
                "{what}: not within {} s. The status says {}",
                limit.as_secs(),
                card.told()
            );
        }
    }

    /// Ticks until the model is kept and its card counts every answer that the
    /// caller has had, and holds the card against them. With `fresh`, the keeper
    /// just started, and may not say kept without the numbers of a look. Else the
    /// model is kept already, and has to stay so all the time.
    async fn kept_with_all_calls(
        &mut self,
        asks: &Asks<'_>,
        what: &str,
        fresh: bool,
        limit: Duration,
    ) -> anyhow::Result<(Card, Got)> {
        let had = asks.caller.times(PROMISED);
        let (card, got) = self
            .until_the_card(what, limit, |card| {
                let got = card.got(PROMISED)?;
                if fresh {
                    ensure!(
                        !card.is_kept() || got.is_some(),
                        "the model is said to be kept, without a number of what {PROMISED} got: {}",
                        card.told()
                    );
                } else {
                    ensure!(card.is_kept(), "the model was kept, and is {}", card.told());
                }
                Ok(got.filter(|got| card.is_kept() && got.counts(had.len())))
            })
            .await?;
        got.is_what(&had, FIRST, EACH)
            .with_context(|| card.told())?;
        ensure!(
            !says_too_few(&card.because),
            "with {} answers the status still says that they are too few: {}",
            had.len(),
            card.told()
        );
        Ok((card, got))
    }

    /// Waits until the calls of the model's callers count, which is a while after
    /// the proof that `entry` tells of. Until then nobody but the proof has called.
    async fn calls_count(&self, entry: &str) -> anyhow::Result<()> {
        let record = common::head_record(&self.bare)?;
        let id = (lab(), entry.parse::<Id>().map_err(anyhow::Error::msg)?);
        let proof = record
            .changelog
            .get(&id)
            .context("the entry of the proof")?;
        let ended = proof.steps.iter().filter_map(|step| step.finished_at);
        let ended = ended.max_by_key(|at| at.as_jiff());
        let ended = ended.context("no step of the proof says when it was over")?;
        let since = jiff::Timestamp::now().duration_since(ended.as_jiff());
        // One that lies ahead is of a clock that is not this one's.
        let since = Duration::try_from(since).unwrap_or_default();
        tokio::time::sleep(COUNTS_AFTER.saturating_sub(since)).await;
        Ok(())
    }

    /// The caller asks for more than Tenir needs to judge, and the status goes
    /// from no calls to what the caller had.
    async fn kept_by_its_callers(&mut self, asks: &Asks<'_>) -> anyhow::Result<()> {
        // As Tenir saw it before anybody called.
        let card = self.card()?;
        let few = card.got(PROMISED)?;
        ensure!(
            card.is_kept()
                && few.as_ref().is_some_and(|got| got.calls == (0, 0))
                && card.because.ends_with(NOBODY_CALLED),
            "before its caller called, the status is to say \"{NOBODY_CALLED}\", with none of the proof's calls among its numbers, and it says {}",
            card.told()
        );
        self.trace
            .say(format!("NOBODY CALLED YET: {}", card.told()));

        let began = Instant::now();
        for _ in 0..TIMES {
            asks.times(AT_A_TIME)?;
            self.tick().await?;
        }
        let took = began.elapsed().as_secs();
        let had = asks.caller.times(PROMISED);
        ensure!(
            had.len() as u64 >= ENOUGH,
            "the caller had {} answers, and Tenir judges by {ENOUGH}",
            had.len()
        );
        let good = in_time(&had, FIRST, EACH);
        ensure!(
            good >= GOODPUT,
            "by the caller's own clock {good:.1}% of its {} answers were in time, and {GOODPUT}% are promised: this machine was too busy to show a kept promise",
            had.len()
        );
        // It may have looked while the last calls were made, and looks again
        // after its time.
        let limit = minutes(LOOKS_EACH) + A_LOOK * 2;
        let (card, _) = self
            .kept_with_all_calls(
                asks,
                "the model is kept by its caller's calls",
                false,
                limit,
            )
            .await?;
        let row = |class: &str| card.row(class).unwrap_or("nothing").to_owned();
        self.trace.say(format!(
            "CHECKED: the caller had {} answers of {PROMISED}, the {} last ones in {took} s, {good:.1}% in time by its own clock, and the model is kept: {}",
            had.len(),
            AT_A_TIME * TIMES,
            row(PROMISED)
        ));
        // The class without a promise is counted too.
        let others = asks.caller.times("batch");
        let batch = card.got("batch")?;
        let batch = batch.with_context(|| format!("no row of batch: {}", card.told()))?;
        batch
            .is_what(&others, FIRST, EACH)
            .with_context(|| card.told())?;
        self.trace.say(format!("AND of batch: {}", row("batch")));
        Ok(())
    }

    /// A keeper that starts again knows nothing of what callers got. It says
    /// kept only once it has looked, and that takes it two looks at most.
    async fn kept_after_a_start(&mut self, asks: &Asks<'_>) -> anyhow::Result<()> {
        self.starts_again().await?;
        self.tick().await?;
        let card = self.card()?;
        ensure!(
            !card.is_kept() && card.row(PROMISED).is_none(),
            "right after its start, before it has looked, the keeper says {}",
            card.told()
        );
        let before = card.because;
        let began = Instant::now();
        let limit = LOOKS_AGAIN + A_LOOK * 2;
        self.kept_with_all_calls(asks, "the model is kept again after a start", true, limit)
            .await?;
        self.trace.say(format!(
            "CHECKED: the keeper stopped and started again. It said first \"{before}\", and {} s later that the model is kept, with the same calls",
            began.elapsed().as_secs()
        ));
        Ok(())
    }

    /// Takes Prometheus away until the status says so, while the caller is
    /// answered. Gives the end of the last hour that Tenir saw.
    async fn without_prometheus(&mut self, asks: &Asks<'_>) -> anyhow::Result<String> {
        const ASKS_EACH: Duration = Duration::from_secs(15);
        let card = self.card()?;
        let got = card.got(PROMISED)?;
        let mut last = got.with_context(|| card.told())?.until;
        prometheus::take_away(self.cluster)?;
        self.trace.say("Prometheus is taken away");
        let (began, had) = (Instant::now(), asks.had());
        let mut asked = None;
        let limit = minutes(LOOKS_EACH) + A_LOOK * 2;
        let (card, ()) = self
            .until_the_card("Tenir says that it cannot see", limit, |card| {
                if asked.is_none_or(|at: Instant| at.elapsed() >= ASKS_EACH) {
                    asks.times(2)
                        .context("while Prometheus is away, the model does not answer")?;
                    asked = Some(Instant::now());
                }
                ensure!(
                    card.is_kept(),
                    "Prometheus is away for a few minutes, the last verdict stands for an hour, and the model is {}",
                    card.told()
                );
                Ok(match card.got(PROMISED)? {
                    // What was asked before Prometheus went may still come in.
                    Some(got) => {
                        last = got.until;
                        None
                    }
                    None => Some(()),
                })
            })
            .await?;
        let wrong = wrong_while_blind(&card.because, &last);
        ensure!(
            wrong.is_empty(),
            "while Prometheus is away: {}. The status says {}",
            wrong.join("; "),
            card.told()
        );
        self.trace.say(format!(
            "CHECKED: {} s after Prometheus went away the status says since when Tenir cannot see and that ops look at it, and the model answered {} calls meanwhile and stayed kept: {}",
            began.elapsed().as_secs(),
            asks.had() - had,
            card.because
        ));
        Ok(last)
    }

    /// Prometheus is back: it reads everything again, and the model is kept,
    /// with every call that was answered while Tenir could not see.
    async fn sees_again(
        &mut self,
        asks: &Asks<'_>,
        serving: &Served,
        last: &str,
    ) -> anyhow::Result<()> {
        let began = Instant::now();
        model::read_by_prometheus(self.cluster, self.trace, serving).await?;
        let limit = LOOKS_AGAIN * 2 + A_LOOK * 2;
        let (card, got) = self
            .kept_with_all_calls(
                asks,
                "the model is kept once Prometheus is back",
                false,
                limit,
            )
            .await?;
        ensure!(
            got.until != last,
            "the status still has the hour until {last}: {}",
            card.told()
        );
        self.trace.say(format!(
            "CHECKED: {} s after Prometheus was given back Tenir sees again, the model was kept all the time, and its card has the calls of the time between: {}",
            began.elapsed().as_secs(),
            card.row(PROMISED).unwrap_or_default()
        ));
        Ok(())
    }

    /// One tick of the keeper, and what the team reads after it. Fails at once
    /// when the keeper may not do something, and when anything else goes
    /// wrong for it [`IN_A_ROW`] times in a row.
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
        let missed = self.refusals.missed();
        for what in &missed {
            self.trace
                .say(format!("NOT READ, and the keeper asks again: {what}"));
        }
        if let Some((state, line)) = self.state_and_line(MODEL)
            && let line = as_told(&state, &line)
            && let Some(told) = self.words.hear(&line, !missed.is_empty())
        {
            let what = match told {
                Told::OfItsState => "STATUS",
                Told::Passes => "STATUS, while somebody does not answer",
                Told::Wrong => "WRONG, the status says",
            };
            self.trace.say(format!("{what}: {line}"));
            ensure!(!is_forbidden(&line), "the team reads: {line}");
            if let Some(why) = fails(&line) {
                bail!("{why}. The status says \"{line}\"");
            }
            if told == Told::Wrong && is_of(State::Stopped, true, &line) {
                return Err(self.stopped(&line).await);
            }
        }
        if let Some(why) = self.refusals.fatal() {
            bail!("the keeper cannot go on: {why}");
        }
        if let Status::Failed { error } = &status {
            self.failed += 1;
            self.trace.say(format!("THE KEEPER FAILED: {error}"));
            ensure!(
                self.failed < IN_A_ROW,
                "the keeper failed {IN_A_ROW} times in a row: {error}"
            );
        } else {
            self.failed = 0;
        }
        // Whatever the keeper is at.
        let at = format!("{status:?}");
        ensure!(!is_forbidden(&at), "the keeper says: {at}");
        if !self.words.reached(State::FilesThere) {
            let held = gpus_held(&all_pods(self.cluster)?);
            ensure!(
                held == 0,
                "{held} GPUs are held before the model's files are there"
            );
            self.looks += 1;
        }
        self.fetches.extend(fetches(self.cluster)?.into_keys());
        if self.words.reached(State::FilesThere) {
            self.proofs.look(self.cluster)?;
            if let Some(again) = self.proofs.again() {
                bail!(
                    "a part of the proof ran more than once: {again} was made; the status says \"{}\"",
                    self.words.now()
                );
            }
        }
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
            let proven = self.proofs.running().is_some();
            tokio::time::sleep(if proven { PAUSE_WHILE_PROVEN } else { PAUSE }).await;
        }
        Ok(())
    }

    /// Why the scenario ends once the team reads `line`, that Tenir stops the
    /// model: in the words of the decision, which is in the record as soon as
    /// the change that stops the server is merged.
    async fn stopped(&self, line: &str) -> anyhow::Error {
        let limit = minutes(3);
        let began = Instant::now();
        loop {
            let asked = common::head_record(&self.bare).map(|record| question(&record));
            match asked {
                Ok(Some(asked)) => {
                    return anyhow!("{TEAM}/{MODEL} is stopped, and does not serve. {asked}");
                }
                Err(e) => return e.context(format!("the status says \"{line}\"")),
                Ok(None) if began.elapsed() > limit => {
                    return anyhow!(
                        "{TEAM}/{MODEL} is stopped, and within {} s nobody is asked about it; the status says \"{line}\"",
                        limit.as_secs()
                    );
                }
                Ok(None) => {}
            }
            if let Err(e) = tick_once(&self.keeper, self.cluster, OPS).await {
                return e.context(format!("the status says \"{line}\""));
            }
            tokio::time::sleep(PAUSE).await;
        }
    }

    /// The uid of the Job `part`, which runs, and no other does.
    fn runs(&mut self, part: &str) -> anyhow::Result<String> {
        self.proofs.look(self.cluster)?;
        match self.proofs.running() {
            Some((uid, name)) if name == part => Ok(uid.to_owned()),
            other => bail!(
                "{part} is to run, and {other:?} does: {}",
                self.proofs.times()
            ),
        }
    }

    /// The team read of each part of the proof while it ran, and each of
    /// `parts` is a Job that ran once, one after another.
    fn proven_in(&self, model: &PlacedModel, parts: &[String]) -> anyhow::Result<()> {
        for (n, part) in parts.iter().enumerate() {
            let class = model.classes.get(n).map(|class| class.name.as_str());
            let words = part_of_the_proof(class, n + 1, parts.len());
            ensure!(
                self.words.was_read(&words),
                "while {part} ran, nobody was told: \"{words}\""
            );
        }
        self.proofs.one_after_another(parts)?;
        self.trace.say(format!(
            "CHECKED: the keeper alone proved the version, by Jobs that ran once each and one after another, and the team read which class each sent: {}",
            self.proofs.times()
        ));
        Ok(())
    }

    /// The name of the entry in the changelog that has what the first proof of
    /// the version `id` measured, once it is as it should be.
    fn entry_of_the_proof(&self, model: &PlacedModel, id: &str) -> anyhow::Result<String> {
        let name = format!("prove-{TEAM}-{MODEL}-{id}-1");
        let record = common::head_record(&self.bare)?;
        let path = format!("changelog/{}/{name}.yaml", lab());
        if let Some(text) = record.files.get(&path) {
            let text = String::from_utf8_lossy(text);
            self.trace.seen(&format!("proof/{name}.yaml"), &text);
        }
        let of_the_proof = (lab(), name.parse::<Id>().map_err(anyhow::Error::msg)?);
        let entry = record.changelog.get(&of_the_proof);
        let entry = entry.with_context(|| format!("main has no {path}"))?;
        for line in proof::measured(entry, model)? {
            self.trace.say(format!("PROVEN: {line}"));
        }
        let card = self.card()?;
        ensure!(
            card.row("proof")
                .is_some_and(|row| row.contains(&entry.reason)),
            "the entry says \"{}\", and the status {}",
            entry.reason,
            card.told()
        );
        Ok(name)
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
    /// two more ticks. That Hugging Face does not answer is not it.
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
        let bodies = of_tenir.map(|c| c.body);
        Ok(bodies.filter(|body| !asks_again(body)).collect())
    }

    /// What the status says of a model once somebody answered the keeper.
    async fn status_that_stays(&mut self, name: &str, limit: Duration) -> anyhow::Result<String> {
        let began = Instant::now();
        loop {
            let line = self.status(name).unwrap_or_default();
            if !passes(&line) {
                self.trace.say(format!("STATUS of {name}: {line}"));
                return Ok(line);
            }
            self.trace.say(format!(
                "STATUS of {name}, while somebody does not answer: {line}"
            ));
            ensure!(
                began.elapsed() < limit,
                "after {} s the status of {name} still says \"{line}\"",
                limit.as_secs()
            );
            self.tick().await?;
        }
    }

    /// The files were fetched by one Job, unless Hugging Face made Tenir start
    /// another.
    fn fetched_once(&self) -> anyhow::Result<()> {
        let times = self.fetches.len();
        ensure!(
            times == 1 || (times > 1 && self.words.fetched_again()),
            "{times} fetches were started"
        );
        Ok(())
    }

    /// Ticks until Tenir opens the pull request that begins to take out what
    /// models run on, which is all still there: the last that was put in place
    /// goes first.
    async fn takes_the_platform_out(
        &mut self,
        packs: &tenir_packs::Index,
        limit: Duration,
    ) -> anyhow::Result<()> {
        let version = packs.get("prometheus").context("no pack prometheus")?;
        let version = version.pin.version();
        let title = format!("Remove prometheus {version}: the prometheus step");
        let began = Instant::now();
        let first = loop {
            if let Some(first) = self.opened.iter().find(|t| t.starts_with("Remove ")) {
                break first.clone();
            }
            ensure!(
                began.elapsed() < limit,
                "Tenir opens nothing within {} s to take out what models run on",
                limit.as_secs()
            );
            self.tick().await?;
        };
        ensure!(
            first == title,
            "Tenir begins to take the platform out with \"{first}\", not with \"{title}\""
        );
        let record = common::head_record(&self.bare)?;
        let gone: Vec<&str> = FOR_MODELS
            .into_iter()
            .filter(|name| record.platforms[&lab()].component(name).is_none())
            .collect();
        ensure!(
            gone.is_empty() && self.open().await?.iter().any(|c| c.title == title),
            "\"{title}\" is not open, or main has no {gone:?} any more"
        );
        self.trace.say(format!(
            "CHECKED: with no model left, Tenir opens \"{title}\", and all of what models run on is still in the record"
        ));
        Ok(())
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

    /// `tenir retire` in the person's name, which asks the keeper who still
    /// calls the model. `had` is what its callers know, and `address` where the
    /// status says that it answers.
    async fn retire(&self, had: &Had, address: &str, namespace: &str) -> anyhow::Result<()> {
        let workload = format!("{TEAM}/{MODEL}");
        let holds = self.holds(address, namespace)?;
        let ago = jiff::Timestamp::now().as_second() - had.last.as_second();
        let left = u64::try_from(leaving::COUNTED_AFTER - ago).unwrap_or(0);
        tokio::time::sleep(Duration::from_secs(left)).await;
        let local = self.local();
        let said = tenir(&[
            "retire", &workload, "--local", &local, "--as", PERSON, "--keeper", &self.url,
        ])?;
        self.trace.seen("retired.md", &said);
        for line in leaving::is_true(&said, had, &holds)? {
            self.trace.say(format!("TOLD BEFORE IT GOES: {line}"));
        }
        self.trace.say(format!(
            "CHECKED: `tenir retire` says what goes and which GPUs come back as the cluster has them, and counts the {} calls that {CALLER} had answered at the model's address, the last one at {}, with none of the proof's. The {} calls that the door refused, whoever made them, are among those of no model",
            had.answered, had.last, had.refused
        ));
        self.trace.say(format!("RETIRED: {}", one_line(&said)));
        ensure!(!self.is_accepted()?, "main still holds {workload}: {said}");
        self.publish().await
    }

    /// What there is of the model on the cluster, as the card of its
    /// retirement has to say.
    fn holds(&self, address: &str, namespace: &str) -> anyhow::Result<Holds> {
        let placed = self.placed()?;
        let [version] = placed.versions.as_slice() else {
            bail!("the platform has {} versions", placed.versions.len());
        };
        let sizes = "jsonpath={.items[*].spec.resources.requests.storage}";
        let claims = ["-n", namespace, "get", "persistentvolumeclaims", "-o"];
        let volumes = self.cluster.kubectl(&[&claims[..], &[sizes]].concat())?;
        let volumes: Vec<&str> = volumes.split_whitespace().collect();
        let [volume] = volumes[..] else {
            bail!("the namespace {namespace} claims the volumes {volumes:?}");
        };
        let held = gpus_held(&all_pods(self.cluster)?);
        Ok(Holds {
            version: version.id.to_string(),
            copies: version.replicas as usize,
            address: address.to_owned(),
            volume: volume.to_owned(),
            gpus: (held, version.gpu.kind.to_string()),
            caller: CALLER.to_owned(),
        })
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
        for (what, rule, other) in others(&job) {
            let answer = create(&other);
            ensure!(
                answer.is_err() && told(&answer).contains(&guard) && told(&answer).contains(rule),
                "a Job with {what} is not stopped by the rule of {guard} that says \"{rule}\": {}",
                told(&answer)
            );
            trace.say(format!("a Job with {what}: {}", told(&answer)));
        }
        self.guard_deletes_fetches_alone(trace, &job, &guard)?;
        trace.say(format!(
            "CHECKED: the guard {guard} lets the keeper start this fetch, and none of the {} others that differ from it, each stopped by the rule it breaks; and it lets the keeper delete this fetch, and no Job that is none",
            others(&job).len()
        ));
        Ok(())
    }

    /// Asks the cluster, as the keeper, to delete the fetch, and a Job that is
    /// none, without deleting either. That Job is the suite's: it is
    /// suspended, so it never has a pod. It is no proof either, so the guard of
    /// the proofs refuses it too, and Kubernetes says the word of either one.
    fn guard_deletes_fetches_alone(
        &self,
        trace: &Trace,
        fetch: &Value,
        guard: &str,
    ) -> anyhow::Result<()> {
        let refusals = [
            (guard.to_owned(), "the Job of a fetch alone"),
            (proof_guard(&Name::new(TEAM)?), "the Job of a proof alone"),
        ];
        let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let namespace = word(&fetch["metadata"]["namespace"]);
        let mut none = fetch.clone();
        none["metadata"] = json!({ "name": "suite-no-fetch", "namespace": namespace });
        none["spec"]["template"]["metadata"] = json!({});
        none["spec"]["suspend"] = json!(true);
        self.cluster
            .kubectl_with(&["create", "-f", "-"], Some(none.to_string().as_bytes()))?;
        let as_keeper = format!("--as={KEEPER}");
        let delete = |name: &str, how: &[&str]| {
            let of = ["-n", &namespace, "delete", "job", name];
            self.cluster.kubectl(&[&of[..], how].concat())
        };
        let dry = ["--dry-run=server", "--wait=false", as_keeper.as_str()];
        let other = delete("suite-no-fetch", &dry);
        delete("suite-no-fetch", &["--wait=true"])?;
        ensure!(
            other.is_err()
                && refusals.iter().any(|(guard, rule)| {
                    told(&other).contains(guard.as_str()) && told(&other).contains(rule)
                }),
            "neither {guard} nor the guard of the proofs keeps the keeper from deleting a Job that is no fetch: {}",
            told(&other)
        );
        trace.say(format!("deleting a Job that is no fetch: {}", told(&other)));
        delete(&word(&fetch["metadata"]["name"]), &dry)
            .context("the keeper may not delete its own fetch")?;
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
        let line = self.status_that_stays(bad.name, minutes(4)).await?;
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
            self.trace.say(format!("ARGO CD said on the way: {error}"));
        }
        let mut wrong = self.words.wrong();
        for title in titles() {
            let times = self.opened.iter().filter(|t| **t == title).count();
            if times != 1 {
                wrong.push(format!("\"{title}\" was opened {times} times"));
            }
        }
        wrong.extend(opened_again(&self.opened));
        if let Err(why) = self.fetched_once() {
            wrong.push(why.to_string());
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
        // its namespace and its GPUs. The rest is Tenir's alone, and so is
        // the change that opens the model.
        let [place, ..] = titles();
        waited_for_ops(&|title| common::a_build_step_for_ops(title) || title == place)?;
        self.trace.say(format!(
            "CHECKED: the team read each state in its own words, in order; each change was opened once, and {} fetched the files. The keeper opened: {}",
            match self.fetches.len() {
                1 => "one Job".to_owned(),
                n => format!("{n} Jobs, since Hugging Face did not answer,"),
            },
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
        prometheus: FromOutside::to(cluster),
    };
    let on_cluster = Through {
        asks: ModelsOnCluster {
            reader: reader.clone(),
            writer: writer.clone(),
        },
        refusals: refusals.clone(),
        prometheus: FromOutside::to(cluster),
    };
    Ok(keeper
        .with_checkpoints(Arc::new(ClusterReads {
            client: reader.read_only_client(),
            namespace: "tenir-system".to_owned(),
        }))
        .with_for_models(Arc::new(for_models))
        .with_models_on(Arc::new(on_cluster)))
}

/// What the keeper's endpoints read. They ask Prometheus as the keeper does.
fn shared_with(keeper: &SuiteKeeper<'_, '_>) -> Shared {
    let shared = Shared::new("lab");
    if let Some(on) = &keeper.placing.on {
        shared.asks_models_through(on.clone());
    }
    shared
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

/// What the cluster says of one ask of the keeper's account.
fn can(cluster: &Cluster, ask: &[&str]) -> anyhow::Result<bool> {
    let as_keeper = format!("--as={KEEPER}");
    let args = [&["auth", "can-i"], ask, &[&as_keeper]].concat();
    match cluster.kubectl(&args) {
        Ok(said) => Ok(said.trim() == "yes"),
        // For a no, kubectl fails and complains of nothing.
        Err(e) if format!("{e:#}").trim_end() == format!("kubectl {}:", args.join(" ")) => {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// The keeper's account may do nothing of [`NEVER`].
fn may_not(cluster: &Cluster, trace: &Trace, models: &str) -> anyhow::Result<()> {
    let mut may = Vec::new();
    for (verb, namespace, kind) in NEVER {
        let within = if namespace.is_empty() {
            models
        } else {
            namespace
        };
        if can(cluster, &[verb, kind, "--namespace", within])? {
            may.push(format!("{verb} {kind} in {within}"));
        }
    }
    ensure!(
        may.is_empty(),
        "{KEEPER} has rights that no fetch asks for: {}",
        may.join("; ")
    );
    trace.say(format!(
        "CHECKED: the keeper's account may start no Job in default and kserve, and in {models} read no Secret and start or delete no pod"
    ));
    Ok(())
}

/// Asks the cluster whether the keeper's account may do each of `asks`, as
/// `kubectl auth can-i` takes them. The scenario itself gives it no right.
fn may<'a, I: Iterator<Item = Vec<&'a str>>>(
    cluster: &Cluster,
    trace: &Trace,
    what_for: &str,
    asks: impl Fn() -> I,
) -> anyhow::Result<()> {
    let mut not = Vec::new();
    for ask in asks() {
        if !can(cluster, &ask)? {
            not.push(ask.join(" "));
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

/// What the open decision about the model asks, and whom.
fn question(record: &Snapshot) -> Option<String> {
    let about = |about: &WorkloadRef| about.team.as_str() == TEAM && about.name.as_str() == MODEL;
    let mut decisions = record.decisions.iter();
    let (id, decision) =
        decisions.find(|(_, d)| d.is_open() && d.about.as_ref().is_some_and(about))?;
    Some(format!(
        "The decision {id} asks {}: {}",
        decision.owner, decision.question
    ))
}

/// The address in the sentence that a model serves.
fn address_in(line: &str) -> Option<&str> {
    let (_, after) = line.split_once("serves its callers on lab at `")?;
    Some(after.split_once('`')?.0)
}

/// The state in the first line of `tenir status` of one workload, and the rest
/// of that line.
fn state_and_because(said: &str, workload: &str) -> Option<(String, String)> {
    let line = said.lines().next()?;
    let (state, because) = line
        .strip_prefix(workload)?
        .strip_prefix(" is ")?
        .split_once(": ")?;
    Some((state.to_owned(), because.to_owned()))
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
/// right alone would let it start, with words of the guard's rule that it
/// breaks. Each rule for a Job that is created has one at least. Kubernetes
/// itself would take every one of them, or it would refuse before the guard.
fn others(job: &Value) -> Vec<(&'static str, &'static str, Value)> {
    const ANOTHER_FETCH: &str = "fetches the files of a version that the record places there";
    const ACCOUNT: &str = "and mounts no token of it";
    const CONTAINER: &str = "runs one container of Tenir's own image";
    const USER: &str = "without a privilege";
    const TRIES: &str = "runs one pod at a time";
    const FAILURES: &str = "does not count a pod that a disruption took away";
    const NODE: &str = "has no other container, no access to its node";
    const VOLUME: &str = "mounts one volume";
    const LABELS: &str = "carry the labels that Tenir gives them and no other";
    let with = |change: &dyn Fn(&mut Value)| {
        let mut other = job.clone();
        change(&mut other);
        other
    };
    let container = "/spec/template/spec/containers/0";
    let set = |at: String, value: Value| {
        with(&move |job: &mut Value| {
            let (parent, field) = at.rsplit_once('/').expect("a path");
            let field = field.replace("~1", "/");
            job.pointer_mut(parent).expect("the fetch's Job has it")[field] = value.clone();
        })
    };
    let pod = "/spec/template/spec";
    let first = |of: &str| job.pointer(of).cloned().unwrap_or_default();
    let mut init = first(container);
    init["name"] = json!("before");
    let mut volumes = first(&format!("{pod}/volumes"));
    if let Some(volumes) = volumes.as_array_mut() {
        volumes.push(json!({ "name": "node", "hostPath": { "path": "/" } }));
    }
    let mut privileged = first(&format!("{container}/securityContext"));
    if let Some(fields) = privileged.as_object_mut() {
        // Kubernetes takes no privileged container that says it gains none.
        fields.remove("allowPrivilegeEscalation");
        fields.insert("privileged".to_owned(), json!(true));
    }
    vec![
        (
            "another model's volume",
            ANOTHER_FETCH,
            set(
                format!("{pod}/volumes/0/persistentVolumeClaim/claimName"),
                json!("another-checkpoints"),
            ),
        ),
        (
            "a volume of the node beside its own",
            VOLUME,
            set(format!("{pod}/volumes"), volumes),
        ),
        (
            "an init container",
            NODE,
            set(format!("{pod}/initContainers"), json!([init])),
        ),
        (
            "the node's network",
            NODE,
            set(format!("{pod}/hostNetwork"), json!(true)),
        ),
        (
            "the node's processes",
            NODE,
            set(format!("{pod}/hostPID"), json!(true)),
        ),
        (
            "another user",
            USER,
            set(format!("{pod}/securityContext/runAsUser"), json!(1000)),
        ),
        (
            "a privileged container",
            USER,
            set(format!("{container}/securityContext"), privileged),
        ),
        (
            "a label of its own on its pod",
            LABELS,
            set(
                "/spec/template/metadata/labels/kserve.io~1component".into(),
                json!("workload"),
            ),
        ),
        (
            "two pods at a time",
            TRIES,
            set("/spec/parallelism".into(), json!(2)),
        ),
        (
            "failures counted in another way",
            FAILURES,
            with(&|job| {
                let rules = job.pointer_mut("/spec/podFailurePolicy/rules");
                rules.and_then(Value::as_array_mut).expect("rules").pop();
            }),
        ),
        (
            "another name",
            ANOTHER_FETCH,
            set("/metadata/name".into(), json!("another")),
        ),
        (
            "another image",
            CONTAINER,
            set(format!("{container}/image"), json!("busybox:1.37")),
        ),
        (
            "a command of its own",
            CONTAINER,
            set(format!("{container}/command"), json!(["sleep", "1"])),
        ),
        (
            "another model's files",
            ANOTHER_FETCH,
            with(&|job| {
                let args = job.pointer_mut(&format!("{container}/args"));
                let args = args.and_then(Value::as_array_mut).expect("arguments");
                for arg in args.iter_mut().filter(|a| **a == SOURCE) {
                    *arg = json!(ANOTHER);
                }
            }),
        ),
        (
            "a GPU",
            CONTAINER,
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
            CONTAINER,
            set(
                format!("{container}/env"),
                json!([{ "name": "KEY", "valueFrom": { "secretKeyRef": { "name": "a-key", "key": "key" } } }]),
            ),
        ),
        (
            "another account",
            ACCOUNT,
            set(
                "/spec/template/spec/serviceAccountName".into(),
                json!("default"),
            ),
        ),
    ]
}

/// Once the files are there: they are in a folder of the volume, written by
/// the fetch's own user into a folder of the node that was root's.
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
    trace.say("CHECKED: the fetch followed Hugging Face to where the files are, and wrote them into the volume as its own user");
    Ok(())
}

/// The policy of the fetches: from their pods to names and to port 443,
/// wherever that is, and to them from nowhere. It is the whole of the
/// object's `spec`.
fn fetch_policy() -> Value {
    json!({
        "podSelector": { "matchLabels": { FETCH_JOB_LABEL.0: FETCH_JOB_LABEL.1 } },
        "policyTypes": ["Ingress", "Egress"],
        "egress": [
            { "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] },
            { "ports": [{ "protocol": "TCP", "port": 443 }] },
        ],
    })
}

/// The policy of the fetches is on the cluster as it should be, and a pod
/// feels it: before it has the label of a fetch it reaches the suite's Git
/// server at a port that the policy does not name, and with the label no
/// more, while it still reaches Hugging Face. The keeper stands still
/// meanwhile, so it never sees that pod.
async fn fetches_reach_the_hub_alone(
    cluster: &Cluster,
    trace: &Trace,
    namespace: &str,
) -> anyhow::Result<()> {
    const HUB: &str = "https://huggingface.co/";
    let policy = cluster.kubectl(&[
        "-n",
        namespace,
        "get",
        "networkpolicy",
        tenir_packs::render::model_fetch::FETCH_ACCOUNT,
        "-o",
        "json",
    ])?;
    let policy: Value = serde_json::from_str(&policy)?;
    trace.seen("fetch-policy.json", &policy.to_string());
    ensure!(
        policy["spec"] == fetch_policy(),
        "the policy of the fetches is {}, and not {}",
        policy["spec"],
        fetch_policy()
    );
    let pod = Caller::with_curl_alone(cluster, trace, namespace, "suite-fetch")?;
    let within = ["-n", namespace];
    // 0 is curl's word for any answer, 7 for a connection that was refused
    // and 28 for a try that ran out of time.
    let reaches = |url: &'static str| {
        let tried = pod.reach(url).map_err(|e| format!("{e:#}"));
        tried.and_then(|(code, _)| match code {
            0 => Ok(()),
            code => Err(format!("curl ended with {code} at {url}")),
        })
    };
    wait_until(
        "a pod without a policy reaches the Git server",
        minutes(1),
        || async { Ok(reaches(IN_CLUSTER_URL)) },
    )
    .await?;
    let label = format!("{}={}", FETCH_JOB_LABEL.0, FETCH_JOB_LABEL.1);
    cluster.kubectl(&[&within[..], &["label", "pod", &pod.name, &label]].concat())?;
    let held = wait_until(
        "the policy of the fetches holds the pod",
        minutes(1),
        || async {
            let (code, _) = pod.reach(IN_CLUSTER_URL)?;
            Ok(match code {
                7 | 28 => Ok(()),
                code => Err(format!("curl ended with {code} at {IN_CLUSTER_URL}")),
            })
        },
    )
    .await;
    if held.is_ok() {
        wait_until(
            "a pod with the policy of the fetches reaches Hugging Face",
            minutes(2),
            || async { Ok(reaches(HUB)) },
        )
        .await?;
    } else {
        // Only a network that holds no policy at all explains it.
        ensure!(
            reaches(IN_CLUSTER_URL).is_ok(),
            "a pod with the policy of the fetches neither reaches {IN_CLUSTER_URL} nor is kept from it: {held:?}"
        );
    }
    cluster.kubectl(&[&within[..], &["delete", "pod", &pod.name, "--wait=true"]].concat())?;
    trace.say(match held {
        Ok(()) => format!(
            "CHECKED: the policy of the fetches is as it should be, and holds: a pod reached {IN_CLUSTER_URL} until it had the label of a fetch, and with it only {HUB}"
        ),
        Err(why) => format!(
            "CHECKED: the policy of the fetches is as it should be, as an object alone. NOT SHOWN: that it holds, since the network of this cluster holds none: {why:#}"
        ),
    });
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
    // The namespace takes with it the policies, roles, accounts and Secrets
    // that are in it. The guard is of the whole cluster.
    let guard = fetch_guard(&Name::new(TEAM)?);
    let theirs = [
        format!("namespace/{namespace}"),
        format!("validatingadmissionpolicy.admissionregistration.k8s.io/{guard}"),
        format!("validatingadmissionpolicybinding.admissionregistration.k8s.io/{guard}"),
    ];
    let theirs: Vec<&str> = theirs.iter().map(String::as_str).collect();
    // And whatever else has the team's name on it, anywhere.
    let kinds = cluster.kubectl(&["api-resources", "--verbs=list", "-o", "name"])?;
    let kinds = kinds.split_whitespace().collect::<Vec<_>>().join(",");
    let label = format!("tenir.dev/team={TEAM}");
    const NAMES: &str =
        "jsonpath={range .items[*]}{.kind} {.metadata.namespace}/{.metadata.name}{\"\\n\"}{end}";
    wait_until(
        "nothing of the team's models is left",
        minutes(5),
        || async {
            let named = [&["get"], &theirs[..], &["--ignore-not-found", "-o", "name"]].concat();
            let labelled = ["get", &kinds, "-A", "-l", &label, "-o", NAMES];
            let left = cluster
                .kubectl(&named)
                .and_then(|named| Ok(named + &cluster.kubectl(&labelled)?));
            Ok(match left {
                Ok(left) if left.trim().is_empty() => Ok(()),
                Ok(left) => Err(one_line(&left)),
                Err(e) => Err(format!("{e:#}")),
            })
        },
    )
    .await?;
    let stay = ["cert-manager", "kserve", "tenir-models", "tenir-prometheus"];
    cluster.kubectl(&[&["get", "namespace"], &stay[..], &["-o", "name"]].concat())?;
    let volume = cluster.kubectl(&[
        "get",
        "persistentvolume",
        CLASS,
        "-o",
        "jsonpath={.status.phase}",
    ])?;
    trace.say(format!(
        "CHECKED: nothing of the model is left, neither its server, router, volume claim and Services nor the namespace {namespace} with its policies, roles, accounts and Secrets, the guard {guard} and its binding, or anything else with the label {label}; and no GPU is held"
    ));
    trace.say(format!(
        "WHAT STAYS: what models run on, in {}, until ops let it go; the volume {CLASS}, {volume}, with the files on the node, since the suite's class keeps its volumes; and the namespace of the suite's own callers",
        stay.join(", ")
    ));
    Ok(())
}

/// The titles that the keeper opened more than once.
fn opened_again(titles: &[String]) -> Vec<String> {
    let mut times: BTreeMap<&str, usize> = BTreeMap::new();
    for title in titles {
        *times.entry(title).or_default() += 1;
    }
    let again = times.into_iter().filter(|(_, times)| *times > 1);
    again
        .map(|(title, times)| format!("\"{title}\" was opened {times} times"))
        .collect()
}

#[cfg(test)]
mod tests {
    use tenir_packs::render::model_proof::Plan;
    use tenir_record::traffic::Traffic;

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

    /// What Kubernetes itself refuses would never come to the guard.
    #[test]
    fn each_other_job_is_a_job_and_differs_from_the_fetch() {
        let container = json!({
            "name": "fetch", "image": "tenir", "args": ["--source", SOURCE],
            "resources": { "limits": { "memory": "4Gi" } },
            "securityContext": { "allowPrivilegeEscalation": false },
        });
        let job = json!({
            "metadata": { "name": "fetch" },
            "spec": {
                "podFailurePolicy": { "rules": [
                    { "action": "FailJob" }, { "action": "Ignore" },
                ] },
                "template": {
                    "metadata": { "labels": {} },
                    "spec": {
                        "securityContext": { "runAsUser": FETCHES_AS },
                        "containers": [container],
                        "volumes": [{ "name": "v", "persistentVolumeClaim": { "claimName": "c" } }],
                    },
                },
            },
        });
        let mut seen = BTreeSet::new();
        for (what, _, other) in others(&job) {
            assert_ne!(other, job, "{what}");
            serde_json::from_value::<k8s_openapi::api::batch::v1::Job>(other.clone())
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(seen.insert(other.to_string()), "{what} is there twice");
        }
        assert_eq!(seen.len(), 17);
    }

    /// The proof fits the time that it is given, its load rises past what the
    /// simulator takes at once, and no prompt is too long for it.
    #[test]
    fn the_proof_is_as_short_as_the_traffic_makes_it() {
        const AT_ONCE: f64 = 8.0;
        let vllm = include_str!("../../cluster/models-engine/vllm");
        assert!(vllm.contains(&format!("--max-num-seqs {AT_ONCE} ")));
        let traffic = tenir_record::parse::yaml_value(TRAFFIC).expect("the file");
        let traffic: Traffic = serde_json::from_value(traffic).expect("the traffic");
        let root = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fixtures/records/trees/models-proving"
        );
        let (record, _) = Snapshot::from_dir(root.as_ref()).expect("the tree");
        let mut model = record.platforms[&lab()].models[0].clone();
        for class in &mut model.classes {
            let of = traffic.iter().find(|(name, _)| **name == class.name);
            class.promise = of.expect("the class").1.promise.clone();
        }
        let version = model.versions[0].clone();
        let plans = Plan::all(&model, &version, &traffic, 1).expect("the plans");
        assert_eq!(plans.len(), proof::parts(&model, &version).len());

        let seconds: u64 = plans.iter().map(Plan::seconds).sum();
        assert!(seconds * 3 <= PROOF_WITHIN * 60, "{seconds} s");
        let answer = |tokens: u32| 0.2 + 0.02 * f64::from(tokens - 1);
        let chat = &plans[0].classes[0];
        let most = AT_ONCE / answer(chat.traffic.shape.output);
        let rates = chat.stages.iter();
        #[allow(clippy::cast_precision_loss)]
        let rates: Vec<f64> = rates
            .map(|s| s.requests as f64 / s.seconds as f64)
            .collect();
        assert!(rates[0] * 4.0 < most, "{rates:?}, and {most} at most");
        assert!(rates.iter().any(|rate| *rate > most), "{rates:?}");

        let longest = traffic.iter().map(|(_, class)| {
            let shape = &class.shape;
            shape.prompt.longest() + shape.output
        });
        let longest = longest.max().expect("a class");
        let room = longest.next_multiple_of(1024);
        assert!(longest * 3 / 2 < room, "{longest} of {room}");
    }

    #[test]
    fn the_address_is_read_from_the_status() {
        let line = "kept: serves its callers on lab at `https://door.tenir-models.svc/support/qwen3/v1`. Nobody has called it since it opened; its proof stands";
        assert_eq!(
            address_in(line),
            Some("https://door.tenir-models.svc/support/qwen3/v1")
        );
        assert!(is_of(State::Kept, false, line) && says_too_few(line));
        assert_eq!(address_in("placed on lab: `x`"), None);
    }

    /// What the scenario asks of the status and of the caller is what the file
    /// promises, and there are calls enough to judge by.
    #[test]
    fn the_caller_is_held_to_what_the_file_promises() {
        let traffic = tenir_record::parse::yaml_value(TRAFFIC).expect("the file");
        let classes = traffic.as_object().expect("classes");
        for (name, class) in classes {
            assert_eq!(!class["slo"].is_null(), name == PROMISED, "{name}");
        }
        let slo = &classes[PROMISED]["slo"];
        assert_eq!(slo["ttft"], format!("{FIRST}s"));
        assert_eq!(slo["tpot"], format!("{}ms", EACH * 1000.0));
        assert_eq!(slo["goodput"], format!("{GOODPUT}%"));
        assert!((AT_A_TIME * TIMES) as u64 >= ENOUGH);
    }

    /// The sentence that the keeper's own test keeps.
    #[test]
    fn a_status_without_prometheus_blames_nobody_s_model() {
        let life = include_str!(
            "../../../crates/tenir-keeper/src/model/proving/snapshots/tenir_keeper__model__proving__life__the_life_of_a_model.snap"
        );
        let with = |words: &[&str]| {
            let mut lines = life.lines();
            let line = lines.find(|line| words.iter().all(|words| line.contains(words)));
            line.unwrap_or_else(|| panic!("no line with {words:?}"))
        };
        let blind = with(&["kept: ", "does not answer: none came"]);
        // Tenir takes the answer in up to a minute or two after it was given.
        for last in ["14:20 UTC", "14:19 UTC", "14:18 UTC"] {
            assert!(wrong_while_blind(blind, last).is_empty(), "{blind}");
        }
        for last in ["14:17 UTC", "14:21 UTC"] {
            assert_eq!(wrong_while_blind(blind, last).len(), 1, "{last}");
        }
        let unmet = with(&["does not answer: none came", "The model is unmet"]);
        assert_eq!(wrong_while_blind(unmet, "14:20 UTC").len(), 1);
        let missed = with(&["chat has missed its promise"]);
        assert_eq!(wrong_while_blind(missed, "14:20 UTC").len(), 5);
        assert!(says_too_few(with(&["had 12 calls"])) && says_too_few(with(&["had no calls"])));
        // Too few of them were in time, which is a miss.
        assert!(!says_too_few(missed));
    }

    #[test]
    fn a_title_that_was_opened_twice_is_named() {
        let titles = ["a", "b", "a"].map(str::to_owned);
        assert_eq!(opened_again(&titles), ["\"a\" was opened 2 times"]);
        assert!(opened_again(&titles[..2]).is_empty());
    }

    #[test]
    fn a_status_is_read_from_its_first_line() {
        let said = "support/qwen3 is waiting: placed on lab: its files are being fetched\n  more";
        assert_eq!(
            state_and_because(said, "support/qwen3"),
            Some((
                "waiting".to_owned(),
                "placed on lab: its files are being fetched".to_owned()
            ))
        );
        assert_eq!(state_and_because(said, "support/qwen"), None);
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
