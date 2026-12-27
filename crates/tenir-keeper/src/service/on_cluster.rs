// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper sees of services on the cluster, and what it starts there:
//! the Job that proves a version ([`tenir_packs::render::service::checks`]).

use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{Event, Namespace, Pod, Service};
use kube::api::ListParams;
use tenir_cluster::jobs::{JobState, result_of};
use tenir_cluster::{Reader, Writer};
use tenir_packs::render::service::{guard, services_namespace};
use tenir_record::Name;
use tenir_record::values::Timestamp;

use super::rounds::{label, name};

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What the namespace of a team's services holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shown {
    pub deployments: Vec<Deployment>,
    /// The copies, and the pods of the checks.
    pub pods: Vec<Pod>,
    /// The checks: the keeper's proofs and the rounds of the schedules.
    pub jobs: Vec<Job>,
    pub schedules: Vec<CronJob>,
    /// The addresses: one that a service's callers use is there from when it
    /// was opened.
    pub addresses: Vec<Service>,
    /// Read only while something there is not as it should be.
    pub events: Vec<Event>,
}

impl Shown {
    /// Whether a copy or a check waits for something, so that the events may
    /// say what.
    fn waits(&self) -> bool {
        let short = |d: &Deployment| {
            let wanted = d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let ready = d.status.as_ref().and_then(|s| s.ready_replicas);
            ready.unwrap_or(0) < wanted
        };
        let has_no_pod = |job: &Job| {
            result_of(job).state == JobState::Running
                && !self
                    .pods
                    .iter()
                    .any(|pod| label(&pod.metadata, "job-name") == name(&job.metadata))
        };
        self.deployments.iter().any(short) || self.jobs.iter().any(has_no_pod)
    }
}

/// The cluster, as far as services need it.
pub trait OnCluster: Send + Sync {
    /// The time that everything about a service is counted by.
    fn now(&self) -> Timestamp {
        crate::now()
    }
    /// What the namespace of `team`'s services holds.
    fn shown<'a>(&'a self, team: &'a Name) -> Answer<'a, Shown>;
    /// Whether the namespace of `team`'s services is there and somebody else
    /// made it.
    fn is_taken<'a>(&'a self, team: &'a Name) -> Answer<'a, bool>;
    /// Whether something on the cluster can scale the copies of a service: it
    /// measures what pods use.
    fn scales(&self) -> Answer<'_, bool>;
    /// Whether the guard on the keeper's right in that namespace is there.
    /// `Err` says what is missing.
    fn guarded<'a>(&'a self, team: &'a Name) -> Answer<'a, ()>;
    /// Creates the Job that proves a version there.
    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()>;
    /// Deletes such a Job with its pod: the very one that was read, and no
    /// other that took its name since.
    fn delete<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()>;
}

/// The API server. The keeper reads with its own account, and writes only
/// where that account may.
pub struct Cluster {
    pub reader: Reader,
    pub writer: Writer,
}

/// The API that says what pods use, which the autoscaler counts by.
const METRICS: &str = "metrics.k8s.io";

/// The label by which Tenir's own objects are known.
const MANAGED_BY: &str = "app.kubernetes.io/managed-by";

impl OnCluster for Cluster {
    fn shown<'a>(&'a self, team: &'a Name) -> Answer<'a, Shown> {
        Box::pin(async move {
            let namespace = services_namespace(team);
            let all = ListParams::default();
            macro_rules! list {
                ($kind:ty) => {
                    self.reader
                        .list_in::<$kind>(&namespace, &all)
                        .await
                        .map_err(|e| e.to_string())?
                        .items
                };
            }
            let mut shown = Shown {
                deployments: list!(Deployment),
                pods: list!(Pod),
                jobs: list!(Job),
                schedules: list!(CronJob),
                addresses: list!(Service),
                events: Vec::new(),
            };
            if shown.waits() {
                // What they say is worth having, and nothing hangs on it.
                let events = self.reader.list_in::<Event>(&namespace, &all).await;
                shown.events = events.map(|list| list.items).unwrap_or_default();
            }
            Ok(shown)
        })
    }

    fn is_taken<'a>(&'a self, team: &'a Name) -> Answer<'a, bool> {
        Box::pin(async move {
            let namespace = services_namespace(team);
            let found = self.reader.get::<Namespace>(&namespace);
            let found = found.await.map_err(|e| e.to_string())?;
            Ok(found.is_some_and(|there| label(&there.metadata, MANAGED_BY) != "tenir"))
        })
    }

    fn scales(&self) -> Answer<'_, bool> {
        Box::pin(async move {
            let groups = self.reader.api_groups().await.map_err(|e| e.to_string())?;
            Ok(groups.groups.iter().any(|group| group.name == METRICS))
        })
    }

    fn guarded<'a>(&'a self, team: &'a Name) -> Answer<'a, ()> {
        Box::pin(async move {
            let there = crate::guarded::is_there(&self.reader, &guard::name(team)).await;
            there.map_err(|what| {
                format!(
                    "the guard that lets Tenir start only a service's checks in {} is not on the cluster: {what}",
                    services_namespace(team)
                )
            })
        })
    }

    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        Box::pin(async move {
            let started = self.writer.start_job(&services_namespace(team), job).await;
            started.map(drop).map_err(|e| e.to_string())
        })
    }

    fn delete<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        Box::pin(async move {
            let deleted = self
                .writer
                .delete_this_job(&services_namespace(team), job)
                .await;
            deleted.map_err(|e| e.to_string())
        })
    }
}
