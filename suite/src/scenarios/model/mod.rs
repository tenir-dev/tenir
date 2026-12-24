// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What every scenario of models asks of a model that serves, whoever wrote
//! the record's `platform.yaml`: the scenario itself, or the keeper.
//!
//! [`Served::in_record`] reads the model from the record, [`Callers::start`]
//! puts the callers' pods on the cluster, and [`serves`] checks the model
//! from the outside: its answers, its refusals, its priorities, the router's
//! choice, Prometheus' view of it, and the ways around the door. [`watch`]
//! keeps what a run saw, and [`caller`] is a pod that calls.

pub mod caller;
pub mod watch;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{door, model, model_door};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::platform::Platform;

use self::caller::Caller;
use self::watch::Trace;
use super::common::{self, lab};
use crate::cluster::{Cluster, wait_until};

pub const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// The account that no model of the suite names.
const STRANGER: &str = "stranger";

/// Where Prometheus answers, and the first tokens that a router counted, as
/// Prometheus keeps them.
const PROMETHEUS: (&str, &str, u16) = ("tenir-prometheus", "svc/prometheus", 9090);
const FIRST_PIECES: &str = "llm_d_epp_request_ttft_seconds_count";

pub fn minutes(n: u64) -> Duration {
    Duration::from_secs(60 * n)
}

/// A model of the record, one of its versions, and the names of that
/// version's objects.
pub struct Served {
    pub model: PlacedModel,
    pub version: ModelVersion,
    pub namespace: String,
    pub name: String,
    pub pods: String,
    pub router: String,
    /// The version of the door's routes that this platform renders.
    pub routes: String,
}

impl Served {
    /// The model as the head of the record's main branch places it.
    pub fn in_record(
        repository: &Path,
        packs: &Index,
        team: &str,
        model: &str,
    ) -> anyhow::Result<Self> {
        let record = common::head_record(repository)?;
        let platform = record
            .platforms
            .get(&lab())
            .context("the record has no platform.yaml")?;
        Self::of(platform, packs, team, model)
    }

    /// The version is the one that most of the calls go to: the only one, when
    /// it is still being proven and has none.
    pub fn of(platform: &Platform, packs: &Index, team: &str, model: &str) -> anyhow::Result<Self> {
        let model = platform
            .models
            .iter()
            .find(|m| m.team.to_string() == team && m.name.to_string() == model)
            .with_context(|| format!("the platform places no model {team}/{model}"))?;
        let version = model
            .versions
            .iter()
            .max_by_key(|version| version.weight)
            .context("the model has no version")?;
        Ok(Self {
            namespace: model_door::models_namespace(&model.team),
            name: model_door::version_name(model, version),
            pods: model_door::pods_service(model, version),
            router: model_door::router_service(model, version),
            routes: model_door::routes_version(platform, packs),
            model: model.clone(),
            version: version.clone(),
        })
    }

    /// Where the model's callers find it at the door.
    pub fn address(&self) -> String {
        format!("{}/{}", self.model.team, self.model.name)
    }

    /// Where the proof of this version finds it, and nobody else.
    pub fn address_of_version(&self) -> String {
        format!("{}@{}", self.address(), self.version.id)
    }

    /// The name that a request gives as its `model`.
    pub fn called(&self) -> String {
        self.model.served_name.to_string()
    }

    /// The model's classes, each with its priority at the router.
    pub fn priorities(&self) -> Vec<(String, i32)> {
        model::priorities(&self.model.classes)
            .into_iter()
            .map(|(class, priority)| (class.to_string(), priority))
            .collect()
    }
}

/// The pods that call: one as an account that the model names, one as an
/// account that it does not name, and one beside the model, as the account of
/// the version's proof.
pub struct Callers<'a> {
    pub named: Caller<'a>,
    pub stranger: Caller<'a>,
    pub beside: Caller<'a>,
}

impl<'a> Callers<'a> {
    pub fn start(cluster: &'a Cluster, trace: &'a Trace, served: &Served) -> anyhow::Result<Self> {
        // A caller is written pod:<namespace>/<service account>.
        let (namespace, named) = served
            .model
            .callers
            .iter()
            .find_map(|caller| {
                let caller = caller.to_string();
                let (namespace, name) = caller.strip_prefix("pod:")?.split_once('/')?;
                Some((namespace.to_owned(), name.to_owned()))
            })
            .context("the model names no pod's account")?;
        let authority = cluster.kubectl(&[
            "-n",
            model_door::NAMESPACE,
            "get",
            "configmap",
            model_door::CA_CONFIG_MAP,
            "-o",
            "jsonpath={.data.ca\\.crt}",
        ])?;
        ensure!(
            authority.contains("BEGIN CERTIFICATE"),
            "the door's authority is not in the ConfigMap {}",
            model_door::CA_CONFIG_MAP
        );
        let identity = |name: &str| {
            json!({
                "apiVersion": "v1",
                "kind": "ServiceAccount",
                "metadata": { "name": name, "namespace": namespace },
            })
        };
        let objects = json!({ "apiVersion": "v1", "kind": "List", "items": [
            { "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": namespace } },
            identity(&named),
            identity(STRANGER),
        ] });
        cluster.kubectl_with(&APPLY, Some(objects.to_string().as_bytes()))?;
        let start = |namespace: &str, runs_as: &str, name: &str| {
            Caller::start(cluster, trace, namespace, runs_as, name, &authority)
        };
        Ok(Self {
            named: start(&namespace, &named, &named)?,
            stranger: start(&namespace, STRANGER, STRANGER)?,
            // The pod of a real proof may have the account's name.
            beside: start(
                &served.namespace,
                model_door::PROOF_ACCOUNT,
                "beside-the-model",
            )?,
        })
    }
}

/// Checks a model that serves, from the outside:
///
/// - the caller that it names gets a streamed answer, in each of its classes;
/// - a caller that it does not name is refused;
/// - each class reaches the router as its priority;
/// - each answered request went to the pod that the router picked;
/// - Prometheus reads every number that Tenir takes from it;
/// - no pod reaches the model's server or its router around the door.
pub async fn serves(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &Callers<'_>,
) -> anyhow::Result<()> {
    door_holds(cluster, trace, &served.routes).await?;
    let (address, called) = (served.address(), served.called());
    let (named, stranger) = (&callers.named, &callers.stranger);
    let classes = served.priorities();
    let (first, _) = classes.first().context("the model has no class")?;

    let answer = named
        .until(
            "the named caller is answered",
            &address,
            &called,
            first,
            200,
        )
        .await?;
    trace.say(format!(
        "CHECKED: the caller that the model names, {}/{}, gets a streamed answer through the door: {}",
        named.namespace,
        named.name,
        answer.streamed()?
    ));
    let mut answered = vec![answer.id()?];

    let answer = stranger.ask(&address, &called, first)?;
    ensure!(
        answer.status == 403 && answer.refusal() == "caller_not_allowed",
        "an account that the model does not name got HTTP {}: {}",
        answer.status,
        answer.body()
    );
    trace.say(format!(
        "CHECKED: {}/{}, which it does not name, is refused (403, caller_not_allowed)",
        stranger.namespace, stranger.name
    ));

    let before = numbers(cluster, served).await?;
    for (class, _) in &classes {
        let answer = named.ask(&address, &called, class)?;
        answer
            .streamed()
            .with_context(|| format!("the class {class}"))?;
        answered.push(answer.id()?);
    }
    let after = wait_until(
        "the router counts a request more for each class",
        minutes(1),
        || async {
            let now = numbers(cluster, served).await?;
            let missing: Vec<String> = classes
                .iter()
                .filter(|(_, p)| counted(&now, *p) < counted(&before, *p) + 1.0)
                .map(|(class, p)| {
                    format!(
                        "{class}, priority {p}: {} before and {} now",
                        counted(&before, *p),
                        counted(&now, *p)
                    )
                })
                .collect();
            Ok(if missing.is_empty() {
                Ok(now)
            } else {
                Err(missing.join("; "))
            })
        },
    )
    .await?;
    trace.write("router-metrics.txt", &after);
    trace.say(format!(
        "CHECKED: the class that a request names reaches the router as its priority: {}",
        classes
            .iter()
            .map(|(class, priority)| format!("{class} {priority}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));

    picked(cluster, trace, &answered).await?;
    prometheus(cluster, trace, served).await?;
    around_the_door(cluster, trace, served, &[named, &callers.beside]).await
}

/// Does it again after a pause when it fails, four times in all: a
/// port-forward can end before it forwarded, or lose its pod.
pub async fn again<T, F, Fut>(what: &str, mut act: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    for pause in [2, 5, 10] {
        match act().await {
            Ok(done) => return Ok(done),
            Err(e) => println!("  {what}, tried again in {pause} s: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
    act().await.with_context(|| what.to_owned())
}

/// The status and the text at a port of a pod or a Service. A port-forward
/// enters the pod, so no policy stands in its way.
async fn read(
    cluster: &Cluster,
    namespace: &str,
    target: &str,
    port: u16,
    path: &str,
) -> anyhow::Result<(u16, String)> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    let what = format!("reading {path} of {namespace}/{target}:{port}");
    again(&what, || async {
        let forward = cluster.port_forward(namespace, target, port)?;
        let url = format!("http://127.0.0.1:{}{path}", forward.port);
        let answer = client.get(url).send().await?;
        Ok((answer.status().as_u16(), answer.text().await?))
    })
    .await
}

/// The same, when only an answer with 200 will do.
async fn text(
    cluster: &Cluster,
    namespace: &str,
    target: &str,
    port: u16,
    path: &str,
) -> anyhow::Result<String> {
    let (status, text) = read(cluster, namespace, target, port, path).await?;
    ensure!(
        status == 200,
        "{namespace}/{target}:{port}{path} answered HTTP {status}: {text}"
    );
    Ok(text)
}

/// Waits until each pod of the door answers that it holds these routes. The
/// door's pods load them at different moments after Argo CD applied them, and
/// a question goes to any of the pods.
pub async fn door_holds(cluster: &Cluster, trace: &Trace, version: &str) -> anyhow::Result<()> {
    let path = format!("{}{version}", door::STATUS_ROUTES);
    let pods = wait_until(
        &format!("every pod of the door holds the routes {version}"),
        minutes(5),
        || async {
            let (pods, wanted) = match door_pods(cluster) {
                Ok(found) => found,
                Err(e) => return Ok(Err(format!("{e:#}"))),
            };
            if pods.len() != wanted {
                return Ok(Err(format!("{} of {wanted} pods run", pods.len())));
            }
            for pod in &pods {
                let target = format!("pod/{pod}");
                match read(
                    cluster,
                    model_door::NAMESPACE,
                    &target,
                    door::STATUS_PORT,
                    &path,
                )
                .await
                {
                    Ok((200, _)) => {}
                    Ok((status, _)) => return Ok(Err(format!("{pod} answers {status}"))),
                    Err(e) => return Ok(Err(format!("{pod}: {e:#}"))),
                }
            }
            Ok(Ok(pods))
        },
    )
    .await?;
    trace.say(format!(
        "the door's pods hold the routes {version}: {}",
        pods.join(", ")
    ));
    Ok(())
}

/// The door's pods that run and stay, and how many there are to be.
fn door_pods(cluster: &Cluster) -> anyhow::Result<(Vec<String>, usize)> {
    let get = |args: &[&str]| -> anyhow::Result<Value> {
        let within = ["-n", model_door::NAMESPACE, "get", "-o", "json"];
        let text = cluster.kubectl(&[&within[..], args].concat())?;
        Ok(serde_json::from_str(&text)?)
    };
    let deployment = get(&["deployment", model_door::DEPLOYMENT])?;
    let wanted = deployment["spec"]["replicas"]
        .as_u64()
        .context("the door's Deployment has no replicas")?;
    let pods = get(&["pods", "-l", &door_label()])?;
    let running = pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| {
            pod["metadata"]["deletionTimestamp"].is_null() && pod["status"]["phase"] == "Running"
        })
        .filter_map(|pod| Some(pod["metadata"]["name"].as_str()?.to_owned()))
        .collect();
    Ok((running, usize::try_from(wanted)?))
}

fn door_label() -> String {
    format!("app.kubernetes.io/name={}", model_door::DEPLOYMENT)
}

/// Checks in the door's log that each of these requests, by its id, went to
/// the pod that the router picked for it. Without a pick the door would still
/// answer, from any pod of the model.
pub async fn picked(cluster: &Cluster, trace: &Trace, answered: &[String]) -> anyhow::Result<()> {
    // The door writes its log a while after the answer.
    wait_until(
        "the door's log has each answered request",
        minutes(1),
        || async {
            let log = cluster.kubectl(&[
                "-n",
                model_door::NAMESPACE,
                "logs",
                "-l",
                &door_label(),
                "-c",
                "envoy",
                "--tail=-1",
            ]);
            Ok(match log {
                Ok(log) => {
                    let wrong = not_picked(&log, answered);
                    if wrong.is_empty() {
                        Ok(())
                    } else {
                        Err(wrong.join("; "))
                    }
                }
                Err(e) => Err(format!("{e:#}")),
            })
        },
    )
    .await?;
    trace.say(format!(
        "CHECKED: the router picked the pod that answered, for each of {} answered requests",
        answered.len()
    ));
    Ok(())
}

/// The requests that the log does not show at the pod picked for them.
fn not_picked(log: &str, answered: &[String]) -> Vec<String> {
    let lines: BTreeMap<String, Value> = log
        .lines()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).ok()?;
            Some((line["id"].as_str()?.to_owned(), line))
        })
        .collect();
    answered
        .iter()
        .filter_map(|id| {
            let Some(line) = lines.get(id) else {
                return Some(format!("the request {id} is not in the door's log"));
            };
            let (picked, pod) = (&line["picked"], &line["pod"]);
            let is_set = picked.as_str().is_some_and(|p| !p.is_empty() && p != "-");
            (!is_set || picked != pod)
                .then(|| format!("the router picked {picked} for {id}, and {pod} answered"))
        })
        .collect()
}

/// Checks that Prometheus reads the door, the routers and the servers, and
/// that it holds the first tokens of each class of this version, which is
/// what Tenir judges a model by.
async fn prometheus(cluster: &Cluster, trace: &Trace, served: &Served) -> anyhow::Result<()> {
    let (pods, _) = door_pods(cluster)?;
    for pod in &pods {
        let numbers = text(
            cluster,
            model_door::NAMESPACE,
            &format!("pod/{pod}"),
            door::STATUS_PORT,
            model_door::STATUS_METRICS,
        )
        .await?;
        trace.write(&format!("door/{pod}-metrics.txt"), &numbers);
    }
    let jobs = [
        ("tenir-door", pods.len()),
        ("tenir-routers", 1),
        ("tenir-servers", 1),
    ];
    let priorities: Vec<i32> = served.priorities().into_iter().map(|(_, p)| p).collect();
    let ask = |path: String, kept: &'static str| async move {
        let (namespace, service, port) = PROMETHEUS;
        let answer = text(cluster, namespace, service, port, &path).await?;
        trace.write(&format!("prometheus/{kept}.json"), &answer);
        anyhow::Ok(serde_json::from_str::<Value>(&answer)?)
    };
    wait_until(
        "Prometheus reads each job and each class",
        minutes(5),
        || async {
            let targets = ask("/api/v1/targets?state=active".into(), "targets").await?;
            let series = ask(
                format!("/api/v1/query?query={FIRST_PIECES}"),
                "first-tokens",
            )
            .await?;
            let mut wrong = down(&targets, &jobs);
            wrong.extend(
                unseen(&series, &served.name, &priorities)
                    .iter()
                    .map(|p| format!("no first token of priority {p} for {}", served.name)),
            );
            Ok(if wrong.is_empty() {
                Ok(())
            } else {
                Err(wrong.join("; "))
            })
        },
    )
    .await?;
    trace.say(format!(
        "CHECKED: Prometheus reads {}, every target up, and the time to the first token at the priorities {priorities:?}",
        jobs.map(|(job, _)| job).join(", ")
    ));
    Ok(())
}

/// The targets that Prometheus cannot read, whatever their job, and the jobs
/// that have fewer targets than there are to read.
fn down(targets: &Value, jobs: &[(&str, usize)]) -> Vec<String> {
    let active: Vec<&Value> = targets["data"]["activeTargets"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let mut wrong: Vec<String> = active
        .iter()
        .filter(|target| target["health"] != "up")
        .map(|target| {
            format!(
                "{} at {} is {}: {}",
                target["labels"]["job"], target["scrapeUrl"], target["health"], target["lastError"]
            )
        })
        .collect();
    for (job, wanted) in jobs {
        let found = active
            .iter()
            .filter(|target| target["labels"]["job"] == *job)
            .count();
        if found < *wanted {
            wrong.push(format!("{job} has {found} targets of {wanted}"));
        }
    }
    wrong
}

/// The priorities for which the version has no first token.
fn unseen(series: &Value, version: &str, priorities: &[i32]) -> Vec<i32> {
    priorities
        .iter()
        .copied()
        .filter(|priority| {
            !series["data"]["result"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|one| {
                    one["metric"]["version"] == version
                        && one["metric"]["priority"]
                            .as_str()
                            .and_then(|p| p.parse::<i32>().ok())
                            == Some(*priority)
                        && one["value"][1]
                            .as_str()
                            .and_then(|n| n.parse::<f64>().ok())
                            .is_some_and(|n| n > 0.0)
                })
        })
        .collect()
}

/// The router's own numbers.
async fn numbers(cluster: &Cluster, served: &Served) -> anyhow::Result<String> {
    let router = format!("svc/{}", served.router);
    text(cluster, &served.namespace, &router, 9090, "/metrics").await
}

/// How many requests the router counted with this priority.
fn counted(metrics: &str, priority: i32) -> f64 {
    let label = format!("priority=\"{priority}\"");
    metrics
        .lines()
        .filter(|line| line.starts_with("llm_d_epp_request_total{") && line.contains(&label))
        .filter_map(|line| line.rsplit(' ').next()?.parse::<f64>().ok())
        .sum()
}

/// From the callers' pods, one of them the model's own named caller and one
/// in the namespace of the team's models, tries the model's server and its
/// router themselves.
///
/// Both listen: they are asked first by a way that enters their pods. Then
/// only a try that runs out of time counts as held off by the policies, since
/// a closed port would refuse at once.
async fn around_the_door(
    cluster: &Cluster,
    trace: &Trace,
    served: &Served,
    callers: &[&Caller<'_>],
) -> anyhow::Result<()> {
    let engine = text(
        cluster,
        &served.namespace,
        &format!("svc/{}", served.pods),
        model_door::POD_PORT,
        "/metrics",
    )
    .await
    .context("the model's server, asked in its own pod")?;
    trace.write("engine-metrics.txt", &engine);
    ensure!(
        engine.contains("vllm:num_requests_waiting"),
        "the server shows none of the numbers that the router reads"
    );
    let address = |label: &str| -> anyhow::Result<String> {
        let ip = cluster.kubectl(&[
            "-n",
            &served.namespace,
            "get",
            "pods",
            "-l",
            label,
            "--field-selector=status.phase=Running",
            "-o",
            "jsonpath={.items[0].status.podIP}",
        ])?;
        ensure!(
            !ip.trim().is_empty(),
            "no running pod has the label {label}"
        );
        Ok(ip.trim().to_owned())
    };
    let server = address(&format!(
        "app.kubernetes.io/name={},kserve.io/component=workload",
        served.name
    ))?;
    let router = address(&format!("app.kubernetes.io/name={}", served.router))?;
    let tries = [
        format!("http://{server}:{}/v1/models", model_door::POD_PORT),
        format!("http://{router}:{}/", model_door::ROUTER_PORT),
        format!("http://{router}:9090/metrics"),
    ];
    let mut reached = Vec::new();
    for caller in callers {
        for url in &tries {
            let (code, status) = caller.reach(url)?;
            let line = format!(
                "{}/{} at {url}: curl ended with {code}, HTTP {status}",
                caller.namespace, caller.name
            );
            trace.say(&line);
            // 28 is curl's own word for a try that ran out of time.
            if code != 28 {
                reached.push(line);
            }
        }
    }
    ensure!(
        reached.is_empty(),
        "a pod got around the door: {}",
        reached.join("; ")
    );
    trace.say("CHECKED: neither the model's own caller nor a pod beside the model reaches its server or its router around the door: every try runs out of time");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_router_counts_requests_by_priority() {
        let metrics = r#"# TYPE llm_d_epp_request_total counter
llm_d_epp_request_total{fairness_id="a",model_name="m",priority="100",target_model_name="m"} 2
llm_d_epp_request_total{fairness_id="b",model_name="m",priority="100",target_model_name="m"} 1
llm_d_epp_request_total{fairness_id="a",model_name="m",priority="-10",target_model_name="m"} 4
llm_d_epp_request_error_total{fairness_id="a",model_name="m",priority="100",target_model_name="m"} 9
"#;
        assert_eq!(counted(metrics, 100), 3.0);
        assert_eq!(counted(metrics, -10), 4.0);
        assert_eq!(counted(metrics, 10), 0.0);
    }

    #[test]
    fn an_answered_request_went_to_the_pod_that_was_picked() {
        let log = r#"[2026-12-24 05:30:00.000][1][info][main] starting
{"id":"a","code":200,"picked":"10.244.0.32:8000","pod":"10.244.0.32:8000"}
{"id":"b","code":200,"picked":"10.244.0.32:8000","pod":"10.244.0.33:8000"}
{"id":"c","code":200,"picked":null,"pod":"10.244.0.32:8000"}
{"id":"d","code":200,"picked":null,"pod":null}
"#;
        let wrong = |id: &str| not_picked(log, &[id.to_owned()]);
        assert!(wrong("a").is_empty());
        assert_eq!(
            wrong("b"),
            ["the router picked \"10.244.0.32:8000\" for b, and \"10.244.0.33:8000\" answered"]
        );
        assert_eq!(wrong("c").len(), 1);
        assert_eq!(wrong("d").len(), 1);
        assert_eq!(wrong("e"), ["the request e is not in the door's log"]);
    }

    #[test]
    fn prometheus_reads_every_target_and_every_class() {
        let target = |job: &str, health: &str| {
            json!({
                "labels": { "job": job }, "health": health,
                "scrapeUrl": "http://10.0.0.1/metrics", "lastError": "timed out",
            })
        };
        let of = |targets: Vec<Value>| json!({ "data": { "activeTargets": targets } });
        let jobs = [("tenir-door", 2), ("tenir-routers", 1)];
        let door = target("tenir-door", "up");
        let whole = of(vec![
            door.clone(),
            door.clone(),
            target("tenir-routers", "up"),
        ]);
        assert!(down(&whole, &jobs).is_empty());
        let part = of(vec![door, target("tenir-routers", "down")]);
        assert_eq!(
            down(&part, &jobs),
            [
                "\"tenir-routers\" at \"http://10.0.0.1/metrics\" is \"down\": \"timed out\"",
                "tenir-door has 1 targets of 2"
            ]
        );
        assert_eq!(down(&Value::Null, &jobs).len(), 2);

        let one = |version: &str, priority: &str, count: &str| {
            json!({
                "metric": { "version": version, "priority": priority },
                "value": [1.0, count],
            })
        };
        let series = json!({ "data": { "result": [
            one("m-1", "100", "3"), one("m-1", "90", "0"), one("m-2", "-10", "1"),
        ] } });
        assert_eq!(unseen(&series, "m-1", &[100, 90, -10]), [90, -10]);
    }
}
