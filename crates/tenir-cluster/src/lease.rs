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
        self.check(&config.namespace)?;
        let now = Timestamp::try_from(now)
            .map_err(|e| Error::Missing(format!("a time Kubernetes can hold: {e}")))?;
        let leases: Api<Lease> = Api::namespaced(self.client.clone(), &config.namespace);
        let seconds = i32::try_from(config.duration.as_secs()).unwrap_or(i32::MAX);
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
        let renewed = spec.renew_time.as_ref().map(|t| t.0);
        let held_for = spec.lease_duration_seconds.unwrap_or(seconds);
        let fresh = renewed.is_some_and(|at| {
            now.duration_since(at) < SignedDuration::from_secs(i64::from(held_for))
        });
        if !mine && !holder.is_empty() && fresh {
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
