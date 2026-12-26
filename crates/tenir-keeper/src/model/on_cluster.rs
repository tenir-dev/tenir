// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper sees of models on the cluster, and what it starts there: the
//! Job that fetches a model's files (`tenir_packs::render::model_fetch`), and
//! the Jobs that prove a version (`tenir_packs::render::model_proof`).

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Event, Node, PersistentVolumeClaim, Pod};
use kube::api::{ApiResource, GroupVersionKind, ListParams, LogParams};
use serde_json::Value;
use tenir_cluster::{Reader, Writer};
use tenir_packs::render::model::SERVER_POD_LABEL;
use tenir_packs::render::model_door::{self, models_namespace, router_of};
use tenir_packs::render::model_fetch::FETCH_JOB_LABEL;
use tenir_packs::render::model_proof::PROOF_JOB_LABEL;
use tenir_packs::render::model_scale;
use tenir_record::Name;
use tenir_record::values::Timestamp;

use super::live::{Prometheus, Why};
use super::scale::{Copies, Scaler};
use super::server::{ended, is_ready, unplaced};
use crate::checks::waits::Seen;

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The fetches in the namespace of a team's models, or the proofs there.
#[derive(Debug, Clone, Default)]
pub struct Fetches {
    pub jobs: Vec<Job>,
    /// Their pods, and what tells why one of them does not start.
    pub there: Seen,
}

/// What the cluster says of the server of one version.
#[derive(Debug, Clone, PartialEq)]
pub enum Server {
    /// Every copy that the entry asks for answers, and so does the router.
    Ready,
    /// Not yet, and what there is of it, which tells what it waits for.
    Starting(Box<Shown>),
    /// The cluster does not let the keeper look, and what it says of that.
    Refused(String),
}

/// What there is of a server that is not ready.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shown {
    /// The conditions of its `LLMInferenceService`, as KServe writes them, or
    /// nothing while that object is not there.
    pub kserve: Option<Vec<Value>>,
    /// The pods of its server and of its router, and what their namespace says
    /// of them.
    pub there: Seen,
    /// The pods of the door in front of all models, read only once the server
    /// and its router are ready.
    pub door: Option<Vec<Pod>>,
    /// The cluster's nodes, read only while a pod of the server has none.
    pub nodes: Option<Vec<Node>>,
    /// The end of the log of the container that ended, where one did.
    pub log: Option<String>,
    /// The events or the log could not be read now, so it may look better than
    /// it is.
    pub unread: bool,
}

impl Shown {
    /// Whether nothing of the server and of its router is on the cluster.
    pub fn is_gone(&self) -> bool {
        self.kserve.is_none() && self.there.pods.is_empty() && self.door.is_none()
    }
}

/// The cluster, as far as models need it.
pub trait OnCluster: Send + Sync {
    /// The fetches of `team`'s models.
    fn fetches<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches>;
    /// The last lines of the log of a fetch's pod, or of a proof's.
    fn log<'a>(&'a self, team: &'a Name, pod: &'a str) -> Answer<'a, String>;
    /// Creates a fetch's Job, or a proof's.
    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()>;
    /// Deletes such a Job with its pods.
    fn delete<'a>(&'a self, team: &'a Name, job: &'a str) -> Answer<'a, ()>;
    /// Whether a node answers: nothing for one that is no longer there.
    fn node_answers<'a>(&'a self, node: &'a str) -> Answer<'a, Option<bool>>;
    /// The server of the version that is called `name` there, which has to
    /// have `copies`.
    fn server<'a>(&'a self, team: &'a Name, name: &'a str, copies: u32) -> Answer<'a, Server>;
    /// The proofs of `team`'s models.
    fn proofs<'a>(&'a self, _team: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async { Ok(Fetches::default()) })
    }
    /// The pods of the server of the version that is called `name` there, and
    /// of its router.
    fn pods_of<'a>(&'a self, _team: &'a Name, _name: &'a str) -> Answer<'a, Vec<Pod>> {
        Box::pin(async { Err("nobody can see them".to_owned()) })
    }
    /// The copies of the version that is called `name` there, and what changes
    /// their number.
    fn copies<'a>(&'a self, _team: &'a Name, _name: &'a str) -> Answer<'a, Copies> {
        Box::pin(async { Ok(Copies::default()) })
    }
    /// What [`Self::keep`] wrote down last of the proofs of `team`'s models.
    fn kept<'a>(&'a self, _team: &'a Name) -> Answer<'a, BTreeMap<String, String>> {
        Box::pin(async { Ok(BTreeMap::new()) })
    }
    /// Writes down what the keeper read of the proofs of `team`'s models, where
    /// it outlives their Jobs and pods.
    fn keep<'a>(
        &'a self,
        _team: &'a Name,
        _proofs: &'a BTreeMap<String, String>,
    ) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// The certificate of the authority that signs the door's, in PEM. Nothing
    /// while it is not there.
    fn door_ca(&self) -> Answer<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    /// The Prometheus at `address`, for what the callers of a model get. Nothing
    /// where nobody can ask it.
    fn prometheus(&self, _address: &str) -> Option<Result<Prometheus, Why>> {
        None
    }
    /// What the Prometheus at `address` answers to `query` for the time `at`.
    /// Nothing when it has no such number.
    fn number<'a>(
        &'a self,
        _address: &'a str,
        _query: &'a str,
        _at: Timestamp,
    ) -> Answer<'a, Option<f64>> {
        Box::pin(async { Err("nobody can ask it".to_owned()) })
    }
    /// The pods of the series that it answers with.
    fn pods_in<'a>(
        &'a self,
        _address: &'a str,
        _query: &'a str,
        _at: Timestamp,
    ) -> Answer<'a, Vec<String>> {
        Box::pin(async { Err("nobody can ask it".to_owned()) })
    }
}

/// The API server. The keeper reads with its own account, and writes only
/// where that account may.
pub struct Cluster {
    pub reader: Reader,
    pub writer: Writer,
}

/// The key of the door's certificate in its ConfigMap.
const CA_KEY: &str = "ca.crt";

/// Where the keeper runs, and may write ConfigMaps.
const OWN_NAMESPACE: &str = "tenir-system";

/// The ConfigMap there with what it read of a team's proofs.
fn proofs_of(team: &Name) -> String {
    format!("tenir-model-proofs-{team}")
}

/// How long Prometheus may take for one number.
const NUMBER_WITHIN: Duration = Duration::from_secs(5);

/// How much of a fetch's log is read: it says how far it is every ten
/// seconds, and why it failed at the end. The result of a proof is the last
/// line of its log.
const LINES: i64 = 20;

/// How much of the log of a server that ended is read. The reason comes before
/// the tracebacks of two processes, which take up to two hundred lines, and may
/// come before what the server says as it stops.
const LAST_LINES: i64 = 400;

/// The label with the name of the version, or of its router, on their pods.
pub(super) const POD_NAME_LABEL: &str = "app.kubernetes.io/name";

/// Whether a pod runs now. One that has ended says nothing of the next.
fn runs(pod: &Pod) -> bool {
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    phase == Some("Running")
}

pub(super) fn label<'a>(pod: &'a Pod, key: &str) -> Option<&'a str> {
    let labels = pod.metadata.labels.as_ref()?;
    labels.get(key).map(String::as_str)
}

/// The pods of the version called `name` and of its router.
fn of_version(name: &str) -> ListParams {
    let router = router_of(name);
    ListParams::default().labels(&format!("{POD_NAME_LABEL} in ({name},{router})"))
}

/// How many of `pods` are ready and are called `called`, of those with the
/// label `also` where one is given.
fn ready_ones(pods: &[Pod], called: &str, also: Option<(&str, &str)>) -> usize {
    let pods = pods.iter().filter(|p| is_ready(p));
    pods.filter(|p| label(p, POD_NAME_LABEL) == Some(called))
        .filter(|p| also.is_none_or(|(key, value)| label(p, key) == Some(value)))
        .count()
}

/// Whether one copy of the version called `name` can answer, by the pods of
/// the version and of its router.
pub(crate) fn one_answers(pods: &[Pod], name: &str) -> bool {
    ready_ones(pods, name, Some(SERVER_POD_LABEL)) > 0
        && ready_ones(pods, &router_of(name), None) > 0
}

impl Cluster {
    /// The Jobs with this label in the namespace of a team's models.
    fn jobs<'a>(&'a self, team: &'a Name, label: (&'a str, &'a str)) -> Answer<'a, Fetches> {
        Box::pin(async move {
            let namespace = models_namespace(team);
            let (key, value) = label;
            let of_fetches = ListParams::default().labels(&format!("{key}={value}"));
            let jobs = self.reader.list_in::<Job>(&namespace, &of_fetches).await;
            let jobs = jobs.map_err(|e| e.to_string())?.items;
            let pods = self.reader.list_in::<Pod>(&namespace, &of_fetches).await;
            let pods = pods.map_err(|e| e.to_string())?.items;
            let mut there = Seen {
                pods,
                ..Seen::default()
            };
            // Why one does not start is worth saying without them too.
            if !jobs.is_empty() && !there.pods.iter().any(runs) {
                let all = ListParams::default();
                let claims = self
                    .reader
                    .list_in::<PersistentVolumeClaim>(&namespace, &all)
                    .await;
                there.claims = claims.map(|l| l.items).unwrap_or_default();
                let events = self.reader.list_in::<Event>(&namespace, &all).await;
                there.events = events.map(|l| l.items).unwrap_or_default();
            }
            Ok(Fetches { jobs, there })
        })
    }
}

/// What the Prometheus at `address` answers to `query` for the time `at`.
async fn answer(address: &str, query: &str, at: Timestamp) -> Result<Value, String> {
    tenir_cluster::tls();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(NUMBER_WITHIN)
        .build()
        .map_err(|e| e.without_url().to_string())?;
    let at = at.to_string();
    let url = reqwest::Url::parse_with_params(
        &format!("{address}/api/v1/query"),
        [("query", query), ("time", &at)],
    );
    let answer = client.get(url.map_err(|e| e.to_string())?).send().await;
    let answer = answer.map_err(|e| e.without_url().to_string())?;
    let answer = answer.json::<Value>().await;
    answer.map_err(|e| e.without_url().to_string())
}

/// The series in Prometheus' answer.
fn series_in(answer: &Value) -> Result<&[Value], String> {
    if answer["status"] != "success" {
        let why = answer["error"].as_str().unwrap_or("it says no reason");
        return Err(format!("it did not take the question: {why}"));
    }
    let series = answer["data"]["result"].as_array();
    Ok(series.map_or(&[], Vec::as_slice))
}

/// The number in Prometheus' answer to a query that adds up to one series.
fn number_in(answer: &Value) -> Result<Option<f64>, String> {
    let number = series_in(answer)?.first();
    let number = number.and_then(|one| one["value"][1].as_str());
    let number = number.and_then(|n| n.parse::<f64>().ok());
    // Nothing divided by nothing is no number.
    Ok(number.filter(|n| n.is_finite()))
}

impl OnCluster for Cluster {
    fn fetches<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches> {
        self.jobs(team, FETCH_JOB_LABEL)
    }

    fn proofs<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches> {
        self.jobs(team, PROOF_JOB_LABEL)
    }

    fn pods_of<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Vec<Pod>> {
        Box::pin(async move {
            let namespace = models_namespace(team);
            let of = of_version(name);
            let pods = self.reader.list_in::<Pod>(&namespace, &of);
            Ok(pods.await.map_err(|e| e.to_string())?.items)
        })
    }

    fn copies<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Copies> {
        Box::pin(async move {
            let namespace = models_namespace(team);
            let of = model_scale::deployment_of(name);
            let deployment = self.reader.get_in::<Deployment>(&namespace, &of).await;
            let deployment = deployment.map_err(|e| e.to_string())?;
            let (group, version) = model_scale::API_VERSION.split_once('/').unwrap_or_default();
            let kind = GroupVersionKind::gvk(group, version, model_scale::KIND);
            let kind = ApiResource::from_gvk(&kind);
            // Where the cluster has no KEDA it has no such kind, which is none too.
            let scaler = self.reader.get_dynamic(&kind, Some(&namespace), name);
            let scaler = scaler.await.map_err(|e| e.to_string())?;
            let of = model_scale::autoscaler_of(name);
            let made = self
                .reader
                .get_in::<HorizontalPodAutoscaler>(&namespace, &of);
            let made = made.await.map_err(|e| e.to_string())?;
            let count = |n: i32| u32::try_from(n).unwrap_or(0);
            let status = deployment.as_ref().and_then(|d| d.status.as_ref());
            Ok(Copies {
                // Kubernetes writes one where nobody said a number.
                asked: (deployment.as_ref())
                    .map(|d| d.spec.as_ref().and_then(|s| s.replicas).map_or(1, count)),
                ready: status.and_then(|s| s.ready_replicas).map_or(0, count),
                scaler: Scaler::of(scaler.as_ref(), made.as_ref()),
            })
        })
    }

    fn kept<'a>(&'a self, team: &'a Name) -> Answer<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let name = proofs_of(team);
            let found = self.reader.get_in::<ConfigMap>(OWN_NAMESPACE, &name).await;
            let data = found.map_err(|e| e.to_string())?.and_then(|c| c.data);
            Ok(data.unwrap_or_default())
        })
    }

    fn keep<'a>(&'a self, team: &'a Name, proofs: &'a BTreeMap<String, String>) -> Answer<'a, ()> {
        Box::pin(async move {
            let name = proofs_of(team);
            let written = self.writer.write_config_map(OWN_NAMESPACE, &name, proofs);
            written.await.map_err(|e| e.to_string())
        })
    }

    fn door_ca(&self) -> Answer<'_, Option<String>> {
        Box::pin(async move {
            let (namespace, name) = (model_door::NAMESPACE, model_door::CA_CONFIG_MAP);
            let found = self.reader.get_in::<ConfigMap>(namespace, name).await;
            let data = found.map_err(|e| e.to_string())?.and_then(|c| c.data);
            Ok(data.and_then(|mut data| data.remove(CA_KEY)))
        })
    }

    fn prometheus(&self, address: &str) -> Option<Result<Prometheus, Why>> {
        Some(Prometheus::at(address))
    }

    fn number<'a>(
        &'a self,
        address: &'a str,
        query: &'a str,
        at: Timestamp,
    ) -> Answer<'a, Option<f64>> {
        Box::pin(async move { number_in(&answer(address, query, at).await?) })
    }

    fn pods_in<'a>(
        &'a self,
        address: &'a str,
        query: &'a str,
        at: Timestamp,
    ) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            let answer = answer(address, query, at).await?;
            let pods = series_in(&answer)?.iter();
            let pods = pods.filter_map(|one| one["metric"]["pod"].as_str());
            Ok(pods.map(str::to_owned).collect())
        })
    }

    fn log<'a>(&'a self, team: &'a Name, pod: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let last = LogParams {
                tail_lines: Some(LINES),
                ..LogParams::default()
            };
            let namespace = models_namespace(team);
            let log = self.reader.logs(&namespace, pod, &last).await;
            log.map_err(|e| e.to_string())
        })
    }

    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        Box::pin(async move {
            let started = self.writer.start_job(&models_namespace(team), job).await;
            started.map(|_| ()).map_err(|e| e.to_string())
        })
    }

    fn delete<'a>(&'a self, team: &'a Name, job: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let deleted = self.writer.delete_job(&models_namespace(team), job).await;
            deleted.map_err(|e| e.to_string())
        })
    }

    fn node_answers<'a>(&'a self, node: &'a str) -> Answer<'a, Option<bool>> {
        Box::pin(async move {
            let found = self.reader.get::<Node>(node).await;
            Ok(found.map_err(|e| e.to_string())?.map(|node| {
                let conditions = node.status.and_then(|s| s.conditions);
                conditions
                    .iter()
                    .flatten()
                    .any(|c| c.type_ == "Ready" && c.status == "True")
            }))
        })
    }

    /// KServe's word alone is not enough. It calls a service ready once its
    /// Deployment is available, and one with a single copy is that before it
    /// has a pod. The router is Tenir's own, which KServe does not look at.
    fn server<'a>(&'a self, team: &'a Name, name: &'a str, copies: u32) -> Answer<'a, Server> {
        Box::pin(async move {
            let kind = ApiResource::from_gvk(&GroupVersionKind::gvk(
                "serving.kserve.io",
                "v1alpha2",
                "LLMInferenceService",
            ));
            let namespace = models_namespace(team);
            let found = match self.reader.get_dynamic(&kind, Some(&namespace), name).await {
                Ok(found) => found,
                Err(why) if why.refused() => return Ok(Server::Refused(why.to_string())),
                Err(why) => return Err(why.to_string()),
            };
            let kserve = found.map(|server| {
                let conditions = server.data["status"]["conditions"].as_array().cloned();
                conditions.unwrap_or_default()
            });
            let router = router_of(name);
            let both = of_version(name);
            let pods = match self.reader.list_in::<Pod>(&namespace, &both).await {
                Ok(pods) => pods.items,
                Err(why) if why.refused() => return Ok(Server::Refused(why.to_string())),
                Err(why) => return Err(why.to_string()),
            };
            let kserve_says_so = kserve.iter().flatten();
            let kserve_says_so = kserve_says_so
                .filter(|c| c["type"] == "Ready" && c["status"] == "True")
                .count()
                > 0;
            let ready = kserve_says_so
                && ready_ones(&pods, name, Some(SERVER_POD_LABEL)) >= copies.max(1) as usize
                && ready_ones(&pods, &router, None) > 0;
            let mut shown = Shown {
                kserve,
                there: Seen {
                    pods,
                    ..Seen::default()
                },
                ..Shown::default()
            };
            let namespace = if ready {
                model_door::NAMESPACE
            } else {
                &namespace
            };
            if ready {
                let door = format!("{POD_NAME_LABEL}={}", model_door::SERVICE);
                let door = ListParams::default().labels(&door);
                // Nothing can call it before the door is there too. Without an
                // answer, what is known of the server itself stands.
                match self.reader.list_in::<Pod>(namespace, &door).await {
                    Ok(door) if !door.items.iter().any(is_ready) => shown.door = Some(door.items),
                    _ => return Ok(Server::Ready),
                }
            }
            // What follows only says why, and that is worth saying without all
            // of it.
            let all = ListParams::default();
            let events = self.reader.list_in::<Event>(namespace, &all).await;
            shown.unread = events.is_err();
            shown.there.events = events.map(|l| l.items).unwrap_or_default();
            if ready {
                return Ok(Server::Starting(Box::new(shown)));
            }
            let claims = self
                .reader
                .list_in::<PersistentVolumeClaim>(namespace, &all)
                .await;
            shown.there.claims = claims.map(|l| l.items).unwrap_or_default();
            if shown.there.pods.iter().any(unplaced) {
                let nodes = self.reader.list::<Node>(&all).await;
                shown.nodes = nodes.ok().map(|l| l.items);
            }
            if let Some(ended) = ended(&shown.there.pods, name) {
                let last = LogParams {
                    container: Some(ended.container),
                    previous: ended.runs_again,
                    tail_lines: Some(LAST_LINES),
                    ..LogParams::default()
                };
                let log = self.reader.logs(namespace, &ended.pod, &last).await;
                shown.unread |= log.is_err();
                shown.log = log.ok();
            }
            Ok(Server::Starting(Box::new(shown)))
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The answers are as Prometheus v3.17.0 writes them (web/api/v1/api.go).
    #[test]
    fn a_number_is_read_from_prometheus() {
        let vector = |result: Value| json!({ "status": "success", "data": { "resultType": "vector", "result": result } });
        let one = |n: &str| vector(json!([{ "metric": {}, "value": [1_798_100_000.5, n] }]));
        assert_eq!(number_in(&one("0.41")), Ok(Some(0.41)));
        assert_eq!(number_in(&one("NaN")), Ok(None));
        assert_eq!(number_in(&vector(json!([]))), Ok(None));
        let refused = json!({ "status": "error", "errorType": "bad_data", "error": "parse error" });
        let why = "it did not take the question: parse error";
        assert_eq!(number_in(&refused), Err(why.to_owned()));
    }
}
