// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's lease, so that only one keeper acts: a Lease in its own
//! namespace that it takes, renews and gives back. Every write carries the
//! version it read, so two keepers cannot both take it.

use std::time::{Duration, SystemTime};

use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::api::{Api, PostParams};

use crate::Error;
use crate::writer::Writer;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseConfig {
    pub namespace: String,
    pub name: String,
    /// Who takes it, such as the keeper's pod name.
    pub holder: String,
    pub duration: Duration,
}

/// Another holder's lease, as a replica read it, for a replica that judges
/// for itself whether it is fresh ([`Writer::take_lease_judged`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// Who holds it.
    pub holder: String,
    /// What changes with every write of the lease, its renewals included:
    /// its `resourceVersion`.
    pub version: String,
    /// How long it lasts without a renewal, as its holder wrote it.
    pub duration: Duration,
}

/// What became of an attempt to take the lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// This holder has it until its duration runs out.
    Held,
    /// Another holder has it and keeps renewing it.
    ByOther { holder: String },
}

impl Writer {
    /// Takes the lease, or renews it if this holder has it already. A lease
    /// that its holder stopped renewing for longer than its duration is
    /// taken over.
    pub async fn take_lease(&self, config: &LeaseConfig, now: SystemTime) -> Result<Taken, Error> {
        let at = Timestamp::try_from(now)
            .map_err(|e| Error::Missing(format!("a time Kubernetes can hold: {e}")))?;
        self.take_with(config, now, |_, spec| {
            let held_for = spec
                .lease_duration_seconds
                .unwrap_or_else(|| seconds(config.duration));
            spec.renew_time
                .as_ref()
                .map(|t| t.0)
                .is_some_and(|renewed| {
                    at.duration_since(renewed) < SignedDuration::from_secs(i64::from(held_for))
                })
        })
        .await
    }

    /// Takes the lease, or renews it if this holder has it already, as
    /// [`Writer::take_lease`] does, except that whether another holder's
    /// lease is fresh is `fresh`'s to say, from what was read: no clock is
    /// compared. A replica that judges by how long it has itself seen the
    /// lease unchanged, on its own monotonic clock, is safe from a holder
    /// whose clock is off (design 19.9). `now` is written as the renewal's
    /// time, which nobody compares.
    pub async fn take_lease_judged(
        &self,
        config: &LeaseConfig,
        now: SystemTime,
        fresh: impl FnOnce(&Seen) -> bool,
    ) -> Result<Taken, Error> {
        self.take_with(config, now, |current, spec| {
            fresh(&Seen {
                holder: spec.holder_identity.clone().unwrap_or_default(),
                version: current
                    .metadata
                    .resource_version
                    .clone()
                    .unwrap_or_default(),
                duration: Duration::from_secs(
                    u64::try_from(
                        spec.lease_duration_seconds
                            .unwrap_or_else(|| seconds(config.duration)),
                    )
                    .unwrap_or(0),
                ),
            })
        })
        .await
    }

    /// The take of both: `fresh` says whether another holder's lease, as
    /// read, still holds.
    async fn take_with(
        &self,
        config: &LeaseConfig,
        now: SystemTime,
        fresh: impl FnOnce(&Lease, &LeaseSpec) -> bool,
    ) -> Result<Taken, Error> {
        self.check(&config.namespace)?;
        let now = Timestamp::try_from(now)
            .map_err(|e| Error::Missing(format!("a time Kubernetes can hold: {e}")))?;
        let leases: Api<Lease> = Api::namespaced(self.client.clone(), &config.namespace);
        let seconds = seconds(config.duration);
        let Some(current) = leases.get_opt(&config.name).await? else {
            let lease = Lease {
                metadata: ObjectMeta {
                    name: Some(config.name.clone()),
                    ..ObjectMeta::default()
                },
                spec: Some(LeaseSpec {
                    holder_identity: Some(config.holder.clone()),
                    lease_duration_seconds: Some(seconds),
                    acquire_time: Some(MicroTime(now)),
                    renew_time: Some(MicroTime(now)),
                    lease_transitions: Some(0),
                    ..LeaseSpec::default()
                }),
            };
            return conflict_means_other(
                leases.create(&PostParams::default(), &lease).await,
                "another keeper",
            );
        };
        let spec = current.spec.clone().unwrap_or_default();
        let holder = spec.holder_identity.clone().unwrap_or_default();
        let mine = holder == config.holder;
        if !mine && !holder.is_empty() && fresh(&current, &spec) {
            return Ok(Taken::ByOther { holder });
        }
        let mut next = current.clone();
        let mut spec = spec;
        if !mine {
            spec.acquire_time = Some(MicroTime(now));
            spec.lease_transitions = Some(spec.lease_transitions.unwrap_or(0) + 1);
        }
        spec.holder_identity = Some(config.holder.clone());
        spec.lease_duration_seconds = Some(seconds);
        spec.renew_time = Some(MicroTime(now));
        next.spec = Some(spec);
        conflict_means_other(
            leases
                .replace(&config.name, &PostParams::default(), &next)
                .await,
            &holder,
        )
    }

    /// Gives the lease back, if this holder has it.
    pub async fn release_lease(&self, config: &LeaseConfig) -> Result<(), Error> {
        self.check(&config.namespace)?;
        let leases: Api<Lease> = Api::namespaced(self.client.clone(), &config.namespace);
        let Some(mut current) = leases.get_opt(&config.name).await? else {
            return Ok(());
        };
        let Some(spec) = current.spec.as_mut() else {
            return Ok(());
        };
        if spec.holder_identity.as_deref() != Some(config.holder.as_str()) {
            return Ok(());
        }
        spec.holder_identity = None;
        match leases
            .replace(&config.name, &PostParams::default(), &current)
            .await
        {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(status)) if status.code == 409 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// A duration in whole seconds, as a Lease holds it.
fn seconds(duration: Duration) -> i32 {
    i32::try_from(duration.as_secs()).unwrap_or(i32::MAX)
}

/// A write that lost a race to another keeper.
fn conflict_means_other(written: Result<Lease, kube::Error>, other: &str) -> Result<Taken, Error> {
    match written {
        Ok(_) => Ok(Taken::Held),
        Err(kube::Error::Api(status)) if status.code == 409 => Ok(Taken::ByOther {
            holder: other.to_owned(),
        }),
        Err(e) => Err(e.into()),
    }
}
