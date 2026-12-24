// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper sees of models on the cluster, and the one thing that it
//! starts there: the Job that fetches a model's files
//! (`tenir_packs::render::model_fetch`).

use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Event, Node, PersistentVolumeClaim, Pod};
use kube::api::{ApiResource, GroupVersionKind, ListParams, LogParams};
use tenir_cluster::{Reader, Writer};
use tenir_packs::render::model_door::models_namespace;
use tenir_packs::render::model_fetch::FETCH_JOB_LABEL;
use tenir_record::Name;

use crate::checks::waits::Seen;

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The fetches in the namespace of a team's models.
#[derive(Debug, Clone, Default)]
pub struct Fetches {
    pub jobs: Vec<Job>,
    /// Their pods, and what tells why one of them does not start.
    pub there: Seen,
}

/// What the cluster says of the server of one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Server {
    Ready,
    /// Not yet, and what it waits for, where that is known.
    Starting(Option<String>),
}

/// The cluster, as far as models need it.
pub trait OnCluster: Send + Sync {
    /// The fetches of `team`'s models.
    fn fetches<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches>;
    /// The last lines of the log of a fetch's pod.
    fn log<'a>(&'a self, team: &'a Name, pod: &'a str) -> Answer<'a, String>;
    /// Creates a fetch's Job.
    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()>;
    /// Deletes a fetch's Job with its pods.
    fn delete<'a>(&'a self, team: &'a Name, job: &'a str) -> Answer<'a, ()>;
    /// Whether a node answers: nothing for one that is no longer there.
    fn node_answers<'a>(&'a self, node: &'a str) -> Answer<'a, Option<bool>>;
    /// The server of the version that is called `name` there.
    fn server<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Server>;
}

/// The API server. The keeper reads with its own account, and writes only
/// where that account may.
pub struct Cluster {
    pub reader: Reader,
    pub writer: Writer,
}

/// How much of a fetch's log is read: it says how far it is every ten
/// seconds, and why it failed at the end.
const LINES: i64 = 20;

/// Whether a pod has started its container.
fn runs(pod: &Pod) -> bool {
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    phase.is_some_and(|phase| phase != "Pending")
}

impl OnCluster for Cluster {
    fn fetches<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async move {
            let namespace = models_namespace(team);
            let (key, value) = FETCH_JOB_LABEL;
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

    fn server<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Server> {
        Box::pin(async move {
            let kind = ApiResource::from_gvk(&GroupVersionKind::gvk(
                "serving.kserve.io",
                "v1alpha2",
                "LLMInferenceService",
            ));
            let namespace = models_namespace(team);
            let found = self.reader.get_dynamic(&kind, Some(&namespace), name).await;
            let found = found.map_err(|e| e.to_string())?;
            let ready = found.is_some_and(|server| {
                let conditions = server.data["status"]["conditions"].as_array().cloned();
                conditions
                    .iter()
                    .flatten()
                    .any(|c| c["type"] == "Ready" && c["status"] == "True")
            });
            Ok(if ready {
                Server::Ready
            } else {
                Server::Starting(None)
            })
        })
    }
}
