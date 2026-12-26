// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A new version of a model comes in while callers ask the old one.
//!
//! One model of the team serves two copies, and its caller asks it all the
//! time, eight answers at once and some of them long, from before its file
//! changes until the old version has gone. Meanwhile, act by act:
//!
//! 1. [`misses`]: the team's file asks for another checkpoint, which is too
//!    slow for the promise ([`SLOW`]). Tenir fetches it, proves it beside the
//!    one that serves, takes it away with its GPUs and asks the team once,
//!    with the numbers. Nothing of the version that serves moved.
//! 2. [`takes_over`]: the file asks for a third one ([`PASSES`]). It is proven
//!    while no caller reaches it, let in with one copy, given its second one,
//!    and sent all calls. After each step the scenario holds the record to the
//!    copies that are ready, and the answers to the record. The keeper stops
//!    and starts again in the middle.
//! 3. [`older_stays`]: the old version answers nobody new. It ends the answers
//!    that it had begun and stays up with its GPUs for the whole hold, while
//!    Tenir judges the new one by what its callers get. The keeper stops and
//!    starts again here too, and goes on with the same hold.
//! 4. [`older_goes`]: the hold is over, and the changelog says what it told.
//!    The old version's server and its GPUs go. Its files stay on the model's
//!    volume until the next fetch, which removes them first: the volume has one
//!    size either way, and a team that goes back fetches nothing. The second
//!    act sees such a fetch, which removes the files of the version that
//!    missed and touches none of the one that serves. Its proof is the first
//!    that measured how many calls one copy holds, so its copies follow the
//!    callers from here on: Tenir installs KEDA, which gets that number from
//!    Prometheus ([`World::follows`]). The caller needs two copies all the time.
//!    That more come under load, and go again, is another scenario's to show.
//! 5. [`goes_back`]: the file asks for the first checkpoint again. It passes its
//!    proof, the number of the copies that serve is fixed, and what scaled them
//!    goes before the first caller moves. It gets every call, and then its
//!    simulated server becomes slow while the version before it is held. Tenir sees that in the callers' own
//!    calls, sends every one of them back, takes the slow version away and asks
//!    the team. The copies of the version before follow the callers again.
//!
//! **What has to be true all the time** is one thing: each request is answered
//! whole. The caller asks from shells in its own pod, writes each request down
//! before it sends it, and keeps who answered: each answer carries the name of
//! its pod, and what tells the weights that this one found in its folder
//! ([`crate::scenarios::model::asking`]). The scenario counts
//! that after each tick of the keeper, and ends at the first request that was
//! cut, lost, or answered by a version that no caller may reach. At the end it
//! prints the requests by version, the slowest answer of each, the longest gap
//! between two, and the longest time in which nothing was asked, which could
//! have hidden an outage and may not be longer either.
//!
//! What stands in for something else, or is shorter than it will be:
//!
//! - The old version is placed as the keeper places one, by the scenario, with
//!   two copies, and its files are fetched by the product's own Job, which the
//!   scenario starts. No keeper runs until it serves. So nothing proved it.
//! - Every server is the simulated one of `model-first`. It is slow for the
//!   checkpoint [`SLOW`] alone (`suite/cluster/models-engine/vllm`): the three
//!   checkpoints are real, small and open, and come from Hugging Face. In the
//!   last act the scenario tells the simulator of a running server to become as
//!   slow ([`World::becomes_slow`]), which cuts no answer.
//! - Tenir holds the old version for two hours after the last step of a switch.
//!   Here it is [`HOLD`], which the keeper has a setting for
//!   ([`tenir_keeper::Keeper::holds_for`]), and the changelog says so. A version
//!   that the callers left for good has ten minutes to end its answers, and
//!   here [`ENDS_WITHIN`] ([`tenir_keeper::Keeper::ends_answers_within`]).
//! - A GPU asks for less of the node's processors than in the other scenarios
//!   ([`PER_GPU`]), so that three servers and a proof fit on it.
//! - The Git host, the gate, the keeper's process and ops are as in
//!   `model-first`.
//!
//! As `model-first`, it needs a checkout that `suite/cluster/models-on.sh` has
//! changed, and the internet.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeRef, Files, GitHost, NewChange};
use tenir_keeper::Status;
use tenir_keeper::state::Shared;
use tenir_packs::render::door;
use tenir_packs::render::model::checkpoint_folder;
use tenir_packs::render::model_door::{self, version_name};
use tenir_packs::render::model_fetch::{Fetch, fetch_job};
use tenir_packs::render::model_scale::autoscaler_of;
use tenir_record::Snapshot;
use tenir_record::changelog::{
    ChangelogEntry, CheckResult, Outcome, Step as ChangelogStep, StepResult,
};
use tenir_record::model::{ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::values::{ModelSource, WorkloadRef};

use super::{
    BOT, CALLER, CHARTER, ON_THE_NODE, OPS, PAUSE, PAUSE_WHILE_PROVEN, PERSON, TEAM, all_pods,
    command, gpus_held, keeper_on, opened_again, runs, shared_with, state_and_because, told,
};
use crate::cluster::{Cluster, wait_until};
use crate::keeper::tick_once;
use crate::record::{self, Record};
use crate::scenarios::common::{self, SuiteKeeper, lab};
use crate::scenarios::model::argo::{APPLICATIONS, settled};
use crate::scenarios::model::asking::{Answers, Asking, is_share};
use crate::scenarios::model::heard::{IN_A_ROW, Refusals, is_forbidden};
use crate::scenarios::model::still::{changed, objects_of};
use crate::scenarios::model::watch::{Load, Pod, Trace, pods, watched};
use crate::scenarios::model::words::{asks_again, fits};
use crate::scenarios::model::written::{Ground, snapshot};
use crate::scenarios::model::{self, APPLY, Served, minutes, proof};
use crate::scenarios::task::{endpoints, tenir};

const NAME: &str = "model-switch";
const MODEL: &str = "answers";

/// The checkpoints: small, open to everyone and of one architecture. The first
/// serves. No two of them have the same weights, so an answer can tell which
/// one it is of.
const SERVES: &str =
    "hf://HuggingFaceTB/SmolLM-135M-Instruct:b5f4b394abe60fe0e4d666139e57bfce520302a9";
/// The one whose stand-in is too slow: it has another width, by which the
/// stand-in knows it, and gives its first token after [`SLOW_FIRST`].
const SLOW: &str =
    "hf://HuggingFaceTB/SmolLM2-360M-Instruct:a10cc1512eabd3dde888204e902eca88bddb4951";
const SLOW_FIRST: f64 = 3_000.0;
const PASSES: &str =
    "hf://HuggingFaceTB/SmolLM2-135M-Instruct:12fd25f77366fa6b3b4b768ec3050bf629380bac";
/// Tells the simulator, from inside its own pod, to give the first token of
/// each answer that it begins from now on after `$1`. Prints what it answers.
const BECOMES_SLOW: &str = r#"set -e
exec 3<> /dev/tcp/127.0.0.1/8000
body="{\"latencies\":{\"time-to-first-token\":\"$1\"}}"
printf 'POST /admin/config HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s' "${#body}" "$body" >&3
timeout 10 cat <&3
"#;
/// The first digits of the hash of the weights of the two that may answer, as
/// Hugging Face lists it for `model.safetensors` at these commits.
const WEIGHTS: [(&str, &str); 2] = [(SERVES, "c1464c9ebccc"), (PASSES, "5af571cbf074")];

/// What Tenir gives a server of these for the longest call of [`file()`], in
/// tokens.
const LONGEST: u32 = 1_024;
const COPIES: u32 = 2;
/// The most that a version has once its copies follow its callers: the GPUs of
/// one more stay free to try another.
const MOST: u32 = GPUS - 1;
/// The GPUs that the model may hold, which are the team's whole share: those of
/// both versions at the end of the switch.
const GPUS: u32 = 4;

/// What the charter gives the team, and a server for each GPU, in place of what
/// the other scenarios give. The node has four processors. What models run on
/// asks for 1.6 of them with KEDA, a proof for 1.1, and the routers of two
/// versions for one: that leaves little for the three servers beside a proof.
const SHARE: (&str, &str) = ("gpus: { simulated: 2 }", "gpus: { simulated: 4 }");
const PER_GPU: (&str, &str) = ("cpuPerGpu: 250m", "cpuPerGpu: 40m");

/// How long a version has to end its answers once the callers left it. No answer
/// takes longer than half of it here.
const ENDS_WITHIN: Duration = Duration::from_secs(120);

/// How long the old version is held once the new one answers every call. The
/// first [`ENDS_WITHIN`] of it are not judged, and the rest is judged in two
/// parts of three minutes. Tenir takes a hundred calls to judge one, and the
/// caller has about 240 in that time, or 150 from a server that is slow.
const HOLD: Duration = Duration::from_secs(8 * 60);

/// How many answers a step is judged by, where both versions get calls and
/// where one gets all. The caller has about 80 a minute. By 160 answers a door
/// that sends a quarter of the calls where it is to send half is told from a
/// right one ([`is_share`]); where one version gets all, each answer counts.
const SHARED: usize = 160;
const ALL_OF_ONE: usize = 60;

/// How long a step may take that waits for Argo CD, the kubelet or Hugging
/// Face, and how long a proof may, whose stages double their load until one
/// misses.
const STEP: Duration = Duration::from_secs(10 * 60);
const PROOF: Duration = Duration::from_secs(40 * 60);

/// The sentences of the status, in the order of each act: a `*` stands for
/// what differs from run to run. All of them begin with [`SERVING`], since the
/// model serves all the time.
const SERVING: &str = "serves its callers on lab at `https://door.tenir-models.svc/*/v1`*";
const PLACES: &str =
    "Its file asks for another version by now. Tenir places that beside the one that serves in #*";
const STARTS: &str = "Its new version *: its files are there, and Tenir starts its server in #*";
const PROVES: &str = "Its new version *: it is being proven, and nobody may call it before that is over. Tenir sends it the calls of its class chat alone, part 1 of 1. *";
const MISSES: &str = "Its new version *: it misses what it promises. What went wrong: chat: * within its times at its lowest load, * promised. Tenir takes its server down and asks its team in #*";
const ASKS: &str = "The new version * of answers misses what it promises, so its version * serves on: chat: * within its times at its lowest load, * promised. *; first token after * ms, each next after * ms, at p50, p90 and p99; * promised. *`tenir decide proof-*-1 retry`, which tries it again as it is, or `tenir decide proof-*-1 leave`";
const KEEPS: &str =
    "Its new version *: it keeps what it promises, and Tenir opens it to its callers in #*";
const SHARES: &str = "Its new version * passed its proof, and answers * of 100 calls by now. What the callers get is told of version *, until the new one answers all. *";
const HOLDS: &str = "Its version * answers every new call. Version * stays up beside it without callers, so that they can go back, and still holds *. Tenir takes the older one away at *, and sends the calls back to it before that if version * does worse";
const WORSE: &str = "Its new version * does not keep what version * kept. chat is promised its times for * of its calls. With version *, * of its * calls got the first token within 1s, and * got the next ones within 50ms each, from *. With version *, * of its * calls got the first token within 1s, and * got the next ones within 50ms each, from *. Tenir sends every call back to the version before in #*";
const RETURNED: &str = "Its version * answers every new call again, and version * ends those that it had begun. Tenir takes the newer one away *";
const ASKS_AFTER: &str = "The new version * of answers passed its proof, and then did not keep with the callers on it what the version before it kept, so they are back at version *. chat is promised its times for *`tenir decide proof-*-1 retry`, which tries it again as it is, or `tenir decide proof-*-1 leave`";

const FOLLOWS: &str = "2 copies serve now, between 2 and 3, as its callers need them";

/// What every sentence of a switch has one of.
const OF_A_SWITCH: [&str; 3] = ["new version ", "another version ", "Its version "];

/// What nobody may read while the model serves, and what nobody may before its
/// server became slow.
const NEVER: [&str; 1] = ["nobody gets an answer now"];
const NOT_YET: [&str; 2] = [" missed its promise", " missed their promise"];

/// The rows of the card of a change to the model that serves, whole.
const ON_THE_CARD: [&str; 5] = [
    "Still to prove:  every promise above, on 1 GPU, before a caller is let in",
    "Meanwhile:       what serves now serves on: its files, its server and its answers",
    "                 the new version is tried beside it, on 1 simulated more. Then both run on as many copies as the calls need until it has taken over",
    "                 the callers move to it once it kept every promise above; if it misses one, it goes, and what serves stays",
    "Nothing was missing: the file stays as you wrote it.",
];

/// The version of this checkpoint whose pods' names begin with `name`, as the
/// answers tell it.
fn answers(name: String, source: &ModelSource) -> anyhow::Result<Answers> {
    let known = WEIGHTS.iter().find(|(of, _)| *of == source.as_str());
    let (_, weights) = known.with_context(|| format!("{source} is to answer no caller"))?;
    Ok(Answers {
        name,
        weights: (*weights).to_owned(),
    })
}

/// The team's file, for a checkpoint. The promise is that of `model-first`,
/// for the same reason: a proof takes its length from it.
fn file(source: &str) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: model\nteam: {TEAM}\nmodel:\n  source: {source}\n  name: {MODEL}\nserve:\n  callers: [\"{CALLER}\"]\ntraffic:\n  chat:\n    shape: {{ prompt: 500, sharedPrefix: 300, output: 20 }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 95% }}\nallocation: {{ gpus: {{ simulated: {GPUS} }} }}\n"
    )
}

fn path() -> String {
    format!("workloads/{TEAM}/{MODEL}/workload.yaml")
}

/// The record in which the first version is accepted, without a platform.
fn record_files() -> anyhow::Result<Files> {
    let mut files = super::record_files()?;
    let charter = files.get(CHARTER).cloned().flatten();
    let mut charter = String::from_utf8(charter.context("the record has no charter")?)?;
    for (from, to) in [SHARE, PER_GPU] {
        ensure!(charter.contains(from), "the charter has no \"{from}\"");
        charter = charter.replace(from, to);
    }
    files.insert(CHARTER.to_owned(), Some(charter.into_bytes()));
    files.insert(path(), Some(file(SERVES).into_bytes()));
    Ok(files)
}

/// The first version on the platform, in this phase, with the settings that
/// Tenir gives a model of this file.
fn placed(files: &Files, phase: ModelPhase, weight: u32) -> anyhow::Result<PlacedModel> {
    let record = snapshot(files)?;
    let of = WorkloadRef::parse(&format!("{TEAM}/{MODEL}")).map_err(anyhow::Error::msg)?;
    let accepted = record.workloads.get(&of).context("the record's model")?;
    let mut version = ModelVersion {
        id: String::new(),
        source: SERVES
            .parse::<ModelSource>()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        gpu: ModelGpu {
            kind: "simulated".parse().map_err(|e| anyhow::anyhow!("{e}"))?,
            count: 1,
        },
        max_model_len: LONGEST,
        router: Router::Blind,
        cpu_tier: None,
        kv_cache: None,
        mtp: None,
        classes: None,
        replicas: COPIES,
        weight,
        phase,
    };
    version.id = version.computed_id();
    let versions = vec![version];
    let volume = record.charters[&lab()].volume_for(None, &versions);
    let volume = volume.map(|volume| volume.size);
    PlacedModel::of(&of, &accepted.workload, versions, volume).map_err(anyhow::Error::msg)
}

/// The folder of a checkpoint in the model's volume.
fn folder(source: &str) -> anyhow::Result<String> {
    let source = source
        .parse::<ModelSource>()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    checkpoint_folder(&source).context("a source that Tenir fetches")
}

/// The versions of the model in one line each, as the platform has them.
fn versions_of(model: &PlacedModel) -> Vec<String> {
    let versions = model.versions.iter();
    versions
        .map(|v| {
            format!(
                "{} of {} copies with {} of 100 calls, {:?}",
                v.id, v.replicas, v.weight, v.phase
            )
        })
        .collect()
}

/// Each step of a switch from `older`, with two copies, to `newer`, as
/// [`versions_of`] has it: one copy at a time, and as many of the calls as the
/// copies that are ready are of the older version's.
fn steps(older: &str, newer: &str) -> [Vec<String>; 6] {
    let of = |id: &str, copies: u32, weight: u32, phase: &str| {
        format!("{id} of {copies} copies with {weight} of 100 calls, {phase}")
    };
    let serves = |weight| of(older, COPIES, weight, "Serving");
    [
        vec![serves(100), of(newer, 1, 0, "Fetching")],
        vec![serves(100), of(newer, 1, 0, "Proving")],
        vec![serves(50), of(newer, 1, 50, "Serving")],
        vec![serves(50), of(newer, 2, 50, "Serving")],
        vec![
            of(older, COPIES, 0, "Leaving"),
            of(newer, 2, 100, "Serving"),
        ],
        vec![of(newer, 2, 100, "Serving")],
    ]
}

/// The same steps where the copies of `older` follow its callers: it may have
/// [`MOST`] until the proof of `newer` is over, and then its number is fixed at
/// what the calls need, before the first of them moves.
fn steps_of_a_scaled_one(older: &str, newer: &str) -> [Vec<String>; 7] {
    let [fetched, proven, opened, grown, moved, alone] = steps(older, newer);
    let more = |step: &[String]| {
        let mut step = step.to_vec();
        step[0] = follows(older)[0].clone();
        step
    };
    let (fetching, proving) = (more(&fetched), more(&proven));
    [fetching, proving, proven, opened, grown, moved, alone]
}

/// What the platform has once the copies of the version that serves alone follow
/// its callers.
fn follows(version: &str) -> [String; 1] {
    [format!(
        "{version} of {MOST} copies with 100 of 100 calls, Serving"
    )]
}

/// What the platform has once the callers of `newer` are back at `older`, and
/// once `newer` is gone, as [`versions_of`] has it.
fn steps_back(older: &str, newer: &str) -> [Vec<String>; 2] {
    let serves = format!("{older} of {COPIES} copies with 100 of 100 calls, Serving");
    let leaves = format!("{newer} of {COPIES} copies with 0 of 100 calls, Leaving");
    [vec![serves.clone(), leaves], vec![serves]]
}

/// Of 100 calls, how many the ready copies of the newer version may get, where
/// each copy takes what one of the older version does.
fn carried(ready: usize, older: u32) -> u32 {
    let ready = u32::try_from(ready).unwrap_or(u32::MAX);
    (100 * ready.min(older) / older.max(1)).min(100)
}

/// The version of `model` of which all copies have to be ready when Tenir opens
/// a pull request of this title: the newer one, with all that it has by then,
/// for each step of the callers and for the last one, and the older one for the
/// way back. None for any other pull request.
fn waits_for<'a>(title: &str, model: &'a PlacedModel) -> Option<&'a ModelVersion> {
    let [older, newer] = &model.versions[..] else {
        return None;
    };
    if title == titles_back(&older.id, &newer.id)[0] {
        return Some(older);
    }
    let titles = titles(&older.id, &newer.id);
    let of_the_callers = titles[2..].iter().any(|of| of == title);
    of_the_callers.then_some(newer)
}

/// What the platform may have of the model: two versions at most, with all of
/// the calls between them, and none for the newer one before `opens`. From then
/// on it has no more than its `ready` copies carry.
fn may_be(model: &PlacedModel, ready: usize, opens: bool) -> anyhow::Result<()> {
    let has = versions_of(model);
    let calls: u32 = model.versions.iter().map(|v| v.weight).sum();
    ensure!(
        model.versions.len() <= 2 && calls == 100,
        "there are to be two versions at most, with 100 of 100 calls: {has:?}"
    );
    let [older, newer] = &model.versions[..] else {
        return Ok(());
    };
    ensure!(
        newer.weight == 0 || opens,
        "no call may reach {}, whose proof is not over or missed: {has:?}",
        newer.id
    );
    let carried = carried(ready, older.replicas);
    ensure!(
        newer.weight <= carried,
        "{ready} copies of {} are ready and carry {carried} of 100 calls, and the record gives it {}",
        newer.id,
        newer.weight
    );
    Ok(())
}

/// Whether a line of the status is this sentence, after what every one of a
/// model that serves begins with.
fn says(sentence: &str, line: &str) -> bool {
    fits(&format!("{SERVING}{sentence}"), line)
}

/// Which of these sentences were not read, or not in this order.
fn unread<'a>(sentences: &[&'a str], read: &[String]) -> Vec<&'a str> {
    let mut read = read.iter();
    let mut missing = Vec::new();
    for sentence in sentences {
        let from = read.clone();
        if !read.any(|line| says(sentence, line)) {
            missing.push(*sentence);
            read = from;
        }
    }
    missing
}

/// The median time to the first token in a sentence with the numbers of a
/// proof, in milliseconds.
fn first_token(said: &str) -> Option<f64> {
    let (_, after) = said.split_once("first token after ")?;
    after.split_once(',')?.0.parse().ok()
}

/// Until when a line of the status says that the old version is held.
fn held_until(line: &str) -> Option<&str> {
    let (_, after) = line.split_once("Tenir takes the older one away at ")?;
    Some(after.split_once(" UTC")?.0)
}

/// What a step of a changelog entry came to, and its checks.
fn step_of<'a>(entry: &'a ChangelogEntry, id: &str) -> anyhow::Result<&'a ChangelogStep> {
    let mut steps = entry.steps.iter();
    steps
        .find(|step| step.id.as_str() == id)
        .with_context(|| format!("the entry has no step {id}: {entry:#?}"))
}

/// How many checks of a step have this result.
fn checks(step: &ChangelogStep, result: CheckResult) -> usize {
    step.checks.iter().filter(|c| c.result == result).count()
}

/// The record's files of one version of the model.
fn files_of(record: &Snapshot, id: &str) -> BTreeMap<String, String> {
    let start = format!("platform/{}/models/{TEAM}/{MODEL}/{id}-", lab());
    let files = record.files.iter();
    files
        .filter(|(path, _)| path.starts_with(&start))
        .map(|(path, bytes)| (path.clone(), String::from_utf8_lossy(bytes).into_owned()))
        .collect()
}

/// The record's files that name a version, but for what tells its history.
fn naming(record: &Snapshot, id: &str) -> Vec<String> {
    let history = ["changelog/", "decisions/"];
    let files = record.files.iter();
    files
        .filter(|(path, _)| !history.iter().any(|h| path.starts_with(h)))
        .filter(|(path, bytes)| {
            path.contains(id) || String::from_utf8_lossy(bytes.as_slice()).contains(id)
        })
        .map(|(path, _)| path.clone())
        .collect()
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    ensure!(
        tenir_charter::models::SERVED,
        "this checkout serves no models, as Tenir ships: run suite/cluster/models-on.sh before the suite is built"
    );
    let argo = [
        "get",
        "namespace",
        "argocd",
        "--ignore-not-found",
        "-o",
        "name",
    ];
    ensure!(
        cluster.kubectl(&argo)?.trim().is_empty(),
        "this cluster has an Argo CD already, and {NAME} begins on an empty one: suite/cluster/down.sh, then suite/cluster/models-up.sh"
    );
    watched(cluster, NAME, async |trace, load| {
        scenario(cluster, trace, load).await
    })
    .await
}

async fn scenario(cluster: &Cluster, trace: &Trace, load: &Load) -> anyhow::Result<()> {
    let (record, served) = serve(cluster, trace).await?;
    let older = served.model.versions[0].clone();

    trace.part("the caller, who asks all the time from now on");
    let name = version_name(&served.model, &older);
    let version = answers(name, &older.source)?;
    let asking = Asking::start(cluster, trace, &served, version).await?;
    asking.tell();
    let mut world = World::start(cluster, trace, record, served.namespace, asking).await?;
    world.at_rest().await?;

    let outcome = async {
        misses(&mut world, &older).await?;
        let newer = takes_over(&mut world, &older).await?;
        older_stays(&mut world, &older, &newer).await?;
        older_goes(&mut world, &older, &newer).await?;
        // From here on the version that took over is the one that serves.
        goes_back(&mut world, &newer).await
    }
    .await;
    if let Err(e) = outcome {
        // What the callers had up to here is half of the news.
        world.asking.tell();
        bail!("{e:#}. At that time {}", world.saw());
    }

    trace.part("what the caller had");
    let tally = world.asking.end().await?;
    trace.say(format!(
        "CHECKED: from before the file changed first until the callers were back and the slow version had gone, {} requests were sent, {} were answered whole, {} were cut and {} were answered by nobody",
        tally.sent, tally.whole(), tally.cut(), tally.lost()
    ));
    load.told(trace, "the whole scenario", Duration::ZERO);
    world.tells_the_files()?;
    world.nothing_is_open()
}

/// Brings the first version up with two copies: its volume, its files, and
/// then its servers, each with a commit of the scenario's.
async fn serve(cluster: &Cluster, trace: &Trace) -> anyhow::Result<(Record, Served)> {
    let ground = Ground::laid(cluster, trace, NAME, record_files()?).await?;

    trace.part("the files of the first version, by Tenir's own fetch");
    let model = placed(&ground.files, ModelPhase::Fetching, 0)?;
    let why = format!("Fetch {TEAM}/{MODEL}");
    let (whole, head) = ground
        .step(cluster, trace, "3-fetching", vec![model.clone()], &why)
        .await?;
    settled(cluster, &head, &APPLICATIONS, minutes(10)).await?;
    let image = door::tenir_image(&whole, &ground.packs);
    let job = fetch_job(&Fetch {
        model: &model,
        version: &model.versions[0],
        charter: &snapshot(&ground.files)?.charters[&lab()],
        tenir_image: &image,
        signs_in: false,
    })
    .map_err(anyhow::Error::msg)?;
    let namespace = model_door::models_namespace(&model.team);
    let name = job.metadata.name.clone().context("the fetch has a name")?;
    let mut job = serde_json::to_value(&job)?;
    job["apiVersion"] = "batch/v1".into();
    job["kind"] = "Job".into();
    job["metadata"]["namespace"] = namespace.as_str().into();
    cluster.kubectl_with(&APPLY, Some(job.to_string().as_bytes()))?;
    let get = [
        "-n",
        &namespace,
        "get",
        "job",
        &name,
        "-o",
        "jsonpath={.status}",
    ];
    wait_until("the files are fetched", minutes(10), || async {
        let status = cluster.kubectl(&get)?;
        let status: Value = serde_json::from_str(&status).unwrap_or_default();
        Ok(if status["succeeded"] == 1 {
            Ok(())
        } else {
            Err(status.to_string())
        })
    })
    .await?;
    cluster.kubectl(&["-n", &namespace, "delete", "job", &name, "--wait"])?;

    trace.part("the first version, with two copies");
    let model = placed(&ground.files, ModelPhase::Serving, 100)?;
    let why = format!("Serve {TEAM}/{MODEL}");
    let (whole, head) = ground
        .step(cluster, trace, "4-serving", vec![model], &why)
        .await?;
    let served = Served::of(&whole, &ground.packs, TEAM, MODEL, None)?;
    wait_until(
        "the model reads Ready and both of its copies do",
        minutes(10),
        || async { Ok(model::ready(cluster, &served)) },
    )
    .await?;
    settled(cluster, &head, &APPLICATIONS, minutes(10)).await?;
    model::door_holds(cluster, trace, &served.routes).await?;
    trace.say(format!(
        "CHECKED: {TEAM}/{MODEL} serves two copies, as {}",
        served.names()
    ));
    Ok((ground.record, served))
}

/// Act 1. A version that is too slow is tried beside the one that serves, and
/// goes. Nothing of the one that serves moved.
///
/// It fails for a product that gives the version one call at any moment of the
/// act ([`may_be`]), that keeps its GPUs, that asks twice or without the
/// numbers, or that touches what serves on the way.
async fn misses(world: &mut World<'_>, older: &ModelVersion) -> anyhow::Result<()> {
    let trace = world.trace;
    trace.part("a version that is too slow: its card");
    trace.step("5-misses");
    let still = Still::now(world, older)?;
    trace.seen("still.txt", &format!("{still:#?}"));
    let read = world.read.len();
    world.asks_for("too-slow", SLOW).await?;

    trace.part("a version that is too slow: fetched and proven beside the one that serves");
    let slow = world.is_tried(older).await?;
    let steps = steps(&older.id, &slow.id);
    world.is_proven(&slow, &steps[..2]).await?;
    let began = Instant::now();
    // From its proof it goes at once, with no state in between.
    let alone = [steps[0][0].clone()];
    world.moves_to(&alone, PROOF).await?;
    trace.say(format!(
        "it went {} s after its proof began to run",
        began.elapsed().as_secs()
    ));

    trace.part("a version that is too slow: what is left");
    world.says_so(ASKS, STEP).await?;
    // What it was took nothing with it, and it left nothing behind.
    world.gone(&slow, "the version that was too slow").await?;
    world.settles().await?;
    still.holds(world, older)?;
    let gpus = gpus_held(&all_pods(world.cluster)?);
    ensure!(
        gpus == u64::from(COPIES),
        "{gpus} GPUs are held, and the version that serves has {COPIES}"
    );
    trace.say(format!("CHECKED: the version that serves did not move: the same pods, objects, files in the record and on the volume, and the same routes at the door's same pods; {gpus} GPUs are held, its own"));

    trace.part("a version that is too slow: what the team is asked");
    // It is not tried again by itself, and nobody is asked again.
    for _ in 0..5 {
        world.tick().await?;
    }
    ensure!(
        world.placed()?.versions.len() == 1,
        "nobody answered, and it is tried again: {:?}",
        versions_of(&world.placed()?)
    );
    let record = world.record()?;
    let asked: Vec<_> = world.decisions(&record);
    let [(id, decision)] = &asked[..] else {
        bail!("one question was to be asked, and there are {asked:#?}");
    };
    trace.say(format!("THE QUESTION {id}, to {}:", decision.owner));
    trace.say(&decision.question);
    for option in &decision.options {
        trace.say(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    trace.say(&decision.fallback);
    let options: Vec<String> = decision.options.iter().map(|o| o.id.to_string()).collect();
    ensure!(
        decision.owner.to_string() == format!("team {TEAM}")
            && decision.is_open()
            && options == ["retry", "leave"],
        "the question is not the team's to answer with retry or leave: {decision:#?}"
    );
    let words = [slow.id.as_str(), &older.id, " within its times", "95%"];
    let missing: Vec<&str> = words
        .into_iter()
        .filter(|words| !decision.question.contains(words))
        .collect();
    let first = first_token(&decision.question);
    ensure!(
        missing.is_empty() && first.is_some_and(|ms| ms >= SLOW_FIRST),
        "the question misses {missing:?}, and says of the first token {first:?} ms, where the server needs {SLOW_FIRST}: {}",
        decision.question
    );
    let id = format!("prove-{TEAM}-{MODEL}-{}-1", slow.id);
    let entry = world.entry(&record, &id)?;
    let failed = entry
        .steps
        .iter()
        .any(|step| step.result == Some(StepResult::Failed));
    ensure!(
        failed && entry.reason.contains(" misses what "),
        "the changelog does not say that the version missed: {}",
        entry.reason
    );
    let wanted = [PLACES, STARTS, PROVES, MISSES, ASKS];
    world.were_read(&wanted, read);
    trace.say("CHECKED: the team was asked once, with the numbers, and the changelog has them");
    world.asking.tell();
    Ok(())
}

/// Act 2. The next version passes and takes the callers over, one copy at a
/// time, with the keeper started again in the middle. Gives it back.
///
/// It fails for a product that lets callers in before the proof is over, that
/// gives a version more calls than its ready copies carry, that makes a step
/// before all copies of the one before are ready, that has a third version or
/// skips a step, whose door does something else than the record
/// says, or whose keeper forgets a switch when it starts again.
async fn takes_over(world: &mut World<'_>, older: &ModelVersion) -> anyhow::Result<ModelVersion> {
    let trace = world.trace;
    trace.part("a version that is fast enough: its card");
    trace.step("6-takes-over");
    let read = world.read.len();
    let question = world.decisions(&world.record()?);
    let had = world.files_in(SERVES)?;
    world.asks_for("fast-enough", PASSES).await?;

    trace.part("a version that is fast enough: fetched and proven beside the one that serves");
    let newer = world.is_tried(older).await?;
    let steps = steps(&older.id, &newer.id);
    world.is_proven(&newer, &steps[..2]).await?;
    let record = world.record()?;
    for (id, _) in &question {
        let of = id.parse().map_err(anyhow::Error::msg)?;
        let now = record.decisions.get(&of);
        let why = now.and_then(|d| d.withdrawn.as_ref());
        let why = why.with_context(|| {
            format!("the file asks for another version, and the question {id} is still open")
        })?;
        trace.say(format!("THE QUESTION {id} was withdrawn: {}", why.why));
    }
    let (has, new, missed) = (
        world.files_in(SERVES)?,
        world.files_in(PASSES)?,
        world.files_in(SLOW)?,
    );
    let moved = changed("on the volume ", &had, &has);
    ensure!(
        !had.is_empty() && moved.is_empty() && !new.is_empty() && missed.is_empty(),
        "the fetch of the new version was to leave the files of the one that serves, and what differs is {moved:?}; to bring its own, and there are {:?}; and to remove those of the version that missed, and there are {:?}",
        new.keys(),
        missed.keys()
    );
    trace.say("CHECKED: the fetch of the new version removed the files of the one that missed, and those of the one that serves are as they were");

    trace.part("a version that is fast enough: its first copy takes calls");
    world.opens = true;
    world.moves_to(&steps[2], PROOF).await?;
    let record = world.record()?;
    let id = format!("prove-{TEAM}-{MODEL}-{}-1", newer.id);
    let entry = world.entry(&record, &id)?;
    for line in proof::measured(&entry, &world.placed()?)? {
        trace.say(format!("PROVEN: {line}"));
    }
    world.shared(older, &newer).await?;
    let half = "answers 50 of 100 calls by now";
    world.says_so(SHARES, STEP).await?;
    ensure!(
        world.read.last().is_some_and(|line| line.contains(half)),
        "the status is to say that the new version {half}: {:?}",
        world.read.last()
    );
    world.reads()?;

    trace.part("a version that is fast enough: its second copy, and another keeper");
    world.moves_to(&steps[3], STEP).await?;
    world.starts_again("in the middle of the switch").await?;
    world.says_so(SHARES, minutes(3)).await?;
    ensure!(
        world.placed()?.versions.len() == 2,
        "the keeper started again, and the switch is not where it was: {:?}",
        versions_of(&world.placed()?)
    );
    // The keeper goes on without a rest until the second copy is up: one that
    // does not wait for it opens the next step by then, and each pull request
    // is held to the copies that are ready when it opens.
    world.has_copies(&newer, COPIES).await?;
    world.shared(older, &newer).await?;

    trace.part("a version that is fast enough: all calls");
    world.moves_to(&steps[4], STEP).await?;
    world.were_read(&[PLACES, STARTS, PROVES, KEEPS, SHARES], read);
    Ok(newer)
}

/// Act 3. The old version is asked nothing new, ends the answers that it had
/// begun, and stays up with its GPUs until the hold is over, [`HOLD`] after the
/// last step. This act alone knows how long that is.
///
/// It fails for a product that stops a server while it still answers, that
/// sends it calls after the record has none for it, that takes it away or lets a
/// copy of it go before its time, or whose keeper begins the hold anew when it
/// starts again.
async fn older_stays(
    world: &mut World<'_>,
    older: &ModelVersion,
    newer: &ModelVersion,
) -> anyhow::Result<()> {
    let trace = world.trace;
    trace.part("the old version stays up without callers");
    trace.step("7-older-stays");
    let since = world.moved;
    world.says_so(HOLDS, STEP).await?;
    let until = world.held_until()?;
    world.reads()?;
    world.shared(older, newer).await?;
    let name = world.name_of(older)?;
    let journal = world.asking.journal();
    let last = journal.last_asked_of(&name);
    let last = last.context("the old version never answered")?;
    // The door changed right after that last call, and whatever was not whole
    // has ended the scenario before.
    let (under_way, later) = journal.ended_after_the_last(&name);
    ensure!(
        under_way > 0,
        "no answer of the old version was under way when the door sent it its last call"
    );
    trace.say(format!(
        "CHECKED: when the door sent the old version its last call, {under_way} of its answers were under way, that one among them, and all came whole, the last {later:.1} s later"
    ));
    world.starts_again("while the old version is held").await?;
    world.says_so(HOLDS, STEP).await?;
    let again = world.held_until()?;
    ensure!(
        again == until,
        "the old version was to be held until {until} UTC, and the keeper that started again holds it until {again} UTC"
    );

    trace.part("the old version stays up until the hold is over");
    let steps = steps(&older.id, &newer.id);
    while world.versions == steps[4] {
        let copies = model::copies_ready(world.cluster, &world.namespace, &name)?;
        ensure!(
            copies == COPIES as usize,
            "{copies} copies of the old version are ready {} s into the hold, and it has {COPIES}",
            since.elapsed().as_secs()
        );
        ensure!(
            since.elapsed() < HOLD + STEP,
            "the old version is still there {} s after the last step; {}",
            since.elapsed().as_secs(),
            world.saw()
        );
        world.tick().await?;
    }
    let held = world.moved.duration_since(since);
    ensure!(
        world.versions == steps[5],
        "after the hold the platform was to have {:?}, and has {:?}",
        steps[5],
        world.versions
    );
    // Each step was seen by the tick that made it, which takes a moment.
    ensure!(
        held + Duration::from_secs(15) >= HOLD,
        "Tenir took the old version away {} s after the last step, and is to hold it for {} s",
        held.as_secs(),
        HOLD.as_secs()
    );
    let asked = world.asking.journal().last_asked_of(&name);
    ensure!(
        asked == Some(last),
        "the old version was called while it was held: at {asked:?} s, and its last call was at {last} s"
    );
    trace.say(format!(
        "CHECKED: the old version stayed up for {} s after the last step, with {COPIES} copies ready and without a call, also when the keeper started again",
        held.as_secs()
    ));
    Ok(())
}

/// Act 4. The hold is over: the changelog says that the new version kept its
/// promises in it, and the old version goes, with its server and its GPUs.
/// Nothing but its history names it.
///
/// It fails for a product that leaves a server, an object or a GPU behind, that
/// takes something of the new version with them, or that ends a hold in which it
/// judged nothing.
async fn older_goes(
    world: &mut World<'_>,
    older: &ModelVersion,
    newer: &ModelVersion,
) -> anyhow::Result<()> {
    let trace = world.trace;
    trace.part("the old version goes");
    trace.step("8-older-goes");
    let id = format!("switch-{TEAM}-{MODEL}-{}-1", newer.id);
    let entry = world.entry(&world.record()?, &id)?;
    let hold = step_of(&entry, "hold")?;
    let (passed, failed) = (
        checks(hold, CheckResult::Passed),
        checks(hold, CheckResult::Failed),
    );
    ensure!(
        entry.outcome == Some(Outcome::Done)
            && hold.result == Some(StepResult::Passed)
            && passed > 0
            && failed == 0,
        "the changelog is to say that the new version kept its promises in the hold, in one part of it at least: {hold:#?}"
    );
    trace.say(format!(
        "CHECKED: the changelog has the hold, with {passed} of its {} parts judged and kept",
        hold.checks.len()
    ));
    world.gone(older, "the old version").await?;
    trace.part("the copies of the new version follow its callers");
    world.follows(newer).await?;
    world.settles().await?;
    let gpus = gpus_held(&all_pods(world.cluster)?);
    let name = world.name_of(newer)?;
    let copies = model::copies_ready(world.cluster, &world.namespace, &name)?;
    ensure!(
        gpus == u64::from(COPIES) && copies == COPIES as usize,
        "{gpus} GPUs are held and {copies} copies of the new version are ready, and both are to be {COPIES}"
    );
    let record = world.record()?;
    let left = naming(&record, &older.id);
    ensure!(
        left.is_empty(),
        "the old version is gone, and these files of the record name it: {left:?}"
    );
    trace.say(format!("CHECKED: nothing of the old version is on the cluster, nothing but the record's history names it, and {gpus} GPUs are held, the new version's"));
    world.shared(older, newer).await?;
    let line = world.status().unwrap_or_default().1;
    ensure!(
        fits(SERVING, &line) && !OF_A_SWITCH.iter().any(|words| line.contains(words)),
        "the switch is over, and the status still speaks of a version: {line}"
    );
    world.reads()?;
    let asked = world.decisions(&record);
    ensure!(
        asked.iter().all(|(_, decision)| !decision.is_open()) && asked.len() == 1,
        "one question was asked in all, and it is over: {asked:#?}"
    );
    let again = opened_again(&world.opened);
    let titles = titles(&older.id, &newer.id);
    let of_the_switch: Vec<&String> = world
        .opened
        .iter()
        .filter(|title| title.contains(&newer.id) || title.contains(&older.id))
        .collect();
    trace.say(format!("PULL REQUESTS: {}", world.opened.join("; ")));
    ensure!(
        again.is_empty() && of_the_switch == titles.iter().collect::<Vec<_>>(),
        "Tenir was to open {titles:#?}, and opened {of_the_switch:#?}; {again:?}"
    );
    Ok(())
}

/// Act 5. The file asks for the first checkpoint again, beside `older`, the
/// version that took over from it. It passes its proof and gets every call, and
/// then its server becomes slow while `older` is held: the callers go back.
///
/// It fails for a product that does not see that in the callers' own calls,
/// that sends them back before every copy of `older` is ready, that cuts an
/// answer on the way, that leaves the slow version or its GPUs behind, or that
/// tries it again without being told.
async fn goes_back(world: &mut World<'_>, older: &ModelVersion) -> anyhow::Result<()> {
    let trace = world.trace;
    trace.part("a version that becomes slow: its card");
    trace.step("9-goes-back");
    let (read, opened) = (world.read.len(), world.opened.len());
    world.opens = false;
    world.asks_for("slow-later", SERVES).await?;

    trace.part("a version that becomes slow: proven, and given every call");
    let newer = world.is_tried(older).await?;
    let steps = steps_of_a_scaled_one(&older.id, &newer.id);
    world.is_proven(&newer, &steps[..2]).await?;
    world.moves_to(&steps[2], PROOF).await?;
    world.opens = true;
    world.moves_to(&steps[3], STEP).await?;
    world.nothing_scales(older)?;
    for step in &steps[4..6] {
        world.moves_to(step, STEP).await?;
    }
    world.says_so(HOLDS, STEP).await?;

    trace.part("a version that becomes slow: the callers go back");
    world.becomes_slow(&newer)?;
    let back = steps_back(&older.id, &newer.id);
    world.moves_to(&back[0], HOLD + STEP).await?;
    let id = format!("switch-{TEAM}-{MODEL}-{}-1", newer.id);
    let entry = world.entry(&world.record()?, &id)?;
    let hold = step_of(&entry, "hold")?;
    ensure!(
        entry.outcome == Some(Outcome::Undone)
            && hold.result == Some(StepResult::Undone)
            && checks(hold, CheckResult::Failed) > 0
            && entry.reason.contains(" does not keep what version "),
        "the changelog is to say that the switch was undone since the new version did worse: {entry:#?}"
    );
    world.shared(older, &newer).await?;
    world.reads()?;

    trace.part("a version that becomes slow: what is left");
    let left = world.moved;
    world.moves_to(&back[1], ENDS_WITHIN + STEP).await?;
    let ended = world.moved.duration_since(left);
    ensure!(
        ended + Duration::from_secs(15) >= ENDS_WITHIN,
        "Tenir took the slow version away {} s after the callers left it, and it is to have {} s to end its answers",
        ended.as_secs(),
        ENDS_WITHIN.as_secs()
    );
    world.gone(&newer, "the version that became slow").await?;
    world.says_so(ASKS_AFTER, STEP).await?;
    world.follows_by_the_record(older).await?;
    world.settles().await?;
    // It is not tried again by itself.
    for _ in 0..5 {
        world.tick().await?;
    }
    let gpus = gpus_held(&all_pods(world.cluster)?);
    ensure!(
        world.versions == follows(&older.id) && gpus == u64::from(COPIES),
        "the version before is to serve alone on {COPIES} GPUs, and {gpus} are held by {:?}",
        world.versions
    );
    let asked = world.decisions(&world.record()?);
    let open: Vec<_> = asked.iter().filter(|(_, d)| d.is_open()).collect();
    let [(id, decision)] = &open[..] else {
        bail!("one question was to be open, and there are {open:#?}");
    };
    trace.say(format!("THE QUESTION {id}, to {}:", decision.owner));
    trace.say(&decision.question);
    let options: Vec<String> = decision.options.iter().map(|o| o.id.to_string()).collect();
    ensure!(
        id.contains(&newer.id)
            && decision.owner.to_string() == format!("team {TEAM}")
            && options == ["retry", "leave"],
        "the question is not the team's to answer with retry or leave: {decision:#?}"
    );
    let wanted = titles(&older.id, &newer.id)[..5].to_vec();
    let wanted = [wanted, titles_back(&older.id, &newer.id).to_vec()].concat();
    let had = world.opened[opened..].iter();
    let had: Vec<&String> = had
        .filter(|title| title.contains(&newer.id) || title.contains(&older.id))
        .collect();
    ensure!(
        had == wanted.iter().collect::<Vec<_>>(),
        "Tenir was to open {wanted:#?}, and opened {had:#?}"
    );
    let wanted = [
        PLACES, STARTS, PROVES, KEEPS, SHARES, HOLDS, WORSE, RETURNED, ASKS_AFTER,
    ];
    world.were_read(&wanted, read);
    trace.say("CHECKED: every call went back to the version before once the new one became slow, which is gone, and the team was asked once");
    Ok(())
}

/// The pull requests of a switch, in their order.
fn titles(older: &str, newer: &str) -> [String; 6] {
    let of = format!("{TEAM}/{MODEL}");
    [
        format!("Try version {newer} of {of} on lab"),
        format!("Start version {newer} of {of} on lab, now that its files are there"),
        format!("Let callers of {of} on lab in to its version {newer}"),
        format!("Give version {newer} of {of} on lab one copy more"),
        format!("Send more calls of {of} on lab to its version {newer}"),
        format!("Take version {older} of {of} off lab"),
    ]
}

/// The pull requests by which the callers go back, in their order.
fn titles_back(older: &str, newer: &str) -> [String; 2] {
    let of = format!("{TEAM}/{MODEL}");
    [
        format!("Send the callers of {of} on lab back to its version {older}"),
        format!("Take version {newer} of {of} off lab"),
    ]
}

/// Everything of the version that serves that may not move while another one is
/// tried.
#[derive(Debug, PartialEq)]
struct Still {
    placed: Vec<String>,
    objects: BTreeMap<String, String>,
    pods: BTreeMap<String, Pod>,
    record: BTreeMap<String, String>,
    /// Its files on the node: their owner, size and time.
    files: BTreeMap<String, String>,
    routes: String,
}

impl Still {
    fn now(world: &World<'_>, version: &ModelVersion) -> anyhow::Result<Self> {
        let name = world.name_of(version)?;
        let mut pods = pods(world.cluster)?;
        let its = format!("{}/{name}-", world.namespace);
        let doors = format!("{}/", model_door::NAMESPACE);
        pods.retain(|pod, _| pod.starts_with(&its) || pod.starts_with(&doors));
        let files = world.files_in(version.source.as_str())?;
        let still = Self {
            placed: versions_of(&world.placed()?),
            objects: world.objects(&name)?,
            pods,
            record: files_of(&world.record()?, &version.id),
            files,
            routes: world.served()?.routes,
        };
        let empty = still.objects.is_empty()
            || still.pods.is_empty()
            || still.record.is_empty()
            || still.files.is_empty();
        ensure!(!empty, "the version that serves is not there: {still:#?}");
        Ok(still)
    }

    /// What is not as it was, by name.
    fn differs(&self, now: &Self) -> Vec<String> {
        let mut differs = changed("", &self.objects, &now.objects);
        differs.extend(changed("the pod ", &self.pods, &now.pods));
        differs.extend(changed("the record's ", &self.record, &now.record));
        differs.extend(changed("on the volume ", &self.files, &now.files));
        if self.placed != now.placed {
            differs.push(format!(
                "the platform had {:?} and has {:?}",
                self.placed, now.placed
            ));
        }
        if self.routes != now.routes {
            differs.push(format!(
                "the door had the routes {} and has {}",
                self.routes, now.routes
            ));
        }
        differs
    }

    fn holds(&self, world: &World<'_>, version: &ModelVersion) -> anyhow::Result<()> {
        let differs = self.differs(&Self::now(world, version)?);
        ensure!(
            differs.is_empty(),
            "the version that serves is not as it was: {}",
            differs.join("; ")
        );
        Ok(())
    }
}

/// The keeper on the scenario's record, the caller, and what was read.
struct World<'c> {
    cluster: &'c Cluster,
    trace: &'c Trace,
    reader: &'static Reader,
    writer: Writer,
    keeper: SuiteKeeper<'static, 'c>,
    bare: PathBuf,
    /// The Git host's folder, which goes with this.
    dir: TempDir,
    shared: Shared,
    /// Where `tenir status` asks the keeper.
    url: String,
    refusals: Refusals,
    /// How many ticks in a row failed.
    failed: u32,
    namespace: String,
    asking: Asking<'c>,
    /// Each sentence of the status that differs from the one before.
    read: Vec<String>,
    /// What the status said after the last tick of the keeper that runs.
    says: Option<String>,
    /// The new version may have calls from now on.
    opens: bool,
    /// The server of the new version was made slow, and callers may read so.
    slow: bool,
    /// The titles of the pull requests that the keeper opened.
    opened: Vec<String>,
    /// The versions, as the platform had them after the last tick.
    versions: Vec<String>,
    /// When they changed the last time.
    moved: Instant,
    /// What was not as it should be and stopped nothing: said at the end.
    faults: Vec<String>,
}

impl<'c> World<'c> {
    async fn start(
        cluster: &'c Cluster,
        trace: &'c Trace,
        record: Record,
        namespace: String,
        asking: Asking<'c>,
    ) -> anyhow::Result<World<'c>> {
        // The keeper borrows the reader for as long as the scenario runs.
        let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
        let writer = cluster.keeper_writer(Scope::tenir()).await?;
        let Record { host, dir } = record;
        let bare = host.repository().to_owned();
        let refusals = Refusals::default();
        refusals.may_read();
        let mut keeper = keeper_on(cluster, reader, &writer, host, &refusals)?;
        let usual = keeper.ends_answers_within;
        keeper.ends_answers_within = ENDS_WITHIN;
        trace.say(format!(
            "SHORTENED: this keeper holds an old version for {} s after the last step, and not {} s, and gives one that the callers left {} s to end its answers, and not {} s",
            HOLD.as_secs(),
            keeper.holds_for.as_secs(),
            ENDS_WITHIN.as_secs(),
            usual.as_secs()
        ));
        keeper.holds_for = HOLD;
        let shared = shared_with(&keeper);
        let url = endpoints(shared.clone(), runs(reader, &writer)).await?;
        let mut world = World {
            cluster,
            trace,
            reader,
            writer,
            keeper,
            bare,
            dir,
            shared,
            url,
            refusals,
            failed: 0,
            namespace,
            asking,
            read: Vec::new(),
            says: None,
            opens: false,
            slow: false,
            opened: Vec::new(),
            versions: Vec::new(),
            moved: Instant::now(),
            faults: Vec::new(),
        };
        world.versions = versions_of(&world.placed()?);
        Ok(world)
    }

    /// The keeper stops, and starts again with nothing in its memory.
    async fn starts_again(&mut self, when: &str) -> anyhow::Result<()> {
        let host = LocalHost::open(self.dir.path(), BOT, record::identity(), record::gate())?;
        self.keeper = keeper_on(
            self.cluster,
            self.reader,
            &self.writer,
            host,
            &self.refusals,
        )?;
        self.keeper.ends_answers_within = ENDS_WITHIN;
        self.keeper.holds_for = HOLD;
        self.says = None;
        self.shared = shared_with(&self.keeper);
        self.url = endpoints(self.shared.clone(), runs(self.reader, &self.writer)).await?;
        self.trace.say(format!(
            "the keeper stopped and started again, {when}: {}",
            self.versions.join("; ")
        ));
        Ok(())
    }

    fn record(&self) -> anyhow::Result<Snapshot> {
        common::head_record(&self.bare)
    }

    fn placed(&self) -> anyhow::Result<PlacedModel> {
        let mut record = self.record()?;
        let platform = record.platforms.remove(&lab()).context("no platform")?;
        let mut models = platform.models.into_iter();
        models
            .find(|m| m.team.as_str() == TEAM && m.name.as_str() == MODEL)
            .with_context(|| format!("the platform does not place {TEAM}/{MODEL}"))
    }

    fn served(&self) -> anyhow::Result<Served> {
        Served::in_record(&self.bare, &self.keeper.packs, TEAM, MODEL, None)
    }

    /// What the objects of a version are called.
    fn name_of(&self, version: &ModelVersion) -> anyhow::Result<String> {
        Ok(version_name(&self.placed()?, version))
    }

    /// The state that `tenir status` says of the model, and why.
    fn status(&self) -> Option<(String, String)> {
        let workload = format!("{TEAM}/{MODEL}");
        let said = tenir(&["status", &workload, "--keeper", &self.url]).ok()?;
        state_and_because(&said, &workload)
    }

    /// Prints all that `tenir status` says of the model.
    fn reads(&self) -> anyhow::Result<()> {
        let workload = format!("{TEAM}/{MODEL}");
        let said = tenir(&["status", &workload, "--keeper", &self.url])?;
        self.trace.seen("status.txt", &said);
        self.trace.say(format!("tenir status {workload}\n{said}"));
        Ok(())
    }

    /// Where the scenario stands, for one that ends early.
    fn saw(&self) -> String {
        format!(
            "the versions were {:?}, and the status said \"{}\"",
            self.versions,
            self.read.last().map_or("nothing", String::as_str)
        )
    }

    /// One tick of the keeper, and what is true after every one of them: the
    /// caller has all of its answers, a version has no more of the calls than
    /// its ready copies carry, and nobody reads that the model is away.
    async fn tick(&mut self) -> anyhow::Result<Status> {
        let before = self.placed()?;
        let (status, pause) = tick_once(&self.keeper, self.cluster, OPS).await?;
        self.shared.record(status.clone()).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(record) = self.keeper.last_record() {
            self.shared.record_snapshot(record).await;
        }
        for what in self.refusals.missed() {
            self.trace
                .say(format!("NOT READ, and the keeper asks again: {what}"));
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
        let said = format!("{status:?}");
        ensure!(!is_forbidden(&said), "the keeper says: {said}");
        if let Status::Opened { title, .. } = &status {
            self.opened.push(title.clone());
            self.had_its_copies(title, &before)?;
        }

        self.are_carried()?;
        self.asking.look()?;
        let said = self.status();
        self.says = said.as_ref().map(|(_, line)| line.clone());
        if let Some((state, line)) = said
            && self.read.last() != Some(&line)
        {
            self.trace.say(format!("STATUS, {state}: {line}"));
            let not_yet = NOT_YET.iter().filter(|_| !self.slow);
            let wrong = NEVER.iter().chain(not_yet).find(|w| line.contains(**w));
            ensure!(
                wrong.is_none() && !is_forbidden(&line),
                "the model serves all the time, and the team reads: {line}"
            );
            self.read.push(line);
        }
        if pause || matches!(status, Status::Idle { .. }) {
            let proven = self.versions.iter().any(|v| v.ends_with("Proving"));
            tokio::time::sleep(if proven { PAUSE_WHILE_PROVEN } else { PAUSE }).await;
        }
        Ok(status)
    }

    /// When the platform's versions changed: it has what it may have
    /// ([`may_be`]). From its first calls on, the newer version may answer.
    fn are_carried(&mut self) -> anyhow::Result<()> {
        let model = self.placed()?;
        let versions = versions_of(&model);
        if versions == self.versions {
            return Ok(());
        }
        self.trace
            .say(format!("THE PLATFORM: {}", versions.join("; ")));
        self.versions = versions;
        self.moved = Instant::now();
        let names = model.versions.iter().map(|v| version_name(&model, v));
        self.asking.only_these(&names.collect::<Vec<_>>());
        let newer = model.versions.get(1).filter(|v| v.weight > 0);
        let ready = match newer {
            Some(newer) => {
                let name = version_name(&model, newer);
                model::copies_ready(self.cluster, &self.namespace, &name)?
            }
            None => 0,
        };
        may_be(&model, ready, self.opens)?;
        if let Some(newer) = newer {
            let name = version_name(&model, newer);
            self.asking.may_answer(answers(name, &newer.source)?);
        }
        Ok(())
    }

    /// A pull request that the keeper just opened, for the model as it was
    /// `before`: the copies that this step waits for are ready
    /// ([`waits_for`]). Later they would be for a keeper that never looks.
    fn had_its_copies(&self, title: &str, before: &PlacedModel) -> anyhow::Result<()> {
        let Some(version) = waits_for(title, before) else {
            return Ok(());
        };
        let (name, copies) = (version_name(before, version), version.replicas);
        let ready = model::copies_ready(self.cluster, &self.namespace, &name)?;
        ensure!(
            ready >= copies as usize,
            "Tenir opened \"{title}\" when {ready} of the {copies} copies of {name} were ready"
        );
        self.trace.say(format!(
            "CHECKED: when Tenir opened \"{title}\", {ready} of {copies} copies of {name} were ready"
        ));
        Ok(())
    }

    /// Ticks until so many copies of a version are ready.
    async fn has_copies(&mut self, version: &ModelVersion, copies: u32) -> anyhow::Result<()> {
        let name = self.name_of(version)?;
        let began = Instant::now();
        loop {
            let ready = model::copies_ready(self.cluster, &self.namespace, &name)?;
            if ready >= copies as usize {
                return Ok(());
            }
            ensure!(
                began.elapsed() < STEP,
                "within {} s {ready} of {copies} copies of {name} were ready; {}",
                STEP.as_secs(),
                self.saw()
            );
            self.tick().await?;
        }
    }

    /// Ticks until the keeper finds nothing to do, twice in a row.
    async fn at_rest(&mut self) -> anyhow::Result<()> {
        let began = Instant::now();
        let mut idle = 0;
        while idle < 2 {
            let status = self.tick().await?;
            if let Status::Opened { title, .. } = &status {
                bail!("nobody changed anything, and the keeper opened \"{title}\"");
            }
            idle = if matches!(status, Status::Idle { .. }) {
                idle + 1
            } else {
                0
            };
            ensure!(
                began.elapsed() < minutes(5),
                "the keeper does not come to rest beside the model that serves within 300 s; it says {status:?}"
            );
        }
        self.trace
            .say("CHECKED: the keeper started beside the model that serves, and changes nothing");
        Ok(())
    }

    /// The copies of `version`, which serves alone, follow its callers on the
    /// platform.
    async fn follows_by_the_record(&mut self, version: &ModelVersion) -> anyhow::Result<()> {
        self.moves_to(&follows(&version.id), STEP).await
    }

    /// The same, and KEDA has a number of its calls from Prometheus: Kubernetes
    /// says that it scales by it, and the status between which numbers.
    async fn follows(&mut self, version: &ModelVersion) -> anyhow::Result<()> {
        self.follows_by_the_record(version).await?;
        self.says_so(FOLLOWS, STEP).await?;
        let name = self.name_of(version)?;
        let of = ["-n", &self.namespace, "get"];
        let scaler = autoscaler_of(&name);
        let active = r#"jsonpath={.status.conditions[?(@.type=="ScalingActive")].status}"#;
        let get = [&of[..], &["horizontalpodautoscaler", &scaler, "-o", active]].concat();
        wait_until(
            "Kubernetes scales by the number of the calls",
            STEP,
            || async {
                let is = self.cluster.kubectl(&get)?;
                Ok(if is.trim() == "True" { Ok(()) } else { Err(is) })
            },
        )
        .await?;
        let says = "jsonpath={.spec.minReplicas} to {.spec.maxReplicas}, {.status.currentMetrics[0].external.current.averageValue} calls on each of {.status.currentReplicas}";
        let says = [&of[..], &["horizontalpodautoscaler", &scaler, "-o", says]].concat();
        let says = self.cluster.kubectl(&says)?;
        ensure!(
            says.starts_with(&format!("{COPIES} to {MOST}, ")),
            "KEDA was to keep from {COPIES} to {MOST} copies, and it has {says}"
        );
        self.trace.say(format!(
            "CHECKED: the copies of {name} follow its callers by what Prometheus counts: {says}"
        ));
        Ok(())
    }

    /// Nothing changes the number of the copies of `version` but Tenir.
    fn nothing_scales(&self, version: &ModelVersion) -> anyhow::Result<()> {
        let name = self.name_of(version)?;
        let kinds = "scaledobjects.keda.sh,horizontalpodautoscalers";
        let get = ["-n", &self.namespace, "get", kinds, "-o", "name"];
        let left = self.cluster.kubectl(&get)?;
        ensure!(
            !left.contains(&name),
            "the callers move, and this still changes how many copies of {name} there are: {left}"
        );
        self.trace.say(format!(
            "CHECKED: the first callers moved once nothing scaled {name} any more"
        ));
        Ok(())
    }

    /// Ticks until the status says this sentence.
    async fn says_so(&mut self, sentence: &str, limit: Duration) -> anyhow::Result<()> {
        let began = Instant::now();
        loop {
            self.tick().await?;
            if self.says.as_ref().is_some_and(|line| says(sentence, line)) {
                return Ok(());
            }
            ensure!(
                began.elapsed() < limit,
                "within {} s the status did not say \"{sentence}\"; it says \"{}\"",
                limit.as_secs(),
                self.read.last().map_or("nothing", String::as_str)
            );
        }
    }

    /// Until when the old version is held, as the status says.
    fn held_until(&self) -> anyhow::Result<String> {
        let line = self.says.as_deref().unwrap_or_default();
        let until = held_until(line);
        let until = until.with_context(|| format!("it does not say until when: {line}"))?;
        Ok(until.to_owned())
    }

    /// Has the simulated server of a version give its first token as late as
    /// that of [`SLOW`] from now on. What it has begun to answer goes on.
    fn becomes_slow(&mut self, version: &ModelVersion) -> anyhow::Result<()> {
        let name = self.name_of(version)?;
        let selector = model::of_the_server(&name);
        let of = ["-n", &self.namespace, "get", "pods", "-l", &selector];
        let pods = self.cluster.kubectl(&[&of[..], &["-o", "name"]].concat())?;
        let late = format!("{}s", SLOW_FIRST / 1_000.0);
        for pod in pods.lines() {
            let exec = ["-n", &self.namespace, "exec", pod, "-c", "main", "--"];
            let said = self
                .cluster
                .kubectl(&[&exec[..], &["bash", "-c", BECOMES_SLOW, "bash", &late]].concat())?;
            ensure!(
                said.starts_with("HTTP/1.1 200 "),
                "the simulated server of {pod} did not take its new times: {said}"
            );
        }
        let pods = pods.lines().count();
        ensure!(
            pods == COPIES as usize,
            "{pods} servers of {name} became slow, and it has {COPIES}"
        );
        self.slow = true;
        self.trace.say(format!(
            "SIMULATED: from now on the {pods} servers of {name} give their first token after {late}"
        ));
        Ok(())
    }

    /// Notes which of these sentences nobody could read, of those that were
    /// said since the first `from`.
    fn were_read(&mut self, sentences: &[&str], from: usize) {
        for missing in unread(sentences, &self.read[from..]) {
            let fault = format!("the status never said, or not in its turn: \"{missing}\"");
            self.trace
                .say(format!("WRONG, and told at the end: {fault}"));
            self.faults.push(fault);
        }
    }

    /// Asks for another checkpoint in the team's file, as a person does: a pull
    /// request, its card, and `tenir accept`.
    async fn asks_for(&mut self, branch: &str, source: &str) -> anyhow::Result<()> {
        let change = NewChange {
            branch: branch.to_owned(),
            title: format!("Another version of {MODEL}"),
            body: String::new(),
            files: Files::from([(path(), Some(file(source).into_bytes()))]),
        };
        let change = self.keeper.host.open_change_as(change, PERSON)?;
        self.trace
            .say(format!("{PERSON} asks for {source} in #{}", change.number));
        let began = Instant::now();
        while self.said_on(&change).await?.is_empty() {
            self.tick().await?;
            ensure!(
                began.elapsed() < STEP,
                "Tenir does not answer #{} within {} s",
                change.number,
                STEP.as_secs()
            );
        }
        for _ in 0..2 {
            self.tick().await?;
        }
        let said = self.said_on(&change).await?;
        let [card] = &said[..] else {
            bail!(
                "Tenir says {} things of #{}:\n{}",
                said.len(),
                change.number,
                said.join("\n----\n")
            );
        };
        self.trace.seen(&format!("card-{branch}.md"), card);
        self.trace
            .say(format!("THE CARD of #{}:\n{card}", change.number));
        let (repository, commit) = source
            .trim_start_matches("hf://")
            .split_once(':')
            .context("a source with its commit")?;
        let serves = format!("Serves:          {repository} from Hugging Face, at commit {commit}");
        let rows = ON_THE_CARD.iter().copied().chain([serves.as_str()]);
        let missing: Vec<&str> = rows
            .filter(|row| !card.lines().any(|line| line == *row))
            .collect();
        ensure!(
            missing.is_empty() && !card.contains("or it waits"),
            "the card of #{} does not have {missing:#?}, or says that the new version waits",
            change.number
        );
        self.accept(&change, source).await
    }

    async fn said_on(&self, change: &ChangeRef) -> anyhow::Result<Vec<String>> {
        let comments = self.keeper.host.comments(change).await?;
        let of_tenir = comments.into_iter().filter(|c| c.author == BOT);
        let bodies = of_tenir.map(|c| c.body);
        Ok(bodies.filter(|body| !asks_again(body)).collect())
    }

    /// `tenir accept` in the person's name. What the gate leaves to ops is
    /// approved in theirs.
    async fn accept(&self, change: &ChangeRef, source: &str) -> anyhow::Result<()> {
        let workload = format!("{TEAM}/{MODEL}");
        let local = self.dir.path().display().to_string();
        let number = change.number.to_string();
        let accept = [
            "accept", &workload, "--pull", &number, "--local", &local, "--as", PERSON,
        ];
        let is_accepted = || -> anyhow::Result<bool> {
            let record = self.record()?;
            let file = record.files.get(&path()).map(Vec::as_slice);
            Ok(String::from_utf8_lossy(file.unwrap_or_default()).contains(source))
        };
        let mut said = tenir(&accept);
        self.trace.say(format!("ACCEPTED: {}", told(&said)));
        if !is_accepted()? {
            self.keeper.host.approve(change, OPS)?;
            said = tenir(&accept);
            self.trace
                .say(format!("ACCEPTED, once ops approved: {}", told(&said)));
        }
        said?;
        ensure!(is_accepted()?, "main does not ask for {source}");
        model::again("publishing the record", || async {
            record::publish(&self.bare, self.cluster)
        })
        .await
    }

    /// Waits until another version is on the platform beside `older`.
    async fn is_tried(&mut self, older: &ModelVersion) -> anyhow::Result<ModelVersion> {
        let began = Instant::now();
        loop {
            let model = self.placed()?;
            if let [first, tried] = &model.versions[..] {
                ensure!(first.id == older.id, "{:?}", versions_of(&model));
                return Ok(tried.clone());
            }
            self.tick().await?;
            ensure!(
                began.elapsed() < STEP,
                "within {} s no other version was placed; {}",
                STEP.as_secs(),
                self.saw()
            );
        }
    }

    /// Follows a version from its files to a proof that runs. The one that
    /// serves holds its GPUs alone until the files are there.
    async fn is_proven(
        &mut self,
        version: &ModelVersion,
        steps: &[Vec<String>],
    ) -> anyhow::Result<()> {
        let [fetched, started] = steps else {
            bail!("a version is fetched, and then started");
        };
        ensure!(
            self.versions == *fetched,
            "the new version was to be fetched first, and the platform has {:?}",
            self.versions
        );
        let gpus = gpus_held(&all_pods(self.cluster)?);
        ensure!(
            gpus == u64::from(COPIES),
            "{gpus} GPUs are held while the files of the new version are fetched"
        );
        self.moves_to(started, STEP).await?;
        let limit = minutes(15);
        if let Err(e) = self.says_so(PROVES, limit).await {
            let asked = self.cluster.kubectl(&["describe", "nodes"]);
            self.trace.seen("nodes.txt", &asked.unwrap_or_default());
            return Err(e.context("the new version was not proven"));
        }
        let model = self.placed()?;
        let job = proof::parts(&model, version).swap_remove(0);
        proof::sends(self.cluster, &self.namespace, &job, minutes(8))
            .await
            .context("the proof has no room, or cannot start")?;
        self.trace.say(format!(
            "CHECKED: {} is being proven by {job}, beside {} that serves, and no caller had an answer of it",
            version.id, model.versions[0].id
        ));
        self.reads()
    }

    /// Ticks until the platform has these versions, and none in between.
    async fn moves_to(&mut self, step: &[String], limit: Duration) -> anyhow::Result<()> {
        let (began, from) = (Instant::now(), self.versions.clone());
        while self.versions != step {
            ensure!(
                self.versions == from,
                "after {from:?} the platform was to have {step:?}, and has {:?}",
                self.versions
            );
            ensure!(
                began.elapsed() < limit,
                "within {} s the platform did not go from {from:?} to {step:?}; {}",
                limit.as_secs(),
                self.saw()
            );
            self.tick().await?;
        }
        Ok(())
    }

    /// Holds the callers' answers to the record: once every pod of the door has
    /// the routes, who answers is as the weights say, by the answers alone. The
    /// keeper stands still meanwhile, so the record does.
    async fn shared(&mut self, older: &ModelVersion, newer: &ModelVersion) -> anyhow::Result<()> {
        let served = self.served()?;
        model::door_holds(self.cluster, self.trace, &served.routes).await?;
        let from = self.asking.now()?;
        let versions = served.model.versions.iter();
        let both = versions.filter(|v| v.weight > 0).count() > 1;
        let wanted = if both { SHARED } else { ALL_OF_ONE };
        let began = Instant::now();
        let by = loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            self.asking.look()?;
            let by = self.asking.answers_since(from);
            if by.values().sum::<usize>() >= wanted {
                break by;
            }
            ensure!(
                began.elapsed() < minutes(8),
                "in {} s the caller had {by:?} of {wanted} answers",
                began.elapsed().as_secs()
            );
        };
        let all: usize = by.values().sum();
        for version in [older, newer] {
            let placed = served.model.versions.iter().find(|v| v.id == version.id);
            let weight = placed.map_or(0, |v| v.weight);
            let name = version_name(&served.model, version);
            let had = by.get(&name).copied().unwrap_or_default();
            ensure!(
                is_share(had, all, weight),
                "the record gives {name} {weight} of 100 calls, and it answered {had} of {all}: {by:?}"
            );
            self.trace.say(format!(
                "CHECKED: {name} is to have {weight} of 100 calls, and gave {had} of the last {all} answers, as those say themselves"
            ));
        }
        Ok(())
    }

    /// Ticks until nothing of a version is on the cluster.
    async fn gone(&mut self, version: &ModelVersion, what: &str) -> anyhow::Result<()> {
        let name = self.name_of(version)?;
        let began = Instant::now();
        loop {
            let mut left: Vec<String> = self.objects(&name)?.into_keys().collect();
            let its = format!("{}/{name}-", self.namespace);
            let pods = pods(self.cluster)?.into_keys();
            left.extend(pods.filter(|pod| pod.starts_with(&its)));
            if left.is_empty() {
                self.trace.say(format!(
                    "CHECKED: nothing of {what} is on the cluster, {} s after the platform had it no longer",
                    began.elapsed().as_secs()
                ));
                return Ok(());
            }
            ensure!(
                began.elapsed() < STEP,
                "after {} s there is still of {what}: {left:?}",
                STEP.as_secs()
            );
            self.tick().await?;
        }
    }

    /// Waits until Argo CD holds main as it is now, and the door's pods have
    /// its routes.
    async fn settles(&self) -> anyhow::Result<()> {
        let bare = self.bare.display().to_string();
        let head = command("git", &["-C", &bare, "rev-parse", "main"])?;
        settled(self.cluster, &head, &APPLICATIONS, STEP).await?;
        model::door_holds(self.cluster, self.trace, &self.served()?.routes).await
    }

    /// The objects of a version by their names, with what changes when somebody
    /// makes one anew or asks something else of it.
    fn objects(&self, version: &str) -> anyhow::Result<BTreeMap<String, String>> {
        const KINDS: &str = "jobs,deployments,statefulsets,services,configmaps,secrets,serviceaccounts,networkpolicies,poddisruptionbudgets,llminferenceservices.serving.kserve.io,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai";
        // Of a Secret only its name is read.
        let kinds = KINDS.replace("secrets,", "");
        let of = ["-n", &self.namespace, "get"];
        let list = self
            .cluster
            .kubectl(&[&of[..], &[&kinds, "-o", "json"]].concat())?;
        let mut objects = objects_of(&serde_json::from_str(&list)?);
        let secrets = self
            .cluster
            .kubectl(&[&of[..], &["secrets", "-o", "name"]].concat())?;
        for secret in secrets.lines() {
            objects.insert(format!("Secret {secret}"), "there".to_owned());
        }
        objects.retain(|name, _| name.contains(version));
        Ok(objects)
    }

    /// Every file in the model's volume, with its owner, size and time.
    fn on_the_volume(&self) -> anyhow::Result<BTreeMap<String, String>> {
        let node =
            self.cluster
                .kubectl(&["get", "nodes", "-o", "jsonpath={.items[0].metadata.name}"])?;
        let print = ["-type", "f", "-printf", "%P %U:%G %s bytes %T@\\n"];
        let find = ["exec", node.trim(), "find", ON_THE_NODE];
        let seen = command("docker", &[&find[..], &print].concat())?;
        self.trace.seen("files-on-the-node.txt", &seen);
        let files = seen.lines().filter_map(|line| line.split_once(' '));
        Ok(files
            .map(|(path, is)| (path.to_owned(), is.to_owned()))
            .collect())
    }

    /// The files of a checkpoint in the model's volume.
    fn files_in(&self, source: &str) -> anyhow::Result<BTreeMap<String, String>> {
        let folder = folder(source)?;
        let mut files = self.on_the_volume()?;
        files.retain(|path, _| path.starts_with(&folder));
        Ok(files)
    }

    /// Every decision about the model, open or not.
    fn decisions(&self, record: &Snapshot) -> Vec<(String, tenir_record::decision::Decision)> {
        let about = format!("{TEAM}/{MODEL}");
        let all = record.decisions.iter();
        all.filter(|(_, d)| d.about.as_ref().is_some_and(|of| of.to_string() == about))
            .map(|(id, decision)| (id.to_string(), decision.clone()))
            .collect()
    }

    /// An entry of the changelog, printed as it is written.
    fn entry(&self, record: &Snapshot, id: &str) -> anyhow::Result<ChangelogEntry> {
        let path = format!("changelog/{}/{id}.yaml", lab());
        let text = record.files.get(&path);
        let text = String::from_utf8_lossy(text.with_context(|| format!("main has no {path}"))?);
        self.trace.seen(&format!("{id}.yaml"), &text);
        self.trace.say(format!("THE CHANGELOG, {path}:\n{text}"));
        let of = (lab(), id.parse().map_err(anyhow::Error::msg)?);
        let entry = record.changelog.get(&of);
        entry
            .cloned()
            .with_context(|| format!("{path} is no entry"))
    }

    /// The files that the volume holds at the end: those of the version that
    /// serves have to be there, and those of the old one may.
    fn tells_the_files(&self) -> anyhow::Result<()> {
        let (old, new) = (self.files_in(SERVES)?, self.files_in(PASSES)?);
        ensure!(
            !new.is_empty(),
            "the files of the version that serves are not on the volume"
        );
        self.trace.say(format!(
            "THE VOLUME has {} files of the version that serves, and {} of the old one, which the model's next fetch removes",
            new.len(),
            old.len()
        ));
        Ok(())
    }

    /// Ends the scenario with what was wrong and stopped nothing.
    fn nothing_is_open(&self) -> anyhow::Result<()> {
        ensure!(
            self.faults.is_empty(),
            "everything else held, and this did not: {}",
            self.faults.join("; ")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use k8s_openapi::api::batch::v1::Job;
    use serde_json::json;
    use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
    use tenir_keeper::model::reads::{Found, Reading, Reads, Wanted};
    use tenir_keeper::model::{CacheType, Checkpoint, Kept, KvCache};
    use tenir_keeper::{GitDir, Keeper};
    use tenir_packs::Index;
    use tenir_record::Name;
    use tenir_record::model::Step;

    use super::*;
    use crate::scenarios::model::written::standins::{Applies, Nothing, Passes, inputs};
    use crate::scenarios::model::written::{platform, with};

    /// What the keeper's own tests hold: each sentence of a version that
    /// misses, of one that takes over by steps, and of one that did.
    const A_MISS: &str = include_str!(
        "../../../crates/tenir-keeper/tests/beside/snapshots/prove_model__beside__a_version_that_misses_goes_and_what_serves_stays.snap"
    );
    const BY_STEPS: &str = include_str!(
        "../../../crates/tenir-keeper/tests/beside/snapshots/prove_model__beside__the_callers_follow_the_copies_that_are_ready.snap"
    );
    const TOOK_OVER: &str = include_str!(
        "../../../crates/tenir-keeper/tests/beside/snapshots/prove_model__beside__another_version_takes_over_from_the_one_that_serves.snap"
    );
    const WENT_BACK: &str = include_str!(
        "../../../crates/tenir-keeper/tests/beside/snapshots/prove_model__beside__held__a_class_that_does_worse_sends_the_callers_back.snap"
    );
    const CARDS: &str = include_str!(
        "../../../crates/tenir-keeper/src/model/tests/snapshots/tenir_keeper__model__tests__declared__a_change_of_an_accepted_model.snap"
    );

    fn lines(said: &str) -> Vec<String> {
        // What stands before the second line of dashes is about the snapshot.
        let said = said.splitn(3, "---\n").last().expect("a snapshot");
        said.split("\n\n")
            .map(|line| line.trim().to_owned())
            .collect()
    }

    /// The sentences that the scenario waits for are the product's, in the
    /// order of the product.
    #[test]
    fn each_sentence_is_the_products() {
        let none: Vec<&str> = Vec::new();
        let miss = [PLACES, STARTS, PROVES, MISSES, ASKS];
        assert_eq!(unread(&miss, &lines(A_MISS)), none);
        let switch = [PLACES, STARTS, PROVES, KEEPS, SHARES];
        assert_eq!(unread(&switch, &lines(BY_STEPS)), none);
        assert_eq!(unread(&[PROVES, KEEPS, HOLDS], &lines(TOOK_OVER)), none);
        let back = [HOLDS, WORSE, RETURNED, ASKS_AFTER];
        assert_eq!(unread(&back, &lines(WENT_BACK)), none);
        for line in lines(TOOK_OVER).iter().chain(&lines(WENT_BACK)) {
            let holds = says(HOLDS, line);
            assert_eq!(held_until(line), holds.then_some("<time>"), "{line}");
        }
        for line in lines(BY_STEPS).iter().chain(&lines(TOOK_OVER)) {
            let mut never = NEVER.iter().chain(&NOT_YET);
            assert!(!never.any(|words| line.contains(words)), "{line}");
            let of_it = OF_A_SWITCH.iter().any(|words| line.contains(words));
            let is_status = line.starts_with("serves its callers");
            // Without a switch it says what serves, and on how many copies.
            let ends = [
                "and does so by itself",
                "of a version does",
                "that number stays",
            ];
            let is_over = ends.iter().any(|end| line.ends_with(end));
            assert_eq!(of_it, is_status && !is_over, "{line}");
        }
    }

    #[test]
    fn a_sentence_that_is_missing_or_out_of_turn_is_named() {
        let said = lines(A_MISS);
        assert_eq!(unread(&[KEEPS], &said), [KEEPS]);
        let first = said.iter().position(|line| says(ASKS, line)).unwrap();
        let until = &said[..=first];
        assert_eq!(unread(&[MISSES, STARTS], until), [STARTS]);
        assert_eq!(unread(&[PLACES, KEEPS, ASKS], until), [KEEPS]);
        assert_eq!(first_token(&said[first]), Some(205.5));
        assert_eq!(first_token("nothing was measured"), None);
    }

    #[test]
    fn the_rows_of_the_card_are_the_products() {
        // That one serves on one copy, and this one on two.
        let cards = CARDS.replace(
            "on 1 nvidia-h100-80gb more until",
            "on 1 simulated more. Then both run on as many copies as the calls need until",
        );
        for row in ON_THE_CARD {
            assert!(cards.lines().any(|line| line == row), "{row}");
        }
        assert!(cards.contains(", or it waits"));
    }

    #[test]
    fn the_pull_requests_are_the_products() {
        let said = BY_STEPS.replace("growth/answers", &format!("{TEAM}/{MODEL}"));
        let mut opened = said.lines();
        for title in titles("<older>", "<newer>") {
            assert!(opened.any(|line| line == title), "{title}");
        }
        let said = WENT_BACK.replace("growth/answers", &format!("{TEAM}/{MODEL}"));
        let mut opened = said.lines();
        for title in titles_back("<older>", "<newer>") {
            assert!(opened.any(|line| line == title), "{title}");
        }
    }

    /// The width that makes the stand-in slow, and how slow: past the promise.
    #[test]
    fn the_slow_checkpoint_is_slow_in_the_stand_in() {
        let vllm = include_str!("../../cluster/models-engine/vllm");
        let (of, _) = SLOW.trim_start_matches("hf://").split_once(':').unwrap();
        assert!(vllm.contains(&format!("# {of} alone of")));
        let slow = format!("slow=(--time-to-first-token {}s)\n", SLOW_FIRST / 1_000.0);
        assert!(vllm.contains(&slow), "{slow}");
        assert!(file(SLOW).contains("ttft: 1s,"));
    }

    fn packs() -> Index {
        Index::builtin().expect("the packs")
    }

    fn serving() -> (Files, PlacedModel) {
        let files = record_files().unwrap();
        let model = placed(&files, ModelPhase::Serving, 100).unwrap();
        (files, model)
    }

    /// Another version beside the first, as Tenir places one.
    fn tried(model: &PlacedModel, source: &str) -> PlacedModel {
        let mut newer = model.versions[0].clone();
        newer.source = source.parse().unwrap();
        (newer.replicas, newer.weight) = (1, 0);
        newer.phase = ModelPhase::Fetching;
        newer.id = newer.computed_id();
        let mut model = model.clone();
        model.versions.push(newer);
        model
    }

    /// The steps that the scenario holds the platform to are those that the
    /// product's own steps lead through.
    #[test]
    fn the_steps_are_the_products() {
        let (_, model) = serving();
        let mut model = tried(&model, PASSES);
        let (older, newer) = (model.versions[0].id.clone(), model.versions[1].id.clone());
        let steps = steps(&older, &newer);
        assert_eq!(versions_of(&model), steps[0]);
        model.versions[1].phase = ModelPhase::Proving;
        assert_eq!(versions_of(&model), steps[1]);
        let mut made = Vec::new();
        for step in &steps[2..] {
            let (what, next) = model.next_step().expect("a step");
            assert_eq!(versions_of(&next), *step);
            // It is made once every copy of the newer version is ready.
            let title = &titles(&older, &newer)[made.len() + 2];
            let waits = waits_for(title, &model);
            assert_eq!(waits, Some(&model.versions[1]), "{title}");
            // And only once its proof passed, and with the copies it needs.
            let has = next.versions.get(1).map_or(0, |v| v.replicas as usize);
            assert!(may_be(&next, has, true).is_ok(), "{step:?}");
            let opened = next.versions.get(1).is_some();
            assert_eq!(may_be(&next, has, false).is_err(), opened, "{step:?}");
            assert_eq!(may_be(&next, 0, true).is_err(), opened, "{step:?}");
            made.push(what);
            model = next;
        }
        assert_eq!(made, [Step::Opens, Step::Grows, Step::Shifts, Step::Ends]);
        assert!(model.next_step().is_none());
        // Its copies follow its callers then, and are fixed before the next one.
        let mut scaled = model.clone();
        scaled.versions[0].replicas = MOST;
        scaled.scaling = Some(tenir_record::model::ModelScaling {
            least: COPIES,
            calls_per_copy: 12,
        });
        assert_eq!(versions_of(&scaled), follows(&newer));
        assert_eq!(scaled.fixed_at(COPIES), Some(model));
        let next = steps_of_a_scaled_one(&newer, "x");
        assert_eq!(next[0][0], follows(&newer)[0]);
        assert_eq!(next[2..], super::steps(&newer, "x")[1..]);
    }

    /// So are those by which the callers go back, and the first waits for every
    /// copy of the version that they go back to.
    #[test]
    fn the_steps_back_are_the_products() {
        let (_, model) = serving();
        let mut model = tried(&model, PASSES);
        model.versions[1].phase = ModelPhase::Proving;
        while model.versions[0].phase == ModelPhase::Serving {
            model = model.next_step().expect("a step").1;
        }
        let (older, newer) = (model.versions[0].id.clone(), model.versions[1].id.clone());
        let (steps, titles) = (steps_back(&older, &newer), titles_back(&older, &newer));
        assert_eq!(waits_for(&titles[0], &model), Some(&model.versions[0]));
        let back = model.taken_back().expect("the way back");
        assert_eq!(versions_of(&back), steps[0]);
        assert!(may_be(&back, 0, true).is_ok());
        assert_eq!(waits_for(&titles[1], &back), None);
        let (what, last) = back.next_step().expect("a step");
        assert_eq!((what, versions_of(&last)), (Step::Clears, steps[1].clone()));
    }

    /// A version that is tried gets no call, and what is opened for it before
    /// its callers move waits for no copy.
    #[test]
    fn a_version_that_is_tried_gets_no_call() {
        let (_, model) = serving();
        let mut model = tried(&model, SLOW);
        let titles = titles(&model.versions[0].id, &model.versions[1].id);
        for title in &titles[..2] {
            assert_eq!(waits_for(title, &model), None, "{title}");
        }
        assert!(may_be(&model, 0, false).is_ok());
        (model.versions[0].weight, model.versions[1].weight) = (99, 1);
        let said = may_be(&model, 1, false).unwrap_err().to_string();
        assert!(said.starts_with("no call may reach "), "{said}");
        model.versions[0].weight = 100;
        assert!(may_be(&model, 1, true).is_err(), "101 of 100 calls");
        assert!(answers("a".into(), &SLOW.parse().unwrap()).is_err());
    }

    #[test]
    fn a_version_gets_what_its_ready_copies_carry() {
        let of = [(0, 0), (1, 50), (2, 100), (3, 100)];
        for (ready, calls) in of {
            assert_eq!(carried(ready, 2), calls, "{ready} copies");
        }
        assert_eq!((carried(1, 3), carried(2, 3)), (33, 66));
    }

    /// Hugging Face, with the two sizes of the checkpoints of this scenario.
    struct Hub;

    impl Reads for Hub {
        fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
            let slow = SLOW.contains(&wanted.model);
            let (layers, heads, kv_heads, bytes) = if slow {
                (32, 15, 5, 723_674_912)
            } else {
                (30, 9, 3, 269_060_552)
            };
            let kept = vec![Kept {
                layers,
                heads: kv_heads,
                head_bytes: 256,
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
                        weights_bytes: bytes,
                        least_weights_bytes: bytes,
                        stored_bytes: bytes,
                        architecture: "LlamaForCausalLM".into(),
                        layer_types: Vec::new(),
                        heads,
                        kv_heads,
                        head_dim: 64,
                        longest_context: 8_192,
                        mtp_layers: 0,
                        quantization: None,
                        kv: KvCache {
                            of_layers: layers,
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

    /// The cluster, which has the servers of this version and no Job.
    struct Ready(String);

    impl OnCluster for Ready {
        fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
            Box::pin(async { Ok(Fetches::default()) })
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
        fn server<'a>(&'a self, _: &'a Name, name: &'a str, _: u32) -> Answer<'a, Server> {
            let found = if name == self.0 {
                Server::Ready
            } else {
                Server::Starting(Box::default())
            };
            Box::pin(async { Ok(found) })
        }
    }

    /// The keeper that starts beside the first version has nothing to change,
    /// and once the file asks for another one, it opens the pull request that
    /// the scenario waits for: there are GPUs for both, and room for the files.
    #[tokio::test]
    async fn the_keeper_begins_where_the_scenario_leaves_it() {
        for source in [None, Some(SLOW), Some(PASSES)] {
            let (mut files, model) = serving();
            let (packs, inputs) = (packs(), inputs());
            let newer = tried(&model, source.unwrap_or(SERVES)).versions.remove(1);
            let serves = version_name(&model, &model.versions[0]);
            let whole = platform(&files, &packs, &inputs, true, vec![model]).unwrap();
            if let Some(source) = source {
                files.insert(path(), Some(file(source).into_bytes()));
            }
            let last = with(&files, &packs, &whole).unwrap();
            let Record { host, dir: _dir } = Record::create(&last).unwrap();
            let bare = host.repository().to_owned();
            let keeper = Keeper::new(lab(), host, GitDir(bare), packs)
                .with(Applies, Passes, inputs)
                .with_for_models(Arc::new(Nothing))
                .with_checkpoints(Arc::new(Hub))
                .with_models_on(Arc::new(Ready(serves)));
            let mut opened = Vec::new();
            for _ in 0..3 {
                match keeper.tick().await {
                    Status::Opened { title, .. } => opened.push(title),
                    Status::Idle { .. } if source.is_none() => {}
                    other if source.is_none() || opened.is_empty() => panic!("{other:?}"),
                    _ => {}
                }
            }
            let title = titles("", &newer.id)[0].clone();
            let wanted = source.map(|_| title);
            assert_eq!(opened, Vec::from_iter(wanted), "{source:?}");
        }
    }

    /// What names a version, and what of it may stay.
    #[test]
    fn only_the_history_may_name_a_version_that_is_gone() {
        let (files, model) = serving();
        let whole = platform(&files, &packs(), &inputs(), true, vec![model.clone()]).unwrap();
        let mut record = snapshot(&with(&files, &packs(), &whole).unwrap()).unwrap();
        let id = &model.versions[0].id;
        assert!(!files_of(&record, id).is_empty());
        let names = naming(&record, id);
        assert!(
            names.contains(&format!("platform/{}/platform.yaml", lab())),
            "{names:?}"
        );
        assert!(names.len() > files_of(&record, id).len());
        record.files.retain(|path, _| !names.contains(path));
        let told = format!("changelog/{}/prove-{id}-1.yaml", lab());
        record.files.insert(told, id.clone().into_bytes());
        assert_eq!(naming(&record, id), Vec::<String>::new());
    }

    /// Whatever moves of the version that serves is named.
    #[test]
    fn whatever_moves_of_the_version_that_serves_is_named() {
        let still = |uid: &str, size: &str, routes: &str| Still {
            placed: vec!["a of 2 copies".into()],
            objects: objects_of(&json!({ "items": [
                { "kind": "Service", "metadata": { "name": "answers-a-pods", "namespace": "n", "uid": uid, "generation": 1 } },
            ] })),
            pods: BTreeMap::new(),
            record: BTreeMap::new(),
            files: [("e2c3/model.safetensors".to_owned(), size.to_owned())].into(),
            routes: routes.into(),
        };
        let before = still("1", "9 bytes", "r");
        assert!(before.differs(&still("1", "9 bytes", "r")).is_empty());
        let moved = before.differs(&still("2", "8 bytes", "q"));
        assert_eq!(moved.len(), 3, "{moved:?}");
        assert!(moved[0].starts_with("Service n/answers-a-pods was"));
        assert!(moved[1].starts_with("on the volume e2c3/model.safetensors was"));
        assert_eq!(moved[2], "the door had the routes r and has q");
        let mut fewer = still("1", "9 bytes", "r");
        fewer.placed[0] = "a of 1 copies".into();
        assert_eq!(before.differs(&fewer).len(), 1);
    }
}
