// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team gives wrong, one after another, beside a model that serves.
//!
//! One model of the team serves, and its caller asks it all the time, from
//! before the first bad declaration until after the last. Beside it a person of
//! the team declares, with `tenir declare --model`:
//!
//! 1. a checkpoint that does not fit the GPUs of the charter ([`TOO_LARGE`]);
//! 2. a revision that does not exist ([`NO_REVISION`]);
//! 3. a repository that does not exist ([`NO_REPOSITORY`]);
//! 4. weights that are not safetensors ([`PICKLED`]);
//! 5. a checkpoint that needs Python files of its own ([`OWN_CODE`]);
//! 6. a gated repository, while the Secret that the charter names for the
//!    token is not there ([`NO_TOKEN`]), and then while it holds one that is
//!    not accepted ([`TOKEN_REFUSED`]);
//! 7. a model that fits, while the team's share has no GPU left: no refusal
//!    but a card, which says who can do what ([`MAY_USE`], [`NEEDS_OPS`]).
//!
//! For each the scenario holds what the person reads to the whole sentence, on
//! the pull request and in `tenir status`; the command itself says only where
//! the pull request is. Then nothing of it is on the cluster or on the
//! platform, and the model that serves has the same pods, objects and routes.
//!
//! Two of them are mended and get their card: the revision, in the file, by
//! the person who declared it; and the token, in its Secret, by ops, after
//! which Tenir looks again by itself.
//!
//! At the end every request of the caller has been answered, to its last
//! token, and none of them late ([`LATE`]).
//!
//! What stands in for something else:
//!
//! - Hugging Face is the stand-in of [`crate::standin_hub`], with repositories
//!   that are made up. Tenir asks it as it asks the real one. For that the
//!   scenario runs in a process of its own, whose environment names a proxy
//!   and one more authority to trust. It needs Linux.
//! - The model that serves is placed as `model-served` places its own: the
//!   scenario writes `platform.yaml`, with the components that the keeper's
//!   own plan has, and no keeper runs until the model serves. So nothing
//!   proved it, and its status says that there is no proof.
//! - The Git host, the gate, the keeper's process, ops and the simulated
//!   server are as in `model-first`.
//!
//! What is not shown: too little traffic to judge a model by. The one model
//! that serves here is asked all the time, and a judgment is of a full hour.
//! The keeper's own tests have it (`a_model_is_kept_by_what_its_callers_get`
//! in `crates/tenir-keeper/tests/prove_model.rs`).
//!
//! As `model-first`, it needs a checkout that `suite/cluster/models-on.sh` has
//! changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::for_models::{Seen, Served as InTheCluster, There};
use tenir_cluster::{Reader, Scope};
use tenir_githost::{ChangeStatus, Files, GitHost};
use tenir_keeper::Status;
use tenir_keeper::execute::platform_files;
use tenir_keeper::model::reads::TOKEN_KEY;
use tenir_keeper::plan::{ForModels, Inputs, Issuer, plan};
use tenir_keeper::state::Shared;
use tenir_packs::Index;
use tenir_packs::render::model_door;
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::platform::{Platform, PlatformKind};
use tenir_record::{Snapshot, Version};

use super::{
    BOT, CHARTER, CLASS, FOR_MODELS, NOT_FOR_MODELS, OPS, PERSON, TEAM, TRAFFIC, declaration,
    keeper_on, one_line, present, runs, shared_with, state_and_because,
};
use crate::cluster::{Cluster, wait_until};
use crate::keeper::tick_once;
use crate::record::Record;
use crate::scenarios::common::{self, ArgoImages, SuiteKeeper, lab};
use crate::scenarios::model::argo::{APPLICATIONS, settled};
use crate::scenarios::model::caller::{Caller, Times};
use crate::scenarios::model::heard::{IN_A_ROW, Refusals, is_forbidden};
use crate::scenarios::model::watch::{Load, Pod, Trace, pods, watched};
use crate::scenarios::model::words::asks_again;
use crate::scenarios::model::{self, APPLY, Callers, Served, minutes};
use crate::scenarios::model_served::{claim, placed};
use crate::scenarios::task::{endpoints, tenir};
use crate::standin_hub::{self as hub, StandIn};
use crate::{images, packs as suite_packs};

const NAME: &str = "model-refused";
/// Set in the process that has the stand-in's environment.
const INSIDE: &str = "TENIR_SUITE_MODEL_REFUSED";

/// The model that serves, as `fixtures/records/model-served` has it.
const SERVES: &str = "support-assistant";
/// It may hold the team's whole share, so none is left for another model.
const HOLDS: (&str, &str) = (
    "allocation: { gpus: { simulated: 1 } }",
    "allocation: { gpus: { simulated: 2 } }",
);

/// The state of every declaration here, since nobody accepts one.
const PROPOSED: &str = "proposed";

/// The Secret that the charter names for the token.
const SECRET: &str = "hf-token";
/// A token that the hub does not take.
const EXPIRED: &str = "of-an-account-that-is-gone";

/// How many questions the caller asks in one run of its pod's shell.
const AT_ONCE: usize = 5;

/// The most seconds that one answer may take, and that may pass from the end
/// of one to the end of the next. On the suite's runner an answer takes 0.6
/// and they end about 1.1 apart. A runner that is busy for a few seconds stays
/// well within this, and a caller who waits longer was left alone.
const LATE: f64 = 10.0;

/// How long Tenir may take to answer a pull request, and to look again by
/// itself: it waits longer each time that nothing changed.
const ANSWERS: Duration = Duration::from_secs(4 * 60);
const LOOKS_AGAIN: Duration = Duration::from_secs(10 * 60);

/// How long the keeper waits between two looks when nothing moves.
const PAUSE: Duration = Duration::from_secs(1);

/// What a sentence for a team has no place for: an engine's flag, an object of
/// Kubernetes, or where a program broke.
const NOT_FOR_A_TEAM: [&str; 10] = [
    " --",
    "LLMInferenceService",
    "InferencePool",
    "Deployment",
    "PersistentVolumeClaim",
    "kubectl",
    "Traceback",
    "panicked",
    "stack backtrace",
    "x-error-",
];

/// A declaration that Tenir cannot serve, and every word that it says of it.
struct Refused {
    name: &'static str,
    /// The repository and the revision.
    at: (&'static str, &'static str),
    /// Why, and what to do next, as the status has it. The comment begins with
    /// it too.
    sentence: &'static str,
    /// What the comment adds to it.
    more: Option<&'static str>,
    /// What Tenir does next, in the comment.
    next: &'static str,
}

const TOO_LARGE: Refused = Refused {
    name: "too-large",
    at: (hub::TOO_LARGE, "main"),
    sentence: "`made-up/too-large` needs about 166.3 GiB of GPU memory, an estimate, to serve requests of 2,048 tokens, and the GPUs that it can use on one node give it 88.3 GiB. Choose a smaller or more compressed version of the model, or ask ops for GPUs with more memory or for more of them on one node",
    more: Some("Of the GPUs it may have here, `simulated` holds the most, with 4 on a node."),
    next: ONE_OF_THESE,
};
const NO_REVISION: Refused = Refused {
    name: "no-revision",
    at: (hub::SMALL, "no-such-revision"),
    sentence: "`made-up/small` has no revision `no-such-revision` on Hugging Face; use a branch, a tag or a full commit from the model's page",
    more: None,
    next: THE_FILE,
};
const NO_REPOSITORY: Refused = Refused {
    name: "no-repository",
    at: (hub::NOT_THERE, "main"),
    sentence: "Hugging Face shows Tenir no model `made-up/not-there`: either it does not exist, or it is private and the Secret `hf-token`, which the charter names for the token to see it with, is not in `tenir-system`; correct `model.source` in this pull request, or, if it is right and the model is private, ask ops to make the Secret, with the token under `HF_TOKEN`",
    more: None,
    next: ONE_OF_THESE,
};
const PICKLED: Refused = Refused {
    name: "pickled",
    at: (hub::PICKLED, "main"),
    sentence: "`made-up/pickled` has its weights in `pytorch_model.bin`, and Tenir serves only weights in safetensors files, which cannot hold code; choose a version of the model that has `.safetensors` files, or convert it to one",
    more: None,
    next: ONE_OF_THESE,
};
const OWN_CODE: Refused = Refused {
    name: "own-code",
    at: (hub::OWN_CODE, "main"),
    sentence: "`made-up/own-code` loads only with Python code from its own repository, for its architecture `MadeUpForCausalLM`, and Tenir runs no code that comes with a model; choose a model that loads without it",
    more: None,
    next: THE_FILE,
};
const NO_TOKEN: Refused = Refused {
    name: "gated",
    at: (hub::GATED, "main"),
    sentence: "`made-up/gated` is open only to accounts that were given access, and the Secret `hf-token`, which the charter names for the token of such an account, is not in `tenir-system`; ask for access on the model's page, and ask ops to make the Secret, with the token under `HF_TOKEN`",
    more: None,
    next: ELSEWHERE,
};
/// The same pull request, once the Secret is there.
const TOKEN_REFUSED: Refused = Refused {
    sentence: "Hugging Face does not accept the token that Tenir reads `made-up/gated` with, which may have expired; ask ops to give Tenir a new one",
    ..NO_TOKEN
};

const THE_FILE: &str = "Change the file in this pull request, and Tenir looks again.";
const ELSEWHERE: &str =
    "Tenir looks again by itself once that is done: there is nothing to push here.";
const ONE_OF_THESE: &str = "Tenir looks again by itself once one of these is done.";

/// Each reason that the files alone give, in this order. [`NO_REVISION`] and
/// [`NO_TOKEN`] come after them, since those are mended.
const BY_ITS_FILES: [Refused; 4] = [TOO_LARGE, NO_REPOSITORY, PICKLED, OWN_CODE];

/// One that fits, while the team's other model may hold all of its GPUs, and
/// the two rows of its card that say so.
const ONE_MORE: (&str, &str) = ("one-more", hub::SMALL);
const MAY_USE: &str =
    "May use:         up to 1 simulated: 1 to serve; of support's 2, its other models leave none";
const NEEDS_OPS: &str = "Needs ops:       with support's other models it may hold 3 simulated, and the charter gives support's models 2 for all of them (allocations.support.gpus): none is left for this one, so ops can approve it in this pull request, or give support more in the charter; authority.allocation is ask";

impl Refused {
    fn source(&self) -> String {
        source(self.at.0, self.at.1)
    }

    /// The comment on the pull request, without its mark, which nobody sees.
    fn comment(&self) -> String {
        let mut letters = self.sentence.chars();
        let first = letters.next().map(char::to_uppercase);
        let sentence: String = first.into_iter().flatten().chain(letters).collect();
        let more = self.more.map(|more| format!(" {more}")).unwrap_or_default();
        format!("{sentence}.{more}\n\n{}", self.next)
    }

    /// What the status says of the pull request `number`.
    fn status(&self, number: u64) -> String {
        format!(
            "Tenir cannot serve it as #{number} declares it: {}",
            self.sentence
        )
    }
}

fn source(repository: &str, revision: &str) -> String {
    format!("hf://{repository}:{revision}")
}

/// A comment as a person reads it, without the mark at its end.
fn as_read(comment: &str) -> &str {
    let said = comment.rsplit_once("<!-- ").map_or(comment, |(s, _)| s);
    said.trim_end()
}

fn is_drafted(number: u64) -> String {
    format!("Tenir drafted it in #{number}; nobody has accepted it")
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    ensure!(
        tenir_charter::models::SERVED,
        "this checkout serves no models, as Tenir ships: run suite/cluster/models-on.sh before the suite is built"
    );
    if std::env::var_os(INSIDE).is_some() {
        return watched(cluster, NAME, async |trace, load| {
            scenario(cluster, trace, load).await
        })
        .await;
    }
    let argo = ["get", "namespace", "argocd", "--ignore-not-found", "-o"];
    ensure!(
        cluster
            .kubectl(&[&argo[..], &["name"]].concat())?
            .trim()
            .is_empty(),
        "this cluster has an Argo CD already, and {NAME} begins on an empty one: suite/cluster/down.sh, then suite/cluster/models-up.sh"
    );
    // A process cannot safely change its own environment, so the scenario runs
    // in another one, and the stand-in stays in this one.
    let hub = StandIn::start().await?;
    let environment = hub.environment(&cluster.work.join(format!("{NAME}.pem")))?;
    println!("  STAND-IN: Hugging Face is this process, with made-up repositories");
    let status = tokio::process::Command::new(std::env::current_exe()?)
        .arg(NAME)
        .envs(environment)
        .env(INSIDE, "1")
        .kill_on_drop(true)
        .status()
        .await?;
    let asked = hub.asked();
    let kept = cluster.work.join(NAME).join("hugging-face.txt");
    if let Err(e) = std::fs::write(&kept, asked.join("\n") + "\n") {
        println!("  could not keep {}: {e}", kept.display());
    }
    ensure!(
        status.success(),
        "the scenario, in its own process, ended with {status}: its FAILED line says why"
    );
    println!(
        "  CHECKED: Hugging Face was asked {} times, and it was the stand-in each time",
        hub.requests()
    );
    Ok(())
}

async fn scenario(cluster: &Cluster, trace: &Trace, load: &Load) -> anyhow::Result<()> {
    let serving = serve(cluster, trace).await?;

    trace.part("the caller, who asks all the time");
    let calls = Calls::start(cluster, &serving.model).await?;
    calls.goes_on(0).await?;
    let mut world = World::start(cluster, trace, serving).await?;
    world.at_rest().await?;
    let still = Still::now(cluster, &world.bare)?;
    trace.seen("still.txt", &format!("{still:#?}"));

    trace.part("declarations that Tenir cannot serve");
    for bad in &BY_ITS_FILES {
        let had = calls.answered();
        let change = world.refused(bad).await?;
        world.close(&change)?;
        world.nothing_moved(bad.name, &still, &calls, had).await?;
    }

    trace.part("a revision that does not exist, and then one that does");
    let had = calls.answered();
    let change = world.refused(&NO_REVISION).await?;
    let mended = source(NO_REVISION.at.0, "main");
    world.mend(&change, &NO_REVISION, &mended)?;
    let card = world.card(&change, NO_REVISION.name, 1).await?;
    names_the_checkpoint(&card, NO_REVISION.at.0)?;
    trace.say(format!(
        "CHECKED: {PERSON} wrote {mended} into the file, and the same pull request has its card"
    ));
    world.close(&change)?;
    let what = NO_REVISION.name;
    world.nothing_moved(what, &still, &calls, had).await?;

    trace.part("a gated model: no token, one that is refused, and one that is not");
    let had = calls.answered();
    let change = world.refused(&NO_TOKEN).await?;
    give_token(cluster, EXPIRED)?;
    trace.say(format!(
        "ops made the Secret {SECRET}, with a token that expired"
    ));
    let said = world.says(&change, 1, LOOKS_AGAIN).await?;
    world.is_refusal(&change, &TOKEN_REFUSED, &said).await?;
    give_token(cluster, hub::TOKEN)?;
    trace.say("ops put a token there that is accepted");
    let card = world.card(&change, NO_TOKEN.name, 2).await?;
    names_the_checkpoint(&card, NO_TOKEN.at.0)?;
    trace.say("CHECKED: Tenir looked again by itself, and the same pull request has its card");
    world.close(&change)?;
    let what = NO_TOKEN.name;
    world.nothing_moved(what, &still, &calls, had).await?;

    trace.part("one more model, with no GPU free");
    let had = calls.answered();
    let (name, repository) = ONE_MORE;
    let change = world.declare(name, &source(repository, "main")).await?;
    let card = world.card(&change, name, 0).await?;
    names_the_checkpoint(&card, repository)?;
    for row in [MAY_USE, NEEDS_OPS] {
        ensure!(
            card.lines().any(|line| line == row),
            "the card of {name} has no line \"{row}\":\n{card}"
        );
        trace.say(format!("CHECKED, on the card of {name}: {row}"));
    }
    world.close(&change)?;
    world.nothing_moved(name, &still, &calls, had).await?;

    trace.part("what the caller had");
    let line = world.state_of(SERVES);
    trace.say(format!(
        "STATUS of {SERVES}: {}",
        line.unwrap_or_default().1
    ));
    let routes = &world.serving.routes;
    model::door_holds(cluster, trace, routes).await?;
    let tally = calls.end()?;
    let (asked, answered) = (tally.asked, tally.answered);
    trace.say(format!(
        "CHECKED: from before the first bad declaration until after the last, the caller of {TEAM}/{SERVES} asked {asked} times and was answered {answered} times, each time with all its tokens. The slowest answer took {:.2} s, and the longest gap between two was {:.2} s; {LATE} s is the limit of both",
        tally.slowest, tally.gap
    ));
    load.told(trace, "the whole scenario", Duration::ZERO);
    Ok(())
}

/// The record and the model that serves.
struct Serving {
    record: Record,
    model: Served,
}

/// Brings the model up, in three commits that the scenario writes: the GitOps
/// engine and Tenir, what models run on, and the model, serving.
async fn serve(cluster: &Cluster, trace: &Trace) -> anyhow::Result<Serving> {
    trace.part("the images");
    suite_packs::simulated_engine(
        &std::env::var("TENIR_SUITE_ENGINE").context("TENIR_SUITE_ENGINE is not set")?,
    )?;
    suite_packs::without_the_keeper()?;
    let packs = common::packs()?;
    let files = common::charters_at_the_cluster_registry(record_files()?)?;
    let mirror = snapshot(&files)?;
    let mirror = mirror
        .charters
        .get(&lab())
        .and_then(|c| c.registry())
        .and_then(|r| r.mirror())
        .context("the charter names no mirror")?;
    images::copy_all(&tenir_packs::mirror::release_copies(
        &packs.without(&NOT_FOR_MODELS),
        mirror,
        true,
    ))?;

    trace.part("Tenir and Argo CD, from the record");
    let mut inputs = super::inputs()?;
    let first = platform(&files, &packs, &inputs, false, Vec::new())?;
    let first = with(&files, &packs, &first)?;
    trace.step("1-tenir");
    trace.keep(&first);
    let record = Record::create(&first)?;
    let publish = || async { record.publish(cluster) };
    let head = model::again("publishing the record", publish).await?;
    let charter = cluster.work.join(NAME).join("charter.yaml");
    let text = files.get(CHARTER).and_then(Option::as_ref);
    std::fs::write(&charter, text.context("the record has no charter")?)?;
    common::install_tenir_alone(
        cluster,
        &inputs.keeper_image,
        ArgoImages::Installed,
        Some(&charter),
    )?;
    settled(cluster, &head, &["tenir-system"], minutes(10)).await?;

    let step = async |name: &str, platform: &Platform, why: &str| -> anyhow::Result<String> {
        let files = with(&files, &packs, platform)?;
        trace.step(name);
        trace.keep(&files);
        record.commit(&files, why)?;
        model::again("publishing the record", publish).await
    };
    trace.part("what models run on");
    // The door trusts the issuer that the cluster names, as the keeper has it.
    let reader = cluster.keeper_reader().await?;
    let issuer = reader.service_account_issuer().await;
    inputs.issuer = Issuer::Read(issuer.map_err(anyhow::Error::msg)?);
    let whole = platform(&files, &packs, &inputs, true, Vec::new())?;
    let head = step("2-what-models-run-on", &whole, "Install what models need").await?;
    settled(cluster, &head, &APPLICATIONS, minutes(15)).await?;

    trace.part("the model, from its files to its callers");
    let model = placed(&files, ModelPhase::Serving, 100)?;
    let whole = platform(&files, &packs, &inputs, true, vec![model])?;
    let head = step("3-serving", &whole, "Serve the model support-assistant").await?;
    let served = Served::of(&whole, &packs, TEAM, SERVES, None)?;
    wait_until("the namespace of the team's models", minutes(5), || async {
        Ok(cluster
            .kubectl(&["get", "namespace", &served.namespace, "-o", "name"])
            .map(drop)
            .map_err(|e| format!("{e:#}")))
    })
    .await?;
    cluster.kubectl_with(&APPLY, Some(claim(&served.namespace).as_bytes()))?;
    wait_until(
        "the model reads Ready and its pods too",
        minutes(10),
        || async { Ok(model::ready(cluster, &served)) },
    )
    .await?;
    settled(cluster, &head, &APPLICATIONS, minutes(10)).await?;
    model::door_holds(cluster, trace, &served.routes).await?;
    trace.say(format!(
        "CHECKED: {TEAM}/{SERVES} serves, as {}",
        served.names()
    ));
    Ok(Serving {
        record,
        model: served,
    })
}

/// The record of `model-served`, whose model may hold the team's whole share,
/// with a class of volumes for models' files and a Secret for the token.
fn record_files() -> anyhow::Result<Files> {
    let mut files = super::record_files()?;
    let accepted = common::model_served_files()?.into_iter();
    files.extend(accepted.filter(|(path, _)| path.starts_with("workloads/")));
    let mut change = |path: &str, from: &str, to: &str| -> anyhow::Result<()> {
        let text = files.get(path).cloned().flatten();
        let text = String::from_utf8(text.with_context(|| format!("no {path}"))?)?;
        ensure!(text.contains(from), "{path} has no \"{from}\"");
        files.insert(path.to_owned(), Some(text.replace(from, to).into_bytes()));
        Ok(())
    };
    let class = format!("  storageClass: {CLASS}\n");
    change(CHARTER, &class, &format!("{class}  readSecret: {SECRET}\n"))?;
    let model = format!("workloads/{TEAM}/{SERVES}/workload.yaml");
    change(&model, HOLDS.0, HOLDS.1)?;
    Ok(files)
}

fn snapshot(files: &Files) -> anyhow::Result<Snapshot> {
    let (record, errors) = Snapshot::from_files(present(files));
    ensure!(errors.is_empty(), "the record: {errors:?}");
    Ok(record)
}

/// A cluster that has nothing yet of what models run on.
fn seen(default_storage_class: Option<String>) -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        keda: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class,
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: InTheCluster::Read(Vec::new()),
        scaled: InTheCluster::default(),
    }
}

/// The platform that the keeper plans for this record on a cluster that has
/// nothing yet, with or without what only models run on.
fn platform(
    files: &Files,
    packs: &Index,
    inputs: &Inputs,
    for_models: bool,
    models: Vec<PlacedModel>,
) -> anyhow::Result<Platform> {
    let seen = seen(inputs.default_storage_class.clone());
    let inputs = Inputs {
        for_models: Some(ForModels::Read(Box::new(seen))),
        ..inputs.clone()
    };
    let planned = plan(&snapshot(files)?, &lab(), packs, &inputs);
    ensure!(
        planned.blocked.is_empty() && planned.no_model.is_none(),
        "the plan holds something back: {:?}, {:?}",
        planned.blocked,
        planned.no_model
    );
    let components = planned.components.into_iter().map(|p| p.component);
    Ok(Platform {
        kind: PlatformKind::Platform,
        version: Version::V1alpha1,
        cluster: lab(),
        release: env!("CARGO_PKG_VERSION").to_owned(),
        build: None,
        components: components
            .filter(|c| for_models || !FOR_MODELS.contains(&c.name.as_str()))
            .collect(),
        workloads: Vec::new(),
        agents: Vec::new(),
        models,
        retired_models: Vec::new(),
        former_callers: Vec::new(),
    })
}

/// The record with this platform and everything that the keeper would commit
/// with it.
fn with(files: &Files, packs: &Index, platform: &Platform) -> anyhow::Result<Files> {
    let rendered = platform_files(&snapshot(files)?, &lab(), packs, platform);
    let mut files = files.clone();
    files.extend(rendered.map_err(anyhow::Error::msg)?);
    snapshot(&files)?;
    Ok(files)
}

/// Puts a token into the Secret that the charter names, as ops do.
fn give_token(cluster: &Cluster, token: &str) -> anyhow::Result<()> {
    let secret = json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": { "name": SECRET, "namespace": "tenir-system" },
        "stringData": { TOKEN_KEY: token },
    });
    cluster.kubectl_with(&APPLY, Some(secret.to_string().as_bytes()))?;
    Ok(())
}

/// Whether a card is of the commit that the repository is at.
fn names_the_checkpoint(card: &str, repository: &str) -> anyhow::Result<()> {
    let row = format!(
        "Serves:          {repository} from Hugging Face, at commit {}",
        hub::COMMIT
    );
    ensure!(
        card.lines().any(|line| line == row),
        "the card has no line \"{row}\":\n{card}"
    );
    Ok(())
}

/// The caller of the model that serves, which asks in a thread of its own.
struct Calls {
    stop: Arc<AtomicBool>,
    tally: Arc<Mutex<Tally>>,
    asks: Option<JoinHandle<()>>,
}

#[derive(Debug, Default, Clone)]
struct Tally {
    asked: usize,
    answered: usize,
    /// The seconds that the slowest answer took, and the most between the ends
    /// of two.
    slowest: f64,
    gap: f64,
    /// When the last answer ended, by the node's clock.
    ended: Option<f64>,
    /// The first request without a whole answer in time, and when that was.
    wrong: Option<String>,
}

impl Calls {
    /// Starts the caller that the model's file names, and has it ask from then
    /// on, a request about every second, each for an answer to its end.
    async fn start(cluster: &Cluster, served: &Served) -> anyhow::Result<Self> {
        // The thread may outlive what it borrows from, so it borrows from what
        // stays until the process ends.
        let cluster: &'static Cluster = Box::leak(Box::new(Cluster {
            work: cluster.work.clone(),
            kubeconfig: cluster.kubeconfig.clone(),
            context: cluster.context.clone(),
        }));
        let trace: &'static Trace =
            Box::leak(Box::new(Trace::start(cluster, &format!("{NAME}-calls"))?));
        let Callers { named, .. } = Callers::start(cluster, trace, served)?;
        let (address, called) = (served.address.clone(), served.called());
        let class = served.priorities()[0].0.clone();
        let what = "the door answers the model's caller";
        named.until(what, &address, &called, &class, 200).await?;
        let (stop, tally) = (Arc::<AtomicBool>::default(), Arc::<Mutex<Tally>>::default());
        let (ends, counts) = (stop.clone(), tally.clone());
        let asks = std::thread::spawn(move || {
            while !ends.load(Ordering::SeqCst) && ask(&named, &address, &called, &class, &counts) {}
        });
        Ok(Self {
            stop,
            tally,
            asks: Some(asks),
        })
    }

    fn tally(&self) -> Tally {
        let tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        tally.clone()
    }

    fn answered(&self) -> usize {
        self.tally().answered
    }

    /// Waits for an answer beyond the `had` first ones. Every one so far has
    /// to have come.
    async fn goes_on(&self, had: usize) -> anyhow::Result<()> {
        wait_until("the caller is still answered", minutes(2), || async {
            let tally = self.tally();
            if let Some(wrong) = &tally.wrong {
                bail!("the model that serves did not answer: {wrong}");
            }
            Ok(if tally.answered > had {
                Ok(())
            } else {
                Err(format!("{tally:?}"))
            })
        })
        .await
    }

    /// Ends the questions, and gives what came of them, once each has its
    /// answer.
    fn end(mut self) -> anyhow::Result<Tally> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(asks) = self.asks.take() {
            ensure!(asks.join().is_ok(), "the caller's thread broke");
        }
        let tally = self.tally();
        tally.is_whole()?;
        Ok(tally)
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Tally {
    /// Adds the answers of one run, and says which of them came late.
    fn had(&mut self, answers: &[Times]) -> Option<String> {
        let mut late = None;
        for Times { asked, ended, .. } in answers {
            let took = ended - asked;
            let gap = self.ended.map_or(0.0, |before| ended - before);
            self.answered += 1;
            self.slowest = self.slowest.max(took);
            self.gap = self.gap.max(gap);
            self.ended = Some(*ended);
            if took > LATE || gap > LATE {
                late.get_or_insert(format!(
                    "an answer took {took:.2} s and came {gap:.2} s after the one before it, and {LATE} s is the limit of both"
                ));
            }
        }
        late
    }

    /// Whether each request has its answer.
    fn is_whole(&self) -> anyhow::Result<()> {
        let Self {
            asked,
            answered,
            wrong,
            ..
        } = self;
        ensure!(
            wrong.is_none() && asked == answered && *asked > 0,
            "the caller asked {asked} times and was answered {answered} times; the first that went wrong: {wrong:?}"
        );
        Ok(())
    }
}

/// One run of the caller's questions, counted, and whether all went well.
fn ask(
    caller: &Caller<'_>,
    address: &str,
    called: &str,
    class: &str,
    tally: &Mutex<Tally>,
) -> bool {
    let before = caller.times(class).len();
    let outcome = caller.keeps_asking(address, called, class, AT_ONCE);
    let mut tally = tally.lock().unwrap_or_else(PoisonError::into_inner);
    tally.asked += AT_ONCE;
    let late = tally.had(&caller.times(class)[before..]);
    let wrong = outcome.err().map(|e| format!("{e:#}")).or(late);
    let went_well = wrong.is_none();
    if let Some(wrong) = wrong {
        let at = jiff::Timestamp::now().strftime("%H:%M:%S");
        tally.wrong.get_or_insert(format!("at {at}: {wrong}"));
    }
    went_well
}

/// What may not move for a declaration: the record's main branch, the objects
/// that serve a model or could, anywhere on the cluster, and the pods of the
/// team's models and of the door.
#[derive(Debug, Clone, PartialEq)]
struct Still {
    head: String,
    objects: BTreeMap<String, String>,
    pods: BTreeMap<String, Pod>,
}

impl Still {
    fn now(cluster: &Cluster, bare: &Path) -> anyhow::Result<Self> {
        const KINDS: &str = "jobs,persistentvolumeclaims,persistentvolumes,deployments,statefulsets,services,configmaps,networkpolicies,namespaces,llminferenceservices.serving.kserve.io,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai";
        let list = cluster.kubectl(&["get", KINDS, "-A", "-o", "json"])?;
        let within = [
            format!("{}/", model_door::models_namespace(&TEAM.parse()?)),
            format!("{}/", model_door::NAMESPACE),
        ];
        let mut pods = pods(cluster)?;
        pods.retain(|name, _| within.iter().any(|of| name.starts_with(of)));
        ensure!(!pods.is_empty(), "no pod of the model or the door is there");
        let bare = bare.display().to_string();
        Ok(Self {
            head: super::command("git", &["-C", &bare, "rev-parse", "main"])?,
            objects: objects_of(&serde_json::from_str(&list)?),
            pods,
        })
    }

    /// What is not as it was, by name.
    fn differs(&self, now: &Self) -> Vec<String> {
        let mut differs = Vec::new();
        if self.head != now.head {
            differs.push(format!("main went from {} to {}", self.head, now.head));
        }
        differs.extend(changed("", &self.objects, &now.objects));
        differs.extend(changed("the pod ", &self.pods, &now.pods));
        differs
    }
}

fn changed<T: PartialEq + std::fmt::Debug>(
    what: &str,
    before: &BTreeMap<String, T>,
    now: &BTreeMap<String, T>,
) -> Vec<String> {
    let names: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
    let names = names.into_iter();
    names
        .filter_map(|name| match (before.get(name), now.get(name)) {
            (Some(was), Some(is)) if was == is => None,
            (None, Some(_)) => Some(format!("{what}{name} is new")),
            (Some(_), None) => Some(format!("{what}{name} is gone")),
            (was, is) => Some(format!("{what}{name} was {was:?} and is {is:?}")),
        })
        .collect()
}

/// Each object by its kind and name, with what changes when somebody makes it
/// anew or asks something else of it. Of a ConfigMap that is its data: others
/// than Tenir keep notes of their own there, in the namespaces of Kubernetes
/// and of the operators, and those are left out.
fn objects_of(list: &Value) -> BTreeMap<String, String> {
    let ours = |namespace: &str| namespace.starts_with("tenir-models");
    let items = list["items"].as_array().into_iter().flatten();
    items
        .filter_map(|object| {
            let word = |field: &str| object["metadata"][field].as_str().unwrap_or_default();
            let kind = object["kind"].as_str()?;
            let mut is = format!("{} {}", word("uid"), object["metadata"]["generation"]);
            if kind == "ConfigMap" {
                if !ours(word("namespace")) {
                    return None;
                }
                is = format!("{is} {}", object["data"]);
            }
            let name = format!("{kind} {}/{}", word("namespace"), word("name"));
            Some((name, is))
        })
        .collect()
}

/// The keeper on the scenario's record, beside the model that serves.
struct World<'c> {
    cluster: &'c Cluster,
    trace: &'c Trace,
    keeper: SuiteKeeper<'static, 'c>,
    serving: Served,
    bare: PathBuf,
    /// The Git host's folder, which goes with this.
    dir: TempDir,
    traffic: PathBuf,
    shared: Shared,
    /// Where `tenir status` asks the keeper.
    url: String,
    refusals: Refusals,
    /// How many ticks in a row failed.
    failed: u32,
}

impl<'c> World<'c> {
    async fn start(
        cluster: &'c Cluster,
        trace: &'c Trace,
        serving: Serving,
    ) -> anyhow::Result<World<'c>> {
        // The keeper borrows the reader for as long as the scenario runs.
        let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
        let writer = cluster.keeper_writer(Scope::tenir()).await?;
        let Record { host, dir } = serving.record;
        let bare = host.repository().to_owned();
        trace.write("traffic.yaml", TRAFFIC);
        let refusals = Refusals::default();
        refusals.may_read();
        let keeper = keeper_on(cluster, reader, &writer, host, &refusals)?;
        let shared = shared_with(&keeper);
        let url = endpoints(shared.clone(), runs(reader, &writer)).await?;
        Ok(World {
            cluster,
            trace,
            keeper,
            serving: serving.model,
            bare,
            dir,
            traffic: cluster.work.join(NAME).join("traffic.yaml"),
            shared,
            url,
            refusals,
            failed: 0,
        })
    }

    /// One tick of the keeper, which has nothing to change on the platform
    /// from its first one on.
    async fn tick(&mut self) -> anyhow::Result<Status> {
        let (status, _) = tick_once(&self.keeper, self.cluster, OPS).await?;
        self.shared.record(status.clone()).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(record) = self.keeper.last_record() {
            self.shared.record_snapshot(record).await;
        }
        for what in self.refusals.missed() {
            let line = format!("NOT READ, and the keeper asks again: {what}");
            self.trace.say(line);
        }
        if let Some(why) = self.refusals.fatal() {
            bail!("the keeper cannot go on: {why}");
        }
        match &status {
            Status::Opened { title, .. } => {
                bail!("nobody accepted anything, and the keeper opened \"{title}\"")
            }
            Status::Failed { error } => {
                self.failed += 1;
                self.trace.say(format!("THE KEEPER FAILED: {error}"));
                ensure!(
                    self.failed < IN_A_ROW,
                    "the keeper failed {IN_A_ROW} times in a row: {error}"
                );
            }
            _ => self.failed = 0,
        }
        let said = format!("{status:?}");
        ensure!(!is_forbidden(&said), "the keeper says: {said}");
        tokio::time::sleep(PAUSE).await;
        Ok(status)
    }

    /// Ticks until the keeper finds nothing to do, twice in a row.
    async fn at_rest(&mut self) -> anyhow::Result<()> {
        let (began, limit) = (Instant::now(), minutes(5));
        let mut idle = 0;
        while idle < 2 {
            let status = self.tick().await?;
            idle = if matches!(status, Status::Idle { .. }) {
                idle + 1
            } else {
                0
            };
            ensure!(
                began.elapsed() < limit,
                "before anything is declared the keeper does not come to rest within {} s; it says {status:?}",
                limit.as_secs()
            );
        }
        let line = self.state_of(SERVES).unwrap_or_default();
        self.trace.say(format!(
            "CHECKED: the keeper started beside the model that serves, and changes nothing. STATUS of {SERVES}: {}",
            line.1
        ));
        Ok(())
    }

    /// The state that `tenir status` says of a model, and why.
    fn state_of(&self, name: &str) -> Option<(String, String)> {
        let workload = format!("{TEAM}/{name}");
        let said = self.status(name).ok()?;
        state_and_because(&said, &workload)
    }

    fn status(&self, name: &str) -> anyhow::Result<String> {
        let workload = format!("{TEAM}/{name}");
        tenir(&["status", &workload, "--keeper", &self.url])
    }

    /// `tenir declare` in the person's name. All that it says is which pull
    /// request it opened.
    async fn declare(&self, name: &str, source: &str) -> anyhow::Result<ChangeStatus> {
        self.trace.step(name);
        let traffic = self.traffic.display().to_string();
        let local = self.dir.path().display().to_string();
        let said = tenir(&declaration(name, source, &traffic, &local))?;
        let open = self.keeper.host.all_open_changes().await?;
        let title = format!("Declare {TEAM}/{name}");
        let change = open
            .into_iter()
            .find(|c| c.author == PERSON && c.title == title)
            .with_context(|| format!("tenir declare opened no \"{title}\": {said}"))?;
        let expected = format!("{title} is pull request #{}", change.change.number);
        ensure!(
            said == expected,
            "tenir declare is to say \"{expected}\", and says:\n{said}"
        );
        self.trace.say(format!("DECLARED: {said}, from {source}"));
        Ok(change)
    }

    /// Writes another source into the file, as the person does by hand.
    fn mend(&self, change: &ChangeStatus, bad: &Refused, to: &str) -> anyhow::Result<()> {
        let path = format!("workloads/{TEAM}/{}/workload.yaml", bad.name);
        let bare = self.bare.display().to_string();
        let at = format!("{}:{path}", change.change.branch);
        let text = super::command("git", &["-C", &bare, "show", &at])?;
        let from = bad.source();
        ensure!(text.contains(&from), "{at} does not name {from}:\n{text}");
        let text = text.replace(&from, to) + "\n";
        let files = Files::from([(path, Some(text.into_bytes()))]);
        let host = &self.keeper.host;
        host.push_to_change_as(&change.change, files, PERSON)?;
        Ok(())
    }

    fn close(&self, change: &ChangeStatus) -> anyhow::Result<()> {
        Ok(self.keeper.host.close(&change.change)?)
    }

    async fn comments(&self, on: &ChangeStatus) -> anyhow::Result<Vec<String>> {
        let comments = self.keeper.host.comments(&on.change).await?;
        let of_tenir = comments.into_iter().filter(|c| c.author == BOT);
        let bodies = of_tenir.map(|c| c.body);
        Ok(bodies.filter(|body| !asks_again(body)).collect())
    }

    /// What Tenir says on a pull request after the `before` comments that it
    /// has there: one more, and no other in two more ticks.
    async fn says(
        &mut self,
        on: &ChangeStatus,
        before: usize,
        limit: Duration,
    ) -> anyhow::Result<String> {
        let name = on.title.trim_start_matches("Declare ").to_owned();
        let name = name.trim_start_matches(&format!("{TEAM}/")).to_owned();
        let began = Instant::now();
        while self.comments(on).await?.len() <= before {
            self.tick().await?;
            ensure!(
                began.elapsed() < limit,
                "Tenir says nothing new on \"{}\" within {} s. The status says {:?}, and it said before: {:?}",
                on.title,
                limit.as_secs(),
                self.state_of(&name),
                self.comments(on).await?
            );
        }
        for _ in 0..2 {
            self.tick().await?;
        }
        let mut said = self.comments(on).await?;
        let text = said.join("\n----\n");
        self.trace.seen("comments.md", &text);
        ensure!(
            said.len() == before + 1,
            "Tenir was to say {} things of \"{}\", and said {}:\n{text}",
            before + 1,
            on.title,
            said.len()
        );
        said.pop().context("a comment")
    }

    /// Declares what Tenir cannot serve, and holds each word of its answer.
    async fn refused(&mut self, bad: &Refused) -> anyhow::Result<ChangeStatus> {
        let change = self.declare(bad.name, &bad.source()).await?;
        let said = self.says(&change, 0, ANSWERS).await?;
        self.is_refusal(&change, bad, &said).await?;
        Ok(change)
    }

    /// Whether the newest comment and the status are what `bad` has, whole.
    async fn is_refusal(
        &mut self,
        change: &ChangeStatus,
        bad: &Refused,
        comment: &str,
    ) -> anyhow::Result<()> {
        let (said, expected) = (as_read(comment), bad.comment());
        ensure!(
            said == expected,
            "on the pull request of {} a person is to read:\n{expected}\n\nand reads:\n{said}",
            bad.name
        );
        let line = bad.status(change.change.number);
        self.status_is(bad.name, &line).await?;
        self.trace
            .say(format!("CHECKED, on the pull request: {}", one_line(said)));
        self.trace.say(format!("CHECKED, in the status: {line}"));
        Ok(())
    }

    /// Waits until `tenir status` says that a model is [`PROPOSED`], with
    /// exactly `line` as the reason, and holds the
    /// rest of what it prints to what a team can read.
    async fn status_is(&mut self, name: &str, line: &str) -> anyhow::Result<()> {
        let expected = (PROPOSED.to_owned(), line.to_owned());
        let (began, limit) = (Instant::now(), minutes(2));
        loop {
            let said = self.state_of(name);
            if said.as_ref() == Some(&expected) {
                break;
            }
            ensure!(
                began.elapsed() < limit,
                "the status of {name} is to say:\n{expected:?}\n\nand after {} s it says:\n{said:?}",
                limit.as_secs()
            );
            self.tick().await?;
        }
        let whole = self.status(name)?;
        self.trace.seen("status.txt", &whole);
        let wrong = not_for_a_team(&whole);
        ensure!(wrong.is_empty(), "the status has {wrong:?}:\n{whole}");
        Ok(())
    }

    /// The card of a declaration that Tenir can serve, after the `before`
    /// comments, and the status that goes with it.
    async fn card(
        &mut self,
        change: &ChangeStatus,
        name: &str,
        before: usize,
    ) -> anyhow::Result<String> {
        let limit = if before == 0 { ANSWERS } else { LOOKS_AGAIN };
        let card = self.says(change, before, limit).await?;
        let title = format!("{name} · proposed");
        ensure!(
            card.lines().any(|line| line == title),
            "{name} is to have its card, and Tenir says:\n{card}"
        );
        let line = is_drafted(change.change.number);
        self.status_is(name, &line).await?;
        self.trace.say(format!("CHECKED, in the status: {line}"));
        Ok(card)
    }

    /// Nothing moved for the declaration `name`, and the caller, who had `had`
    /// answers before it, had more since.
    async fn nothing_moved(
        &self,
        name: &str,
        still: &Still,
        calls: &Calls,
        had: usize,
    ) -> anyhow::Result<()> {
        let differs = still.differs(&Still::now(self.cluster, &self.bare)?);
        ensure!(
            differs.is_empty(),
            "something moved for {name}: {}",
            differs.join("; ")
        );
        calls.goes_on(had).await?;
        self.trace.say(format!(
            "CHECKED: nothing of {name} is on the cluster or on the platform, {TEAM}/{SERVES} has the same pods and objects, and its caller was answered {} times meanwhile",
            calls.answered() - had
        ));
        Ok(())
    }
}

/// What of [`NOT_FOR_A_TEAM`] is in a text.
fn not_for_a_team(text: &str) -> Vec<&'static str> {
    let words = NOT_FOR_A_TEAM.into_iter();
    words.filter(|words| text.contains(words)).collect()
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;

    use tenir_api::card::{model_needs, needs, over_main};
    use tenir_githost::Revision;
    use tenir_githost::drafted::Draft;
    use tenir_keeper::GitDir;
    use tenir_keeper::Keeper;
    use tenir_keeper::for_models::ReadForModels;
    use tenir_keeper::model::card::{Cannot, Card, Longest};
    use tenir_keeper::model::complete::complete;
    use tenir_keeper::model::read;
    use tenir_keeper::model::reads::{CannotRead, Found, NoToken};
    use tenir_keeper::model::size::choose;
    use tenir_record::values::WorkloadRef;
    use tenir_record::workload::Workload;

    use super::*;
    use crate::standin_hub::tests::Direct;

    /// An index is megabytes, and every copy of one reads its files once.
    fn packs() -> Index {
        Index::builtin().expect("the packs")
    }

    fn inputs() -> Inputs {
        Inputs {
            keeper_image: "ghcr.io/tenir-dev/tenir:0.9.0".into(),
            keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
            record_repository: "https://github.com/acme/record.git".into(),
            default_storage_class: Some("standard".into()),
            gitops_present: false,
            today: None,
            also: vec!["tenir".into()],
            registry_endpoints: Vec::new(),
            registry_read: false,
            issuer: Issuer::default(),
            for_models: None,
        }
    }

    /// The file that `tenir declare` writes for a source, near enough.
    fn file(name: &str, source: &str) -> String {
        let traffic: String = TRAFFIC.lines().map(|l| format!("  {l}\n")).collect();
        format!(
            "kind: Workload\nversion: v1alpha1\ntype: model\nteam: {TEAM}\nmodel:\n  source: {source}\n  name: {name}\nserve:\n  callers: [\"pod:support-apps/assistant\"]\ntraffic:\n{traffic}"
        )
    }

    fn workload(text: &str) -> Workload {
        let value = tenir_record::parse::yaml_value(text).expect("the file");
        serde_json::from_value(value).expect("a workload")
    }

    /// What the product says of a declaration, composed as the keeper composes
    /// it, with this token in the Secret.
    async fn said_of(bad: &Refused, token: Option<&'static str>) -> Cannot {
        let record = snapshot(&record_files().unwrap()).unwrap();
        let charter = &record.charters[&lab()];
        let direct = Direct {
            name: bad.at.0.to_owned(),
            token,
        };
        let checkpoint = match read(&direct, bad.at.1).await {
            Ok(checkpoint) => checkpoint,
            Err(refusal) => {
                use tenir_keeper::model::Refusal::{Gated, NoRepository};
                let asks = matches!(refusal, Gated { .. } | NoRepository { .. });
                let why = if asks && token.is_none() {
                    CannotRead::NoToken {
                        refusal: Box::new(refusal),
                        secret: SECRET.into(),
                        namespace: "tenir-system".into(),
                        why: NoToken::NotThere,
                    }
                } else {
                    CannotRead::Refused(refusal)
                };
                return Cannot::read(&why);
            }
        };
        let declared = workload(&file(bad.name, &bad.source()));
        let traffic = declared.model.expect("a model").traffic;
        let longest = Longest::of(&traffic).expect("a class");
        let team = TEAM.parse().unwrap();
        let none = BTreeMap::new();
        let why = choose(&checkpoint, charter, &team, &[], &none, longest.traffic)
            .expect_err("it does not fit");
        Cannot::choice(&why, bad.at.0, charter, &team, Some(&longest))
    }

    /// The sentences that the scenario waits for are those that the product has
    /// for these repositories, and each is one that a team can read.
    #[tokio::test]
    async fn each_sentence_is_the_products() {
        let all = BY_ITS_FILES.iter().chain([&NO_REVISION, &NO_TOKEN]);
        let mut cases: Vec<(&Refused, Option<&'static str>)> = all.map(|b| (b, None)).collect();
        cases.push((&TOKEN_REFUSED, Some(EXPIRED)));
        for (bad, token) in cases {
            let cannot = said_of(bad, token).await;
            assert_eq!(as_read(&cannot.comment()), bad.comment(), "{}", bad.name);
            assert_eq!(cannot.status(7), bad.status(7), "{}", bad.name);
            assert!(not_for_a_team(&bad.comment()).is_empty(), "{}", bad.name);
        }
    }

    /// Both rows of the card for which no GPU is left, and the row that names
    /// the checkpoint.
    #[tokio::test]
    async fn the_card_says_who_can_give_it_a_gpu() {
        let files = record_files().unwrap();
        let main = snapshot(&files).unwrap();
        let charter = &main.charters[&lab()];
        let (name, repository) = ONE_MORE;
        let direct = Direct {
            name: repository.to_owned(),
            token: None,
        };
        let found = Found {
            checkpoint: read(&direct, "main").await.expect("it can be served"),
            signed_in: false,
        };
        let text = file(name, &source(repository, "main"));
        let declared = workload(&text);
        let of = WorkloadRef::parse(&format!("{TEAM}/{name}")).unwrap();
        let longest = Longest::of(&declared.model.as_ref().unwrap().traffic).unwrap();
        let serves = WorkloadRef::parse(&format!("{TEAM}/{SERVES}")).unwrap();
        let other = main.workloads[&serves].workload.model.as_ref().unwrap();
        let choice = choose(
            &found.checkpoint,
            charter,
            &of.team,
            &[other],
            &BTreeMap::new(),
            longest.traffic,
        )
        .expect("it fits");
        let commit = &found.checkpoint.commit;
        let completed = complete(&of, &declared, &text, 0, commit, &choice).unwrap();
        let folder = format!("workloads/{of}");
        let path = format!("{folder}/workload.yaml");
        let drafted = Draft {
            on: Revision("0".repeat(40)),
            files: [(path, completed.text.clone().into_bytes())].into(),
        };
        let (head, _) = over_main(&main, &main.files, &folder, &drafted.files);
        let needs = model_needs(&needs(&main, &head, PERSON, &packs()));
        let card = Card {
            workload: &of,
            completed: &completed,
            found: &found,
            choice: &choice,
            longest: &longest,
            charter,
            platform: None,
            scenarios: 0,
            to_be_named: Vec::new(),
            needs: &needs,
            meanwhile: Default::default(),
        };
        let card = card.comment(&drafted).expect("a card");
        names_the_checkpoint(&card, repository).unwrap();
        let title = format!("{name} · proposed");
        for row in [title.as_str(), MAY_USE, NEEDS_OPS] {
            assert!(card.lines().any(|line| line == row), "{row}\n\n{card}");
        }
    }

    /// Argo CD, which has applied every commit.
    #[derive(Clone)]
    struct Applies;

    impl tenir_cluster::gitops::GitOpsEngine for Applies {
        async fn applied(
            &self,
            _: &tenir_cluster::gitops::AppRef,
            revision: &str,
        ) -> Result<tenir_cluster::gitops::Applied, tenir_cluster::Error> {
            Ok(tenir_cluster::gitops::Applied {
                synced: true,
                revision: Some(revision.to_owned()),
                healthy: true,
                message: None,
            })
        }

        async fn target(
            &self,
            _: &tenir_cluster::gitops::AppRef,
        ) -> Result<tenir_cluster::gitops::Target, tenir_cluster::Error> {
            Ok(tenir_cluster::gitops::Target {
                revision: "main".into(),
                keeps_a_pin: true,
                synced: None,
            })
        }

        async fn pin(
            &self,
            _: &tenir_cluster::gitops::AppRef,
            _: &str,
        ) -> Result<(), tenir_cluster::Error> {
            Ok(())
        }
    }

    struct Nothing;

    impl ReadForModels for Nothing {
        fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
            Box::pin(async { Ok(seen(Some("standard".into()))) })
        }
    }

    /// The record of each step reads, holds what the step before it held, and
    /// leaves the keeper that starts beside the last one nothing to plan.
    #[tokio::test]
    async fn the_record_of_each_step_is_the_keepers() {
        let files = record_files().unwrap();
        let (packs, inputs) = (packs(), inputs());
        let names = |platform: &Platform| -> Vec<String> {
            let all = platform.components.iter();
            all.map(|c| c.name.to_string()).collect()
        };
        let first = platform(&files, &packs, &inputs, false, Vec::new()).unwrap();
        with(&files, &packs, &first).unwrap();
        assert_eq!(names(&first), ["argo-cd", "tenir"]);
        let model = placed(&files, ModelPhase::Serving, 100).unwrap();
        let whole = platform(&files, &packs, &inputs, true, vec![model]).unwrap();
        let has = names(&whole);
        assert!(FOR_MODELS.iter().all(|name| has.iter().any(|h| h == name)));
        assert_eq!(has.len(), 2 + FOR_MODELS.len(), "{has:?}");

        let last = with(&files, &packs, &whole).unwrap();
        let Record { host, dir: _dir } = Record::create(&last).unwrap();
        let bare = host.repository().to_owned();
        let keeper = Keeper::new(lab(), host, GitDir(bare), packs)
            .with(Applies, Passes, inputs)
            .with_for_models(Arc::new(Nothing));
        for _ in 0..3 {
            let status = keeper.tick().await;
            assert!(matches!(status, Status::Idle { .. }), "{status:?}");
        }
    }

    /// Every check passes.
    struct Passes;

    impl tenir_keeper::execute::Checker for Passes {
        async fn check(
            &self,
            _: &tenir_record::Name,
            _: &tenir_record::platform::Component,
            _: &tenir_packs::Pack,
            step: &tenir_packs::model::Step,
        ) -> Vec<tenir_record::changelog::CheckRecord> {
            vec![tenir_record::changelog::CheckRecord {
                name: step.id.to_string(),
                result: tenir_record::changelog::CheckResult::Passed,
                at: tenir_keeper::now(),
                evidence: "ready".into(),
            }]
        }

        async fn survey(
            &self,
            _: &tenir_record::Name,
            _: &tenir_record::platform::Component,
            _: &tenir_packs::Pack,
        ) -> tenir_keeper::adopt::Found {
            tenir_keeper::adopt::Found::Nothing
        }
    }

    /// The model may hold the whole share, and nothing else of the fixture is
    /// changed but what a token needs.
    #[test]
    fn the_model_that_serves_may_hold_the_whole_share() {
        let record = snapshot(&record_files().unwrap()).unwrap();
        let charter = &record.charters[&lab()];
        let team = TEAM.parse().unwrap();
        let share = &charter.team_allocation(&team).unwrap().gpus;
        let serves = WorkloadRef::parse(&format!("{TEAM}/{SERVES}")).unwrap();
        let holds = &record.workloads[&serves]
            .workload
            .model
            .as_ref()
            .unwrap()
            .gpus;
        assert_eq!(share, holds);
        let checkpoints = charter.checkpoints.as_ref().unwrap();
        let secret = checkpoints.read_secret.as_ref().unwrap();
        assert_eq!(secret.to_string(), SECRET);
    }

    #[test]
    fn whatever_moves_is_named() {
        let list = |generation: u32, name: &str| {
            json!({ "items": [
                { "kind": "Job", "metadata": { "name": name, "namespace": "a", "uid": "1", "generation": generation } },
                { "kind": "ConfigMap", "metadata": { "name": "notes", "namespace": "kube-system", "uid": name } },
                { "kind": "ConfigMap", "metadata": { "name": "m", "namespace": "tenir-models-support", "uid": "2" }, "data": { "k": "v" } },
            ] })
        };
        let still = |generation, name| Still {
            head: "h".into(),
            objects: objects_of(&list(generation, name)),
            pods: BTreeMap::new(),
        };
        let before = still(1, "one");
        assert_eq!(before.objects.len(), 2, "{before:?}");
        assert!(before.differs(&still(1, "one")).is_empty());
        let moved = before.differs(&still(2, "one"));
        assert!(
            moved.len() == 1 && moved[0].contains("Job a/one was"),
            "{moved:?}"
        );
        let other = before.differs(&still(1, "two")).join("; ");
        assert_eq!(other, "Job a/one is gone; Job a/two is new");
        let mut main = before.clone();
        main.head = "i".into();
        assert_eq!(before.differs(&main), ["main went from h to i"]);
    }

    #[test]
    fn every_request_has_to_be_answered() {
        let tally = |asked, answered, wrong: Option<&str>| Tally {
            asked,
            answered,
            wrong: wrong.map(str::to_owned),
            ..Tally::default()
        };
        assert!(tally(10, 10, None).is_whole().is_ok());
        assert!(tally(0, 0, None).is_whole().is_err());
        assert!(tally(10, 9, None).is_whole().is_err());
        let wrong = tally(10, 10, Some("at 10:00:00: 503")).is_whole();
        let wrong = wrong.unwrap_err().to_string();
        assert!(wrong.contains("503"), "{wrong}");
    }

    /// The gap counts from one run of the caller's shell to the next too.
    #[test]
    fn an_answer_may_not_come_late() {
        let answer = |asked, ended| Times {
            first: 0.2,
            each: 0.02,
            asked,
            ended,
        };
        let mut tally = Tally::default();
        let first = [answer(100.0, 100.6), answer(101.1, 101.7)];
        assert_eq!(tally.had(&first), None);
        assert_eq!(tally.had(&[answer(104.0, 104.8)]), None);
        assert_eq!(tally.answered, 3);
        assert!((tally.slowest - 0.8).abs() < 0.01, "{tally:?}");
        assert!((tally.gap - 3.1).abs() < 0.01, "{tally:?}");
        let gap = tally.had(&[answer(115.0, 115.6)]).expect("a gap");
        assert!(gap.contains("10.80 s after"), "{gap}");
        let slow = Tally::default().had(&[answer(1.0, 12.0)]).expect("slow");
        assert!(slow.contains("took 11.00 s"), "{slow}");
    }

    #[test]
    fn the_mark_is_not_read_by_a_person() {
        assert_eq!(
            as_read("It fits.\n\nGo on.\n\n<!-- tenir: x -->"),
            "It fits.\n\nGo on."
        );
        assert_eq!(as_read("No mark."), "No mark.");
    }
}
