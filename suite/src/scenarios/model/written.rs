// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A platform that the scenario writes into the record by itself, in the
//! commits that the keeper would have made, so that it begins with a model
//! that serves and does not wait for its first proof. No keeper runs until
//! then, and one that starts afterwards has nothing to change.

use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use tenir_cluster::for_models::{Seen, Served as InTheCluster, There};
use tenir_githost::Files;
use tenir_keeper::execute::platform_files;
use tenir_keeper::plan::{ForModels, Inputs, Issuer, plan};
use tenir_packs::Index;
use tenir_record::model::PlacedModel;
use tenir_record::platform::{Platform, PlatformKind};
use tenir_record::{Snapshot, Version};

use super::argo::{APPLICATIONS, settled};
use super::watch::Trace;
use super::{again, minutes};
use crate::cluster::Cluster;
use crate::record::Record;
use crate::scenarios::common::{self, ArgoImages, lab};
use crate::{images, packs as suite_packs};

pub const CHARTER: &str = "charter/lab.yaml";

/// What agents alone need: none of its images is copied.
pub const NOT_FOR_MODELS: [&str; 4] = ["agent-substrate", "worker-pool", "ax", "door"];

/// The components of the platform that only models need.
pub const FOR_MODELS: [&str; 4] = ["cert-manager", "kserve", "model-door", "prometheus"];

/// The record, and what models run on, which the cluster has.
pub struct Ground {
    pub files: Files,
    pub packs: Index,
    inputs: Inputs,
    pub record: Record,
}

impl Ground {
    /// Brings what models run on up from `files`, the record without its
    /// platform, in two commits: the GitOps engine and Tenir, and then the
    /// rest. `name` is the scenario's, whose folder keeps the charter.
    pub async fn laid(
        cluster: &Cluster,
        trace: &Trace,
        name: &str,
        files: Files,
    ) -> anyhow::Result<Self> {
        trace.part("the images");
        suite_packs::simulated_engine(
            &std::env::var("TENIR_SUITE_ENGINE").context("TENIR_SUITE_ENGINE is not set")?,
        )?;
        suite_packs::without_the_keeper()?;
        let packs = common::packs()?;
        let files = common::charters_at_the_cluster_registry(files)?;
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
        let mut inputs = inputs()?;
        let first = platform(&files, &packs, &inputs, false, Vec::new())?;
        let first = with(&files, &packs, &first)?;
        trace.step("1-tenir");
        trace.keep(&first);
        let record = Record::create(&first)?;
        let publish = || async { record.publish(cluster) };
        let head = again("publishing the record", publish).await?;
        let charter = cluster.work.join(name).join("charter.yaml");
        let text = files.get(CHARTER).and_then(Option::as_ref);
        std::fs::write(&charter, text.context("the record has no charter")?)?;
        common::install_tenir_alone(
            cluster,
            &inputs.keeper_image,
            ArgoImages::Installed,
            Some(&charter),
        )?;
        settled(cluster, &head, &["tenir-system"], minutes(10)).await?;

        trace.part("what models run on");
        // The door trusts the issuer that the cluster names, as the keeper has it.
        let reader = cluster.keeper_reader().await?;
        let issuer = reader.service_account_issuer().await;
        inputs.issuer = Issuer::Read(issuer.map_err(anyhow::Error::msg)?);
        let ground = Self {
            files,
            packs,
            inputs,
            record,
        };
        let why = "Install what models need";
        let (_, head) = ground
            .step(cluster, trace, "2-what-models-run-on", Vec::new(), why)
            .await?;
        settled(cluster, &head, &APPLICATIONS, minutes(15)).await?;
        Ok(ground)
    }

    /// One commit more, with these models on the platform, and its head.
    pub async fn step(
        &self,
        cluster: &Cluster,
        trace: &Trace,
        name: &str,
        models: Vec<PlacedModel>,
        why: &str,
    ) -> anyhow::Result<(Platform, String)> {
        let platform = platform(&self.files, &self.packs, &self.inputs, true, models)?;
        let files = with(&self.files, &self.packs, &platform)?;
        trace.step(name);
        trace.keep(&files);
        self.record.commit(&files, why)?;
        let publish = || async { self.record.publish(cluster) };
        let head = again("publishing the record", publish).await?;
        Ok((platform, head))
    }
}

/// What `tenir keeper` starts with: it carries Tenir itself, whose rights
/// the record then holds and Argo CD applies.
pub fn inputs() -> anyhow::Result<Inputs> {
    Ok(Inputs {
        also: vec!["tenir".into()],
        ..common::inputs()?
    })
}

pub fn present(files: &Files) -> BTreeMap<String, Vec<u8>> {
    files
        .iter()
        .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
        .collect()
}

pub fn snapshot(files: &Files) -> anyhow::Result<Snapshot> {
    let (record, errors) = Snapshot::from_files(present(files));
    ensure!(errors.is_empty(), "the record: {errors:?}");
    Ok(record)
}

/// A cluster that has nothing yet of what models run on.
pub fn seen(default_storage_class: Option<String>) -> Seen {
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
pub fn platform(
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
        services: Vec::new(),
    })
}

/// The record with this platform and everything that the keeper would commit
/// with it.
pub fn with(files: &Files, packs: &Index, platform: &Platform) -> anyhow::Result<Files> {
    let rendered = platform_files(&snapshot(files)?, &lab(), packs, platform);
    let mut files = files.clone();
    files.extend(rendered.map_err(anyhow::Error::msg)?);
    snapshot(&files)?;
    Ok(files)
}

/// What stands in for the cluster in a test of a record that a scenario
/// writes.
#[cfg(test)]
pub mod standins {
    use std::pin::Pin;

    use tenir_cluster::for_models::Seen;
    use tenir_keeper::for_models::ReadForModels;
    use tenir_keeper::plan::{Inputs, Issuer};

    pub fn inputs() -> Inputs {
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

    /// Argo CD, which has applied every commit.
    #[derive(Clone)]
    pub struct Applies;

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

    /// A cluster that has nothing yet of what models run on.
    pub struct Nothing;

    impl ReadForModels for Nothing {
        fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
            Box::pin(async { Ok(super::seen(Some("standard".into()))) })
        }
    }

    /// Every check passes.
    pub struct Passes;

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
}
