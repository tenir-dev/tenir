// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Two services on their way to kept, by the keeper alone, on a cluster that
//! has nothing yet and whose charter allows services and nothing else. The
//! checkout of a shop is called by its cart and by the namespace `web`, and the
//! cart calls the checkout, so its own scenario passes only once that answers.
//!
//! 1. Preflight reads the empty cluster for this charter, and asks for nothing
//!    that agents, tasks or models run on.
//! 2. Tenir is installed, and builds nothing while nothing is accepted. A
//!    person brings both files, completed by hand, in one pull request.
//! 3. That leads to the first build, which brings Argo CD and Tenir and nothing
//!    else. Then the services are placed, and the gate asks ops once about
//!    them, for what a team's first service brings with it.
//! 4. The checkout's copies wait for a Secret, and the status says who makes
//!    it. Ops make it, which is the last thing that a person does.
//! 5. The scenarios run against the checkout while nobody may call it, neither
//!    by an address nor by a copy's own IP. What they came to is in the
//!    changelog.
//! 6. Both are open: the cart and a pod in `web` are answered. A pod of another
//!    namespace is not, nor is one there that wears the cart's labels, nor one
//!    in the team's own namespace that wears none.
//! 7. Both are kept, by copies that are there and by rounds that Kubernetes
//!    started.
//! 8. The keeper stops for five minutes. The rounds go on and every call is
//!    answered. When it is back, both are kept by what ran meanwhile.
//! 9. The pods have no token, no right, no user root and no Secret but the one
//!    they may have, and Tenir holds none of its value.
//! 10. Every line that the status had and every pull request of Tenir's are in
//!     the traces, to be read.
//!
//! The Git host is the suite's local one and the keeper runs in the suite's
//! own process, as in the scenarios of models: see `model_first`. The suite
//! approves in the name of `avery`, whom the charter names as ops, whatever the
//! gate leaves to ops. The shop's bank is a real host on the internet, to which
//! it opens a TLS connection and sends nothing.
//!
//! Tenir ships with services off, and no setting of it turns them on. So the
//! scenario needs a checkout that `suite/cluster/services-on.sh` has changed.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, ensure};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_githost::Files;
use tenir_record::changelog::Outcome;
use tenir_record::service::ServicePhase;

use super::common::{self, ArgoImages, lab};
use super::model::watch::Trace;
use super::model::written::inputs;
use super::model::{self, APPLY, minutes};
use super::service::asking::Asking;
use super::service::caller::Caller;
use super::service::world::{OPS, World, names_change};
use super::service::{APPLICATIONS, Faults, can, items, names, watched};
use super::task;
use crate::cluster::{Cluster, wait_until};
use crate::packs as suite_packs;
use crate::record::Record;

const CHECKOUT: &str = "shop/checkout";
const CART: &str = "shop/cart";
const NAMESPACE: &str = "tenir-services-shop";
const PERSON: &str = "alice";
/// The namespace that the checkout and the cart let in, and one that nothing
/// names.
const WEB: &str = "web";
const ELSEWHERE: &str = "elsewhere";

const CHECKOUT_URL: &str = "http://checkout.tenir-services-shop.svc/browse";
const CANDIDATE_URL: &str = "http://checkout-candidate.tenir-services-shop.svc/browse";
const ORDER_URL: &str = "http://cart.tenir-services-shop.svc/order";

/// The credential of the bank, as the charter names it.
const SECRET: &str = "shop-bank";
const VARIABLE: &str = "PAY_KEY";

/// What only agents, tasks or models run on.
const NOT_FOR_SERVICES: [&str; 8] = [
    "agent-substrate",
    "worker-pool",
    "ax",
    "door",
    "cert-manager",
    "kserve",
    "model-door",
    "prometheus",
];

/// A requirement that preflight still judges for every charter, whatever that
/// allows. It is told and not held against it.
const JUDGED_FOR_ALL: (&str, &str) = ("ax", "registry");

/// How long the keeper stands still, and how many rounds of a service have to
/// end meanwhile. One starts each minute.
const AWAY: Duration = Duration::from_secs(5 * 60);
const ROUNDS_MEANWHILE: usize = 4;
/// The most seconds between two answers that a caller has all that time. It
/// asks twice a second.
const GAP: f64 = 5.0;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    ensure!(
        tenir_charter::services::SERVED,
        "this checkout runs no services, as Tenir ships: run suite/cluster/services-on.sh before the suite is built"
    );
    ensure!(
        !names(cluster, "namespaces")?.contains("argocd"),
        "this cluster has an Argo CD already, and service-first begins on an empty one: suite/cluster/down.sh, then suite/cluster/services-up.sh"
    );
    watched(cluster, "service-first", async |trace, faults| {
        scenario(cluster, trace, faults).await
    })
    .await
}

/// Only what makes the next step impossible ends it. The rest is noted, and it
/// goes on.
async fn scenario(cluster: &Cluster, trace: &Trace, faults: &Faults<'_>) -> anyhow::Result<()> {
    trace.part("preflight on the empty cluster");
    trace.step("1-preflight");
    let (record, declared) = record_files()?;
    let charter = cluster.work.join("service-first").join("charter.yaml");
    let text = record.get("charter/lab.yaml").and_then(Option::as_ref);
    std::fs::write(&charter, text.context("the record has no charter")?)?;
    faults.note(preflight(cluster, trace, &charter.display().to_string()));

    trace.part("Tenir, installed, and both files, by a person");
    trace.step("2-accepted");
    let before = Brought::on(cluster)?;
    suite_packs::without_the_keeper()?;
    let made = Record::create(&record)?;
    model::again("publishing the record", || async { made.publish(cluster) }).await?;
    common::install_tenir_alone(
        cluster,
        &inputs()?.keeper_image,
        ArgoImages::Installed,
        Some(&charter),
    )?;
    let mut world = World::start(cluster, trace, faults, made, &[CHECKOUT, CART]).await?;
    // The platform follows what is accepted, and nothing is.
    faults.note(world.until_idle(minutes(3)).await);
    if !world.opened.is_empty() {
        faults.add(format!(
            "with nothing accepted Tenir opened {:?}",
            world.opened
        ));
    }
    let image = task::shop("1.0")?;
    trace.say(format!("PUSHED: {image}"));
    let files = with_the_image(declared, &image)?;
    let words = (
        "The shop's checkout and its cart",
        "The checkout is called by the cart and by the pods of the namespace web, and it pays at the bank. Ops have the key for that.",
    );
    world
        .brings(PERSON, "shop/checkout-and-cart", words, files)
        .await?;

    trace.part("the first build, which that leads to");
    trace.step("3-built");
    world
        .until("the first build is over", minutes(25), |w| {
            let platform = w.platform()?;
            Ok(platform.is_some_and(|p| !p.components.is_empty() && p.build.is_none()))
        })
        .await?;
    let built = world.opened.len();
    // The keeper stands still, so no service is placed yet.
    faults.note(world.applied(&APPLICATIONS, minutes(5)).await);
    faults.note(only_what_services_need(
        cluster, trace, faults, &world, &before,
    ));
    faults.note(world.keeps_the_record());

    trace.part("the Secret that ops make");
    trace.step("4-secret");
    let waits = format!("wait for the Secret {SECRET}, which ops make in {NAMESPACE}");
    let named = world
        .until("the status names the Secret", minutes(8), |w| {
            Ok(w.line(CHECKOUT).says(&waits))
        })
        .await;
    faults.note(named);
    faults.note(first_of_the_team(trace, &world));
    faults.note(world.keeps_the_status());
    let value = made_up();
    let secret = json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": { "name": SECRET, "namespace": NAMESPACE },
        "stringData": { "token": value },
    });
    let create = ["create", "-f", "-"];
    cluster.kubectl_with(&create, Some(secret.to_string().as_bytes()))?;
    trace.say(format!(
        "{OPS} makes the Secret {SECRET}. From here on no person does anything"
    ));

    trace.part("the checkout, proven while nobody may call it");
    trace.step("5-proven");
    let callers = Callers::start(cluster, faults)?;
    let runs = world
        .until("the checkout's scenarios run", minutes(10), |w| {
            Ok(w.line(CHECKOUT).says("its scenarios run") || w.serves(CHECKOUT)?)
        })
        .await;
    faults.note(runs);
    // The keeper stands still from here, so the version stays closed.
    faults.note(closed(cluster, trace, faults, &world, &callers.web));
    world.until_it_serves(CHECKOUT, minutes(10)).await?;
    faults.note(evidence(trace, &world, CHECKOUT, &["browse", "pay"]));
    faults.note(waited_for_the_checkout(trace, &world));

    trace.part("both, open to their callers");
    trace.step("6-open");
    let cart = world.until_it_serves(CART, minutes(10)).await;
    // Without the cart, the rest still shows the checkout.
    let mut open = vec![(CHECKOUT, "checkout", CHECKOUT_URL)];
    if faults.note(cart).is_some() {
        open.push((CART, "cart", ORDER_URL));
        faults.note(evidence(trace, &world, CART, &["order"]));
    }
    faults.note(world.applied(&APPLICATIONS, minutes(5)).await);
    for (_, _, url) in &open {
        faults.note(answered(trace, &callers.web, url).await);
    }
    faults.note(refused(cluster, trace, faults, &callers));
    let asked: Vec<(&str, &str)> = open.iter().map(|(_, name, url)| (*name, *url)).collect();
    let asking = faults.note(Asking::start(&callers.web, &asked));
    let open: Vec<&str> = open.iter().map(|(workload, ..)| *workload).collect();

    trace.part("both, kept");
    trace.step("7-kept");
    for workload in &open {
        let what = format!("{workload} is kept by a round of its schedule");
        let is_kept = world
            .until(&what, minutes(6), |w| {
                Ok(w.line(workload).is_kept() && last_round(w, workload).is_some())
            })
            .await;
        faults.note(is_kept);
        faults.note(kept(cluster, trace, faults, &world, workload));
    }
    faults.note(world.keeps_the_status());
    faults.note(world.keeps_the_record());

    trace.part("the keeper, away for five minutes");
    trace.step("8-away");
    faults.note(without_the_keeper(cluster, trace, faults, &mut world, &open).await);
    if let Some(asking) = &asking {
        faults.note(all_answered(trace, faults, asking, &asked));
    }

    trace.part("what the pods are");
    trace.step("9-pods");
    faults.note(pods_hold_nothing(cluster, trace, faults));
    faults.note(nobody_holds(cluster, trace, faults, &world, &value));

    trace.part("what was said on the way");
    trace.step("10-said");
    judged(trace, faults, &world, built);
    Ok(())
}

/// Every call since both were open had its answer, and none was late.
fn all_answered(
    trace: &Trace,
    faults: &Faults<'_>,
    asking: &Asking<'_>,
    asked: &[(&str, &str)],
) -> anyhow::Result<()> {
    let (all, journal) = asking.look()?;
    faults.note(asking.stop());
    trace.seen("asked.txt", &journal);
    for (name, _) in asked {
        let of = all.get(*name);
        let of = of.with_context(|| format!("no call of {name} was made"))?;
        trace.say(format!("CALLS of {name}: {}", of.told()));
        if of.answered == 0 || !of.lost.is_empty() || of.gap > GAP {
            faults.add(format!(
                "{name} did not go on answering its caller: {}; {}",
                of.told(),
                of.lost.join("; ")
            ));
        } else {
            trace.say(format!(
                "CHECKED: every call of {name} was answered, from before the keeper went until it was back"
            ));
        }
    }
    Ok(())
}

/// The record as a person starts it, with its charter alone, and the files of
/// the services that they bring later.
fn record_files() -> anyhow::Result<(Files, Files)> {
    let files = common::service_first_files()?.into_iter();
    Ok(files.partition(|(path, _)| !path.starts_with("workloads/")))
}

/// The files with the digest of the shop's image in place of the made-up one.
fn with_the_image(mut files: Files, image: &str) -> anyhow::Result<Files> {
    let (name, _) = image.split_once("@sha256:").context("no digest")?;
    let made_up = format!("{name}@sha256:{}", "0".repeat(64));
    let mut times = 0;
    for bytes in files.values_mut().flatten() {
        let text = String::from_utf8(bytes.clone())?;
        times += text.matches(&made_up).count();
        // The first line tells of this.
        let text = text.trim_start_matches(
            "# The suite puts the digest of the shop's image here once it has pushed it.\n",
        );
        *bytes = text.replace(&made_up, image).into_bytes();
    }
    ensure!(times == 2, "{times} files name {made_up}, and two are to");
    Ok(files)
}

/// A value that nothing else on the cluster has.
fn made_up() -> String {
    let seed = format!("{} {}", jiff::Timestamp::now(), std::process::id());
    let digest = Sha256::digest(seed.as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("made-up-{hex}")
}

/// `tenir preflight --charter`, whatever it ends with: what it asks for is for
/// services. The rest of what it says is kept to be read.
fn preflight(cluster: &Cluster, trace: &Trace, charter: &str) -> anyhow::Result<()> {
    let binary = std::env::var("TENIR_SUITE_TENIR").context("TENIR_SUITE_TENIR is not set")?;
    let kubeconfig = cluster.kubeconfig.display().to_string();
    let run = |more: &[&str]| -> anyhow::Result<(String, String)> {
        let out = Command::new(&binary)
            .args(["preflight", "--charter", charter])
            .args(["--kubeconfig", &kubeconfig, "--context", &cluster.context])
            .args(more)
            .output()?;
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let complains = String::from_utf8_lossy(&out.stderr).into_owned();
        Ok((said, format!("{}\n{complains}", out.status)))
    };
    let (text, ended) = run(&[])?;
    trace.seen("preflight.txt", &format!("{text}\n{ended}"));
    trace.say(format!("PREFLIGHT says today ({}):\n{text}", ended.trim()));
    let (report, ended) = run(&["--json"])?;
    let report: Value =
        serde_json::from_str(&report).with_context(|| format!("preflight's report: {ended}"))?;
    let findings = report["findings"].as_array().context("no findings")?;
    let asks: Vec<String> = findings
        .iter()
        .filter(|f| NOT_FOR_SERVICES.iter().any(|pack| f["pack"] == **pack))
        .filter(|f| {
            let known = f["pack"] == JUDGED_FOR_ALL.0 && f["id"] == JUDGED_FOR_ALL.1;
            if known {
                trace.say(format!(
                    "NOTED: preflight still asks for ax/registry, {}: {}",
                    f["status"], f["reason"]
                ));
            }
            !known
        })
        .map(|f| format!("{}/{}", f["pack"], f["id"]))
        .collect();
    ensure!(
        asks.is_empty(),
        "preflight asks a cluster of services for {}",
        asks.join(", ")
    );
    trace.say(format!(
        "CHECKED: of {} requirements none, but for one that is noted, is of Agent Substrate, the worker pool, AX, a door or what models run on",
        findings.len()
    ));
    Ok(())
}

/// What a build brings that has a name of its own in the whole cluster.
struct Brought(BTreeMap<&'static str, BTreeSet<String>>);

impl Brought {
    fn on(cluster: &Cluster) -> anyhow::Result<Self> {
        let kinds = [
            "namespaces",
            "customresourcedefinitions",
            "clusterroles",
            "clusterrolebindings",
            "validatingadmissionpolicies",
            "storageclasses",
        ];
        let read = |kind: &'static str| -> anyhow::Result<_> { Ok((kind, names(cluster, kind)?)) };
        kinds
            .into_iter()
            .map(read)
            .collect::<anyhow::Result<_>>()
            .map(Self)
    }

    /// What is there now and was not before.
    fn since(&self, before: &Self) -> Self {
        let new = |(kind, now): (&&'static str, &BTreeSet<String>)| {
            let was = before.0.get(kind).cloned().unwrap_or_default();
            (*kind, now.difference(&was).cloned().collect())
        };
        Self(self.0.iter().map(new).collect())
    }

    /// What of it is neither Argo CD's nor Tenir's own.
    fn beside(&self) -> Vec<String> {
        let mut beside = Vec::new();
        for (kind, all) in &self.0 {
            let ours = |name: &str| match *kind {
                "namespaces" => ["argocd", "tenir-system"].contains(&name),
                "customresourcedefinitions" => name.ends_with(".argoproj.io"),
                _ => name.starts_with("argocd") || name.starts_with("tenir"),
            };
            let other = all.iter().filter(|name| !ours(name));
            beside.extend(other.map(|name| format!("{kind}/{name}")));
        }
        beside
    }
}

fn only_what_services_need(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    world: &World<'_>,
    before: &Brought,
) -> anyhow::Result<()> {
    let platform = world.platform()?.context("the record has no platform")?;
    let components: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    if components != ["argo-cd", "tenir"] || platform.build.is_some() {
        faults.add(format!(
            "the platform has {components:?}, and is to have Argo CD and Tenir alone"
        ));
    }
    let new = Brought::on(cluster)?.since(before);
    for (kind, all) in &new.0 {
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        trace.say(format!("BROUGHT, {kind}: {}", all.join(", ")));
    }
    let beside = new.beside();
    ensure!(
        beside.is_empty(),
        "the first build brought more than Argo CD and Tenir: {}",
        beside.join(", ")
    );
    trace.say("CHECKED: the first build brought Argo CD and Tenir and nothing else, by the platform file, the namespaces, the custom resources and the cluster roles");
    Ok(())
}

/// Ops were asked once, for the first of the two services. The other one
/// waited for that pull request, and its status named it.
fn first_of_the_team(trace: &Trace, world: &World<'_>) -> anyhow::Result<()> {
    let of_services = |title: &str| title.starts_with("Place ");
    let mut asked = world.asked.iter().filter(|(_, title)| of_services(title));
    let (Some((number, title)), None) = (asked.next(), asked.next()) else {
        ensure!(
            world.asked.values().any(|title| of_services(title)),
            "ops were never asked about the first service of the team: {:?}",
            world.asked
        );
        // What it was asked twice about is told at the end, with the rest.
        return Ok(());
    };
    let other = if title.contains(CART) { CHECKOUT } else { CART };
    let mut lines = world.lines(other).iter();
    let named = lines.find(|line| names_change(&line.because, *number));
    let named = named.with_context(|| {
        format!("no line of {other} names #{number}, \"{title}\", for which it waits")
    })?;
    trace.say(format!(
        "CHECKED: ops were asked once, in #{number} \"{title}\", and meanwhile {other} was \"{}\"",
        named.because
    ));
    Ok(())
}

/// The pods that call, all there before anything is open, so that the network
/// plugin knows each of them.
struct Callers<'c> {
    web: Caller<'c>,
    /// None of these may call the checkout.
    others: Vec<Caller<'c>>,
}

impl<'c> Callers<'c> {
    fn start(cluster: &'c Cluster, faults: &Faults<'_>) -> anyhow::Result<Self> {
        let namespace = |name: &str| json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": name } });
        let both = [namespace(WEB), namespace(ELSEWHERE)];
        let both = json!({ "apiVersion": "v1", "kind": "List", "items": both });
        cluster.kubectl_with(&APPLY, Some(both.to_string().as_bytes()))?;
        let as_the_cart = [
            ("app.kubernetes.io/managed-by", "tenir"),
            ("tenir.dev/team", "shop"),
            ("tenir.dev/service", "cart"),
        ];
        Ok(Self {
            web: Caller::start(cluster, WEB, "visitor", &[])?,
            others: [
                Caller::start(cluster, ELSEWHERE, "stranger", &[]),
                Caller::start(cluster, ELSEWHERE, "dressed-as-the-cart", &as_the_cart),
                Caller::start(cluster, NAMESPACE, "without-a-label", &[]),
            ]
            .into_iter()
            .filter_map(|caller| faults.note(caller))
            .collect(),
        })
    }
}

/// The addresses of the copies of the checkout that are ready.
fn copies(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    let label = "tenir.dev/service=checkout";
    let pods = items(cluster, &["-n", NAMESPACE, "get", "pods", "-l", label])?;
    let ready = |pod: &&Value| {
        let conditions = pod["status"]["conditions"].as_array();
        let mut conditions = conditions.into_iter().flatten();
        pod["metadata"]["deletionTimestamp"].is_null()
            && conditions.any(|c| c["type"] == "Ready" && c["status"] == "True")
    };
    let ips = pods.iter().filter(ready);
    let ips: Vec<String> = ips
        .filter_map(|pod| Some(pod["status"]["podIP"].as_str()?.to_owned()))
        .collect();
    ensure!(!ips.is_empty(), "no copy of the checkout is ready");
    Ok(ips)
}

/// Before its proof is over, the checkout answers nobody but the checks: not
/// even a pod of the namespace that it is going to let in.
fn closed(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    world: &World<'_>,
    web: &Caller<'_>,
) -> anyhow::Result<()> {
    let proving =
        || -> anyhow::Result<bool> { Ok(world.version(CHECKOUT)?.phase == ServicePhase::Proving) };
    ensure!(proving()?, "the checkout is open while its scenarios run");
    let mut urls = vec![CHECKOUT_URL.to_owned(), CANDIDATE_URL.to_owned()];
    let ips = copies(cluster)?.into_iter();
    urls.extend(ips.map(|ip| format!("http://{ip}:8080/browse")));
    let mut none = 0;
    for url in &urls {
        if let Some(told) = faults.note(web.gets_none(url)) {
            trace.say(format!("{} asked {url}: {told}", web.who()));
            none += 1;
        }
    }
    ensure!(proving()?, "the checkout was opened meanwhile");
    if none == urls.len() {
        trace.say(format!(
            "CHECKED: while its scenarios run, the checkout's copies are ready and {} gets no answer, by either address or by a copy's own",
            web.who()
        ));
    }
    Ok(())
}

/// What the changelog has of the proof of the version that serves: the first
/// one passed, with a step for each scenario.
fn evidence(
    trace: &Trace,
    world: &World<'_>,
    workload: &str,
    scenarios: &[&str],
) -> anyhow::Result<()> {
    let id = world.version(workload)?.id;
    let stem = format!("prove-{}-{id}-", workload.replace('/', "-"));
    let record = world.record()?;
    let of_it = record
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with(&stem));
    let all: Vec<_> = of_it.map(|((_, id), entry)| (id, entry)).collect();
    let mut told = Vec::new();
    let mut well = false;
    for (name, entry) in &all {
        let path = format!("changelog/{}/{name}.yaml", lab());
        let text = record.files.get(&path).map(Vec::as_slice);
        let text = String::from_utf8_lossy(text.unwrap_or_default());
        trace.seen(&format!("{name}.yaml"), &text);
        for step in &entry.steps {
            let evidence: Vec<&str> = step.checks.iter().map(|c| c.evidence.as_str()).collect();
            trace.say(format!(
                "PROOF {name}: {}; {}",
                step.summary,
                evidence.join("; ")
            ));
        }
        let steps: Vec<&str> = entry.steps.iter().map(|s| s.id.as_str()).collect();
        well = entry.outcome == Some(Outcome::Done) && steps == scenarios;
        told.push(format!("{name} is {:?} with {steps:?}", entry.outcome));
    }
    ensure!(
        well && all.len() == 1,
        "{workload} was to be proven once, and to pass {scenarios:?}. The changelog has: {}",
        told.join(", ")
    );
    Ok(())
}

/// The cart's scenarios could not pass before the checkout was open, so they
/// waited for that, and its status said so. Its copies were up long before: the
/// checkout's waited for the Secret.
fn waited_for_the_checkout(trace: &Trace, world: &World<'_>) -> anyhow::Result<()> {
    const WAITED: &str = "its scenarios run once shop/checkout, which it may call, is open";
    let mut lines = world.lines(CART).iter();
    let line = lines.find(|line| line.says(WAITED));
    let line = line.with_context(|| {
        format!(
            "no line of the cart said \"{WAITED}\": {:?}",
            world.lines(CART)
        )
    })?;
    trace.say(format!(
        "CHECKED: until the checkout was open the cart was \"{}\"",
        line.because
    ));
    Ok(())
}

/// A caller is answered by a copy of the checkout, in the end: the last hop is
/// the address, which a node learns a moment after Argo CD has applied it.
async fn answered(trace: &Trace, caller: &Caller<'_>, url: &str) -> anyhow::Result<()> {
    let what = format!("{} is answered at {url}", caller.who());
    let got = wait_until(&what, minutes(1), || async {
        let got = caller.get(url)?;
        Ok(if got.status == 200 {
            Ok(got)
        } else {
            Err(got.told())
        })
    })
    .await?;
    // A cart passes on what the checkout said, with the checkout's copy in it.
    let body: Value = serde_json::from_str(&got.text).with_context(|| got.told())?;
    let from = body["copy"].as_str().unwrap_or_default();
    ensure!(
        from.starts_with("checkout-"),
        "{what} by no copy of the checkout: {}",
        got.told()
    );
    trace.say(format!("CHECKED: {what}, by {}: {}", got.copy, got.told()));
    Ok(())
}

fn refused(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    callers: &Callers<'_>,
) -> anyhow::Result<()> {
    let ip = copies(cluster)?.remove(0);
    let by_ip = format!("http://{ip}:8080/browse");
    // The same address answers whom the checkout lets in.
    let got = callers.web.get(&by_ip)?;
    if got.status != 200 {
        faults.add(format!(
            "{} asked a copy itself, and got {}",
            callers.web.who(),
            got.told()
        ));
    }
    for caller in &callers.others {
        let mut none = 0;
        for url in [CHECKOUT_URL, &by_ip] {
            if let Some(told) = faults.note(caller.gets_none(url)) {
                trace.say(format!("{} asked {url}: {told}", caller.who()));
                none += 1;
            }
        }
        if none == 2 {
            trace.say(format!("CHECKED: {} gets no answer", caller.who()));
        }
    }
    Ok(())
}

/// The status of a service that is kept, held to the cluster.
fn kept(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    world: &World<'_>,
    workload: &str,
) -> anyhow::Result<()> {
    let line = world.line(workload);
    let view = world.view(workload)?;
    let name = workload.rsplit('/').next().unwrap_or_default();
    let deployment = format!("{name}-{}", world.version(workload)?.id);
    let there = cluster.kubectl(&[
        "-n",
        NAMESPACE,
        "get",
        "deployment",
        &deployment,
        "-o",
        "json",
    ])?;
    let there: Value = serde_json::from_str(&there)?;
    let ready = there["status"]["readyReplicas"].as_u64().unwrap_or(0);
    if u64::from(view.ready) != ready || view.ready != view.wanted || view.wanted != 2 {
        faults.add(format!(
            "{workload} is said to have {} of {} copies, and {ready} are ready of the two that it is to have",
            view.ready, view.wanted
        ));
    }
    if !line.is_kept() || !line.says("serves its callers with 2 copies") {
        faults.add(format!(
            "{workload} is to be kept with two copies, and its line says \"{}: {}\"",
            line.state, line.because
        ));
    }
    let rounds: Vec<String> = view
        .rounds
        .iter()
        .map(|r| format!("{} {} of {}", r.scenario, r.passed, r.of))
        .collect();
    trace.say(format!(
        "READ: {workload} is {}: \"{}\"; {ready} copies are ready, its rounds are {}, the last at {}",
        line.state,
        line.because,
        rounds.join(", "),
        view.last_round.unwrap_or_default()
    ));
    Ok(())
}

/// A round of a service's schedule: when it ended, whether it passed, and
/// whether Kubernetes' own schedule made it.
struct Round {
    ended: jiff::Timestamp,
    passed: bool,
    scheduled: bool,
}

fn rounds(cluster: &Cluster, workload: &str) -> anyhow::Result<Vec<Round>> {
    let name = workload.rsplit('/').next().unwrap_or_default();
    let label = format!("tenir.dev/job=service-check,tenir.dev/checks={name}");
    let jobs = items(cluster, &["-n", NAMESPACE, "get", "jobs", "-l", &label])?;
    let round = |job: &Value| {
        let status = &job["status"];
        let failed = status["conditions"].as_array().into_iter().flatten();
        let failed = failed
            .filter(|c| c["type"] == "Failed" && c["status"] == "True")
            .find_map(|c| c["lastTransitionTime"].as_str());
        let done = status["completionTime"].as_str();
        Some(Round {
            ended: done.or(failed)?.parse().ok()?,
            passed: done.is_some(),
            scheduled: job["metadata"]["ownerReferences"][0]["kind"] == "CronJob",
        })
    };
    Ok(jobs.iter().filter_map(round).collect())
}

/// When the last round ended that the status counts. A keeper that has just
/// started knows of none.
fn last_round(world: &World<'_>, workload: &str) -> Option<jiff::Timestamp> {
    world.view(workload).ok()?.last_round?.parse().ok()
}

/// The keeper stands still for [`AWAY`] and starts again. Both services were
/// checked all that time, and are kept from its first word on.
async fn without_the_keeper(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    world: &mut World<'_>,
    open: &[&str],
) -> anyhow::Result<()> {
    let went = jiff::Timestamp::now();
    trace.say("the keeper stops");
    tokio::time::sleep(AWAY).await;
    let back = jiff::Timestamp::now();
    for workload in open {
        let Some(all) = faults.note(rounds(cluster, workload)) else {
            continue;
        };
        let meanwhile = all.iter().filter(|r| r.ended > went && r.ended <= back);
        let meanwhile: Vec<&Round> = meanwhile.collect();
        let good = meanwhile.iter().filter(|r| r.passed && r.scheduled).count();
        if good != meanwhile.len() || good < ROUNDS_MEANWHILE {
            faults.add(format!(
                "of {workload} {} rounds ended while the keeper was away, {good} of them passed and were started by its CronJob, and at least {ROUNDS_MEANWHILE} were to",
                meanwhile.len()
            ));
        } else {
            trace.say(format!(
                "CHECKED: {good} rounds of {workload} ran and passed while the keeper was away, each started by its CronJob"
            ));
        }
    }
    let before: Vec<usize> = open.iter().map(|w| world.lines(w).len()).collect();
    world.starts_again().await?;
    let back = world
        .until(
            "each is kept by a round that ran meanwhile",
            minutes(3),
            |w| {
                for workload in open {
                    let last = last_round(w, workload);
                    if !w.line(workload).is_kept() || last.is_none_or(|at| at <= went) {
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )
        .await;
    faults.note(back);
    for (workload, before) in open.iter().zip(before) {
        let since = &world.lines(workload)[before..];
        match since.iter().find(|line| !line.is_kept()) {
            Some(gap) => faults.add(format!(
                "after the keeper came back {workload} was \"{}: {}\", and nothing had happened to it",
                gap.state, gap.because
            )),
            None => trace.say(format!(
                "CHECKED: the keeper came back, and never said of {workload} that it is not kept"
            )),
        }
    }
    Ok(())
}

/// What no copy may do, nor a check: the Secrets, the pods and the Jobs of
/// their own namespace, and anything at all.
const NEVER: [&[&str]; 7] = [
    &["get", "secrets"],
    &["list", "secrets"],
    &["get", "configmaps"],
    &["list", "pods"],
    &["create", "pods"],
    &["create", "jobs.batch"],
    &["*", "*"],
];

fn pods_hold_nothing(cluster: &Cluster, trace: &Trace, faults: &Faults<'_>) -> anyhow::Result<()> {
    let label = "tenir.dev/service in (checkout,cart)";
    let pods = items(cluster, &["-n", NAMESPACE, "get", "pods", "-l", label])?;
    let mut all = Vec::new();
    if pods.len() < 4 {
        all.push(format!("only {} copies are there", pods.len()));
    }
    for pod in &pods {
        let wrong = wrong_with(pod);
        let name = pod["metadata"]["name"].as_str().unwrap_or_default();
        if !wrong.is_empty() {
            all.push(format!("the copy {name} {}", wrong.join(", and ")));
        }
    }
    for account in ["service", "tenir-scenario"] {
        let account = format!("system:serviceaccount:{NAMESPACE}:{account}");
        for ask in NEVER {
            let ask = [ask, &["--namespace", NAMESPACE]].concat();
            if faults.note(can(cluster, &account, &ask)) == Some(true) {
                all.push(format!("{account} may {}", ask.join(" ")));
            }
        }
    }
    if all.is_empty() {
        trace.say(format!(
            "CHECKED: none of the {} copies has a token, runs as root or may gain a right, their accounts and that of the checks may do nothing in Kubernetes, and only the checkout has a Secret, {SECRET}",
            pods.len()
        ));
    }
    for wrong in all {
        faults.add(wrong);
    }
    Ok(())
}

/// What a copy has that it may not have, in the words that follow its name.
fn wrong_with(pod: &Value) -> Vec<String> {
    let mut wrong = Vec::new();
    let spec = &pod["spec"];
    if spec["automountServiceAccountToken"] != false {
        wrong.push("mounts the token of its account".to_owned());
    }
    if spec["serviceAccountName"] != "service" {
        wrong.push(format!("runs as {}", spec["serviceAccountName"]));
    }
    let volumes = spec["volumes"].as_array().map_or(0, Vec::len);
    if volumes > 0 {
        wrong.push(format!("has {volumes} volumes"));
    }
    if spec["securityContext"]["runAsNonRoot"] != true {
        wrong.push("may run as root".to_owned());
    }
    let users = pod["status"]["containerStatuses"].as_array();
    for user in users
        .into_iter()
        .flatten()
        .map(|c| &c["user"]["linux"]["uid"])
    {
        // An older Kubernetes does not say who runs in a container.
        if user.as_i64() == Some(0) {
            wrong.push("runs as root".to_owned());
        }
    }
    let is_the_checkout = pod["metadata"]["labels"]["tenir.dev/service"] == "checkout";
    let mut secrets = Vec::new();
    for container in spec["containers"].as_array().into_iter().flatten() {
        if container["securityContext"]["allowPrivilegeEscalation"] != false {
            wrong.push("may gain a right".to_owned());
        }
        for from in container["envFrom"].as_array().into_iter().flatten() {
            wrong.push(format!("takes its environment from {from}"));
        }
        for variable in container["env"].as_array().into_iter().flatten() {
            let secret = &variable["valueFrom"]["secretKeyRef"]["name"];
            if let Some(secret) = secret.as_str() {
                let variable = variable["name"].as_str().unwrap_or_default();
                secrets.push(format!("{secret} as {variable}"));
            }
        }
    }
    let may: Vec<String> = is_the_checkout
        .then(|| format!("{SECRET} as {VARIABLE}"))
        .into_iter()
        .collect();
    if secrets != may {
        wrong.push(format!("has the Secrets {secrets:?}, and may have {may:?}"));
    }
    wrong
}

/// The value of the Secret is in no commit of the record, in nothing of
/// Tenir's own namespace, and in no other object beside the copies.
fn nobody_holds(
    cluster: &Cluster,
    trace: &Trace,
    faults: &Faults<'_>,
    world: &World<'_>,
    value: &str,
) -> anyhow::Result<()> {
    let bare = world.bare.display().to_string();
    let find = format!("-S{value}");
    let commits = task::run(
        "git",
        &["-C", &bare, "log", "--all", "--format=%h %s", &find],
    )
    .map_err(|_| anyhow::anyhow!("the record's history could not be searched"))?;
    let mut held = Vec::new();
    if !commits.is_empty() {
        held.push(format!("the record has the shop's key: {commits}"));
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(value);
    let holds = |text: &str| text.contains(value) || text.contains(&encoded);
    let kinds = "configmaps,pods,jobs,cronjobs,deployments,events";
    for (namespace, kinds) in [
        ("tenir-system", format!("secrets,{kinds}")),
        ("argocd", format!("secrets,{kinds}")),
        (NAMESPACE, kinds.to_owned()),
    ] {
        let all = cluster.kubectl(&["-n", namespace, "get", &kinds, "-o", "json"])?;
        if holds(&all) {
            held.push(format!("something in {namespace} has the shop's key"));
        }
    }
    let secrets = cluster.kubectl(&["-n", NAMESPACE, "get", "secrets", "-o", "name"])?;
    if secrets.trim() != format!("secret/{SECRET}") {
        held.push(format!(
            "{NAMESPACE} has other Secrets than the one that ops made: {secrets}"
        ));
    }
    if held.is_empty() {
        trace.say(format!(
            "CHECKED: the value of {SECRET} is in no commit of the record and in nothing of tenir-system, and {NAMESPACE} has no Secret but the one that ops made"
        ));
    }
    for held in held {
        faults.add(held);
    }
    Ok(())
}

/// What the whole way has to have been, once it is over.
fn judged(trace: &Trace, faults: &Faults<'_>, world: &World<'_>, built: usize) {
    for workload in [CHECKOUT, CART] {
        for line in world.lines(workload) {
            trace.say(format!(
                "THE TEAM READ: {workload} is {}: {}",
                line.state, line.because
            ));
        }
    }
    let asked: Vec<&String> = world
        .asked
        .values()
        .filter(|title| !common::a_build_step_for_ops(title))
        .collect();
    if asked.len() != 1 {
        faults.add(format!(
            "ops were to be asked once about the services, and were asked in {asked:?}"
        ));
    }
    let mut opened: Vec<&str> = world.opened[built..]
        .iter()
        .map(|(_, t)| t.as_str())
        .collect();
    for (number, title) in &world.opened {
        trace.say(format!("TENIR OPENED #{number}: {title}"));
    }
    opened.sort_unstable();
    let whole = [
        "Open shop/cart to its callers on lab",
        "Open shop/checkout to its callers on lab",
        "Place shop/cart on lab",
        "Place shop/checkout on lab",
    ];
    if opened != whole {
        faults.add(format!(
            "after the first build Tenir opened {opened:?}, and was to open {whole:?}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files that the scenario brings are whole: nobody has to complete
    /// them, and the cart needs no credential.
    #[test]
    fn both_services_are_ready_to_accept() {
        let (record, declared) = record_files().unwrap();
        let image = format!(
            "{}/tenir/samples/shop@sha256:{}",
            crate::images::registry(),
            "a".repeat(64)
        );
        let mut all = record;
        all.extend(with_the_image(declared, &image).unwrap());
        let record = model::written::snapshot(&all).unwrap();
        assert_eq!(record.workloads.len(), 2);
        let charter = &record.charters[&lab()];
        assert!(charter.registry().is_none());
        for (workload, dir) in &record.workloads {
            let missing = dir.workload.missing(dir.scenarios.len());
            assert!(missing.is_empty(), "{workload}: {missing:?}");
            let named = dir.workload.image.as_ref().unwrap().to_string();
            assert_eq!(named, image);
        }
    }

    #[test]
    fn a_build_brings_nothing_beside_argo_cd_and_tenir() {
        let set = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
        let before = Brought(BTreeMap::from([("namespaces", set(&["default"]))]));
        let now = Brought(BTreeMap::from([
            ("namespaces", set(&["default", "argocd", "ate-system"])),
            (
                "customresourcedefinitions",
                set(&["applications.argoproj.io", "workerpools.ate.dev"]),
            ),
            ("clusterroles", set(&["tenir-reader", "kserve-manager"])),
        ]));
        assert_eq!(
            now.since(&before).beside(),
            [
                "clusterroles/kserve-manager",
                "customresourcedefinitions/workerpools.ate.dev",
                "namespaces/ate-system"
            ]
        );
    }

    #[test]
    fn a_copy_has_no_token_no_root_and_no_other_secret() {
        let copy = |service: &str, env: Value| {
            json!({
                "metadata": { "labels": { "tenir.dev/service": service } },
                "spec": {
                    "serviceAccountName": "service",
                    "automountServiceAccountToken": false,
                    "securityContext": { "runAsNonRoot": true },
                    "containers": [{
                        "env": env,
                        "securityContext": { "allowPrivilegeEscalation": false },
                    }],
                },
                "status": { "containerStatuses": [{ "user": { "linux": { "uid": 10001 } } }] },
            })
        };
        let key = json!([{ "name": VARIABLE, "valueFrom": { "secretKeyRef": { "name": SECRET, "key": "token" } } }]);
        let good = copy("checkout", key.clone());
        assert!(wrong_with(&good).is_empty(), "{:?}", wrong_with(&good));
        assert!(wrong_with(&copy("cart", json!([]))).is_empty());
        assert_eq!(wrong_with(&copy("cart", key)).len(), 1);
        assert_eq!(wrong_with(&copy("checkout", json!([]))).len(), 1);
        let mut bad = good;
        bad["spec"]["automountServiceAccountToken"] = json!(null);
        bad["status"]["containerStatuses"][0]["user"]["linux"]["uid"] = json!(0);
        assert_eq!(wrong_with(&bad).len(), 2);
    }
}
