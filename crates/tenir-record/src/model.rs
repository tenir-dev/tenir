// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A model on the platform: which versions of it run, and which one answers
//! its callers. It is an entry of `models` in the platform file.
//!
//! ```yaml
//! models:
//!   - team: support
//!     name: support-assistant
//!     servedName: support-assistant   # what callers send as "model"
//!     callers: [growth/triage, "pod:support-apps/assistant"]
//!     classes:                        # the first class matters most
//!       - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
//!       - { name: batch, sheddable: true }
//!     volumeSize: 160Gi               # left out when Tenir fetches no file of it
//!     scaling:                        # left out while the number of copies is fixed
//!       least: 2                      # `replicas` is the most
//!       callsPerCopy: 24              # with so many at a time on each, one more comes
//!     versions:
//!       - id: fa78ff25
//!         source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
//!         gpu: { type: nvidia-h100-80gb, count: 1 }
//!         maxModelLen: 131072        # the longest prompt and answer, in tokens
//!         router: cacheAware         # how a prompt finds its copy
//!         cpuTier: 60Gi              # left out when there is none
//!         kvCache: fp8               # left out when it is the engine's own choice
//!         mtp: 1                     # left out when it is off
//!         replicas: 3
//!         weight: 100                # out of 100 calls, how many it answers
//!         phase: serving             # fetching, proving, serving or leaving
//! ```
//!
//! One way of running the model is one version. Its `id` is computed from
//! what makes it that version ([`ModelVersion::computed_id`]), so the same
//! settings always have the same id, and a change of any of them is another
//! version, which runs beside the one that serves until it is proven.
//!
//! A model that leaves the platform leaves a note under `retiredModels`, by
//! which its callers read at the door that it is gone:
//!
//! ```yaml
//! retiredModels:
//!   - team: support
//!     name: support-assistant
//!     callers: [growth/triage, "pod:support-apps/assistant"]
//!     retired: 2026-12-24
//! ```
//!
//! A caller that a model has no more leaves one under `formerCallers`, by
//! which it reads at the door that it may not call it, and whom to ask:
//!
//! ```yaml
//! formerCallers:
//!   - team: support
//!     name: support-assistant
//!     caller: "pod:support-apps/assistant"
//!     dropped: 2026-12-24
//! ```

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::Caller;
use crate::name::Name;
use crate::parse::Errors;
use crate::traffic::{PlacedClass, check_classes};
use crate::values::{Date, ModelSource, Quantity, WorkloadRef};
use crate::workload::{Workload, callers_once, no_namespaces};

pub mod scaling;
mod switch;

pub use scaling::ModelScaling;
pub use switch::Step;

/// The most characters in a model's name. The cluster runs each version
/// under the name and the version's id, and other names are made from that
/// one, inside Kubernetes's 63.
pub const NAME_MAX: usize = 30;

/// The most characters in the name of a team that has models: its namespace
/// is `tenir-models-<team>`, inside Kubernetes's 63.
pub const TEAM_NAME_MAX: usize = 50;

/// How much of a GPU's memory the model server fills, out of 100: the rest is
/// left to the driver. It is vLLM's own default. The server is started with
/// it, and what is said of a model before it runs is counted with it.
pub const GPU_SHARE: u64 = 92;

/// The most tokens that a model server works on in one batch, for all its
/// requests together. The server is started with it, since vLLM picks another
/// number for each kind of GPU, and the cache of some models is counted from
/// it.
pub const BATCH_TOKENS: u64 = 8_192;

/// What the server's processes pass each other, in MiB, in the memory of a
/// copy. It is what KServe's preset gives them.
pub const SHARED_MI: u64 = 1_024;
/// What a copy keeps of its memory for the engine itself when it has a CPU
/// tier: 8Gi for the images and sounds it prepared, since vLLM keeps up to
/// 4Gi in its API server and 4Gi in its engine unless told otherwise
/// (`mm_processor_cache_gb`), and 4Gi for each process: these two, and with
/// several GPUs a worker for each. With one, its engine does the work itself.
/// What a process takes is an estimate, and no run has measured it.
///
/// Each process also maps the whole tier, which takes 8 bytes for each 4 KiB
/// of it.
///
/// What the server reads of the model's files is no part of it: the kernel
/// takes that memory back when the tier fills it.
pub const ENGINE_MI: u64 = 16 * 1_024;
const WORKER_MI: u64 = 4 * 1_024;
const MAPPED: u64 = 512;

/// How many characters the id of a version has.
pub const ID_LEN: usize = 8;

/// What is wrong with the name of a model, in the platform file or in the
/// workload's: this is the one place that says it.
pub fn name_problems(name: &Name) -> Vec<String> {
    let mut problems = Vec::new();
    let length = name.as_str().len();
    if length > NAME_MAX {
        problems.push(format!(
            "is {length} characters: a model's name has at most {NAME_MAX}"
        ));
    }
    if name.as_str().starts_with(|c: char| c.is_ascii_digit()) {
        problems.push(format!(
            "{name} starts with a digit: a model's name starts with a letter, as its Service's does"
        ));
    }
    problems
}

/// What is wrong with the name of a team that has a model, in the platform
/// file or as its folder in the repository.
pub fn team_problem(team: &Name) -> Option<String> {
    let length = team.as_str().len();
    (length > TEAM_NAME_MAX).then(|| {
        format!("is {length} characters: the name of a team with models has at most {TEAM_NAME_MAX}, so that its namespace tenir-models-<team> stays within Kubernetes's 63")
    })
}

/// The end of the name of each claim that Tenir makes for a model's files.
const CHECKPOINTS: &str = "-checkpoints";

/// The claim that holds a model's checkpoints, in the namespace of its
/// team's models.
pub fn checkpoints_claim(model: &Name) -> String {
    format!("{model}{CHECKPOINTS}")
}

/// The model whose [`checkpoints_claim`] the source names, whether or not
/// there is such a model: Tenir makes that claim when one comes.
pub fn claimed_from(source: &ModelSource) -> Option<Name> {
    let model = Name::new(source.claim()?.strip_suffix(CHECKPOINTS)?).ok()?;
    name_problems(&model).is_empty().then_some(model)
}

/// The most versions of one model at once: the one that serves, and one that
/// is proving or leaving.
pub const VERSIONS_MAX: usize = 2;

/// A model on the platform: what its accepted file says of its callers and
/// of what they are promised, and the versions that run. What the file says
/// belongs to the model and to no version of it, so a new caller or another
/// SLO starts nothing again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PlacedModel {
    /// The team that owns the model.
    pub team: Name,
    /// The model's name in the team's folder.
    pub name: Name,
    /// The name that callers send as `model`, as it was accepted.
    pub served_name: Name,
    /// Who may call it, as it was accepted.
    pub callers: Vec<Caller>,
    /// The classes of its calls and what each is promised, as they were
    /// accepted, in the order of their priority.
    pub classes: Vec<PlacedClass>,
    /// The size of the volume that Tenir fetches the model's files into, as
    /// the charter's GPUs gave it when the model came. A volume never gets
    /// smaller, so it stays whatever becomes of the charter, and a version
    /// that comes may raise it. Left out when Tenir fetches no file of the
    /// model: the charter names no `checkpoints.storageClass`, or the files
    /// are in a volume already. Tenir writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_size: Option<Quantity>,
    /// Whether the server that was being started is taken down again: it did
    /// not come up, or its proof did not let its callers in. Its team is asked
    /// what to do, or ops where Tenir could not measure it, in a decision about
    /// this version. The version holds no GPU meanwhile, and its files stay in
    /// their volume. Left out while the server may run. Only a model that
    /// answers no caller can be stopped. Tenir writes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// By what the copies of the version that serves follow the model's
    /// callers, between a least number and its `replicas`. Left out while their
    /// number is fixed: the GPUs leave no room for more, its proof did not
    /// measure what a copy holds, or the callers move to another version.
    /// Tenir writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<ModelScaling>,
    /// The versions that run, in the order they came: one, or two while one
    /// is tried beside the other or takes over from it.
    pub versions: Vec<ModelVersion>,
}

/// For how many days the callers of a model that was retired read that it is,
/// and one that a model dropped that it was.
pub const RETIRED_DAYS: i64 = 30;

/// Whether `date` is more than [`RETIRED_DAYS`] before `today`.
fn is_over(date: &Date, today: &Date) -> bool {
    let day = |date: &Date| date.as_str().parse::<jiff::civil::Date>();
    let (Ok(date), Ok(today)) = (day(date), day(today)) else {
        return false;
    };
    date.checked_add(jiff::Span::new().days(RETIRED_DAYS))
        .is_ok_and(|last| last < today)
}

/// What is left of a model that Tenir took off the platform: enough for the
/// door to tell its callers so. It holds nothing on the cluster, and nobody
/// can call a model by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RetiredModel {
    /// The team that owned the model.
    pub team: Name,
    /// The model's name in the team's folder, as it was.
    pub name: Name,
    /// Who could call it when it left.
    pub callers: Vec<Caller>,
    /// The day Tenir made the change that took it off, in UTC. Once that is
    /// more than 30 days ago, the note goes with Tenir's next change of a
    /// model.
    pub retired: Date,
}

impl RetiredModel {
    /// The model by team and name, as it was.
    pub fn workload(&self) -> WorkloadRef {
        WorkloadRef {
            team: self.team.clone(),
            name: self.name.clone(),
        }
    }

    /// Whether the model left more than [`RETIRED_DAYS`] before `today`.
    pub fn is_over(&self, today: &Date) -> bool {
        is_over(&self.retired, today)
    }

    pub(crate) fn validate(&self, errors: &mut Errors, field: &str) {
        callers_once(errors, &format!("{field}.callers"), &self.callers);
        no_namespaces(errors, &format!("{field}.callers"), &self.callers);
    }
}

/// A pod that could call a model and may no more: its team took it off the
/// model's callers, or the model was retired and its name was placed again
/// with others. The door lets its namespace in, to tell it so. Nobody can call
/// a model by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FormerCaller {
    /// The team that owns the model.
    pub team: Name,
    /// The model's name in the team's folder.
    pub name: Name,
    /// Who could call it.
    pub caller: Caller,
    /// The day Tenir made the change that dropped it, or that retired the
    /// model it could call, in UTC. Once that is more than 30 days ago, the
    /// note goes with Tenir's next change of a model.
    pub dropped: Date,
}

impl FormerCaller {
    /// The model by team and name.
    pub fn workload(&self) -> WorkloadRef {
        WorkloadRef {
            team: self.team.clone(),
            name: self.name.clone(),
        }
    }

    /// Whether it was dropped more than [`RETIRED_DAYS`] before `today`.
    pub fn is_over(&self, today: &Date) -> bool {
        is_over(&self.dropped, today)
    }

    /// Whether it tells of the same caller of the same model.
    pub fn is_of(&self, other: &Self) -> bool {
        (&self.team, &self.name, &self.caller) == (&other.team, &other.name, &other.caller)
    }
}

/// One way of running a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelVersion {
    /// Eight characters computed from the version's settings, which are every
    /// field but `classes`, `replicas`, `weight` and `phase`. Tenir writes it.
    pub id: String,
    /// Where the model's files are. A source on Hugging Face names one
    /// commit, so its files never change.
    pub source: ModelSource,
    /// The GPUs of one copy.
    pub gpu: ModelGpu,
    /// The longest prompt and answer together, in tokens.
    pub max_model_len: u32,
    /// How a prompt finds the copy that answers it.
    pub router: Router,
    /// The memory outside the GPU that keeps prompts already read, for each
    /// copy. Left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_tier: Option<Quantity>,
    /// How the prompts already read are stored on the GPU. Left out when it
    /// is the engine's own choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_cache: Option<KvCache>,
    /// How many tokens the model guesses ahead at each step. Left out when
    /// it guesses none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtp: Option<u32>,
    /// The classes that this version is held to, where they are others than
    /// the model's. Those of a new version become the model's once it answers
    /// every call, and the older one keeps its own until it is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<Vec<PlacedClass>>,
    /// How many copies run: the most that may, where they follow the model's
    /// callers (`scaling`).
    pub replicas: u32,
    /// Out of 100 calls to the model, how many this version answers.
    pub weight: u32,
    /// Where the version is in its life.
    pub phase: ModelPhase,
}

/// The GPUs of one copy of a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelGpu {
    /// The type, by its name in the charter's `gpus`.
    #[serde(rename = "type")]
    pub kind: Name,
    /// How many of them one copy has.
    pub count: u32,
}

/// How a prompt finds the copy of the model that answers it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum Router {
    /// Any copy.
    Blind,
    /// The copy that most likely read the start of the prompt before.
    CacheAware,
    /// The copy that says it holds the start of the prompt.
    Precise,
}

impl Router {
    pub fn as_str(self) -> &'static str {
        match self {
            Router::Blind => "blind",
            Router::CacheAware => "cacheAware",
            Router::Precise => "precise",
        }
    }
}

/// How the prompts already read are stored on the GPU.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum KvCache {
    /// In 8 bits a number, which holds twice as many as 16 do.
    Fp8,
}

impl KvCache {
    pub fn as_str(self) -> &'static str {
        match self {
            KvCache::Fp8 => "fp8",
        }
    }
}

/// Where a version of a model is in its life.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ModelPhase {
    /// Its files are fetched into the volume of its model. It holds no GPU
    /// yet, and answers no caller.
    Fetching,
    /// It runs to be measured, and answers no caller.
    Proving,
    /// It answers the model's callers.
    Serving,
    /// Another version answers every call: this one ends the answers that it
    /// began. The version that was there before is still up for a while then,
    /// so that the callers can go back to it.
    Leaving,
}

impl ModelPhase {
    /// Whether the version is still to show that it can take over: its files
    /// are fetched, or it is measured. It answers no caller either way.
    pub fn on_trial(self) -> bool {
        match self {
            ModelPhase::Fetching | ModelPhase::Proving => true,
            ModelPhase::Serving | ModelPhase::Leaving => false,
        }
    }

    /// The word that the file holds.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelPhase::Fetching => "fetching",
            ModelPhase::Proving => "proving",
            ModelPhase::Serving => "serving",
            ModelPhase::Leaving => "leaving",
        }
    }
}

impl PlacedModel {
    /// The entry for `accepted`, the file of `workload`, with the versions
    /// that run and the size of the volume of their files, which
    /// `Charter::volume_size` gives for a model that comes.
    pub fn of(
        workload: &WorkloadRef,
        accepted: &Workload,
        versions: Vec<ModelVersion>,
        volume_size: Option<Quantity>,
    ) -> Result<Self, String> {
        let model = accepted
            .model
            .as_ref()
            .ok_or_else(|| format!("{workload} is not a model"))?;
        Ok(Self {
            team: workload.team.clone(),
            name: workload.name.clone(),
            served_name: model
                .name
                .clone()
                .ok_or_else(|| format!("{workload} has no model.name"))?,
            callers: model.callers.clone(),
            classes: classes_of(model),
            volume_size,
            stopped: false,
            scaling: None,
            versions,
        })
    }

    /// The fields of `accepted` that this entry does not hold as they are,
    /// by their names in the workload file; empty when the entry is the
    /// accepted file's. The callers are compared as a set, and the classes
    /// in their order, which is their priority.
    ///
    /// The source is held when a version that stays has it, and no version
    /// that is fetched or proven has another: while a new one is on trial, the
    /// one that serves still has the old source. So a file that is put back
    /// while its change is on trial differs until that version is gone.
    ///
    /// So it is with the classes: those of the version that came last count.
    ///
    /// An empty answer is not yet "equal". The GPUs that the file allows and
    /// the lengths of its shapes are in no entry: whoever judges a placement
    /// compares them with the versions' GPUs and `maxModelLen`.
    pub fn differs(&self, accepted: &Workload) -> Vec<&'static str> {
        let Some(model) = &accepted.model else {
            return vec!["type"];
        };
        let set = |callers: &[Caller]| callers.iter().cloned().collect::<BTreeSet<_>>();
        let accepted_source = |v: &ModelVersion| v.source == model.source;
        let held = self
            .versions
            .iter()
            .any(|v| v.phase != ModelPhase::Leaving && accepted_source(v))
            && self
                .versions
                .iter()
                .all(|v| !v.phase.on_trial() || accepted_source(v));
        let newest = self
            .versions
            .iter()
            .rfind(|v| v.phase != ModelPhase::Leaving);
        let classes = newest.map_or(self.classes.as_slice(), |v| self.classes_for(v));
        [
            ("model.source", !held),
            ("model.name", Some(&self.served_name) != model.name.as_ref()),
            ("serve.callers", set(&self.callers) != set(&model.callers)),
            ("traffic", classes != classes_of(model)),
        ]
        .into_iter()
        .filter_map(|(field, differs)| differs.then_some(field))
        .collect()
    }

    /// What is wrong with the size of the volume, as far as the entry alone
    /// can say.
    fn volume_size_problem(&self) -> Option<&'static str> {
        match &self.volume_size {
            Some(size) if size.millis() == 0 => {
                Some("must be more than zero: leave it out when there is no volume")
            }
            Some(_) if self.versions.iter().all(|v| v.source.is_a_volume()) => Some(
                "must be left out: the files of every version are in a volume already, and Tenir makes none",
            ),
            None if self
                .versions
                .iter()
                .any(|v| v.phase == ModelPhase::Fetching) =>
            {
                Some(
                    "must be there while a version is fetching: its files go into a volume of this size",
                )
            }
            _ => None,
        }
    }

    /// Whether the files of a version come from elsewhere than a volume, so
    /// that a charter that starts or stops keeping files in volumes would
    /// take them from under it.
    pub fn has_files_to_keep(&self) -> bool {
        self.versions.iter().any(|v| !v.source.is_a_volume())
    }

    /// Whether `version`, one of this model's, has a server and a router: its
    /// files are fetched, and the model is not stopped.
    pub fn runs(&self, version: &ModelVersion) -> bool {
        match version.phase {
            ModelPhase::Fetching => false,
            ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving => !self.stopped,
        }
    }

    /// The model by team and name.
    pub fn workload(&self) -> WorkloadRef {
        WorkloadRef {
            team: self.team.clone(),
            name: self.name.clone(),
        }
    }

    /// What is wrong with the entry, each under `field`.
    pub(crate) fn validate(&self, errors: &mut Errors, field: &str) {
        for (key, name) in [("name", &self.name), ("servedName", &self.served_name)] {
            for why in name_problems(name) {
                errors.push(format!("{field}.{key}"), why);
            }
        }
        if let Some(why) = team_problem(&self.team) {
            errors.push(format!("{field}.team"), why);
        }
        if self.callers.is_empty() {
            errors.push(
                format!("{field}.callers"),
                "must have at least one caller: a model that nobody may call is not placed",
            );
        }
        callers_once(errors, &format!("{field}.callers"), &self.callers);
        no_namespaces(errors, &format!("{field}.callers"), &self.callers);
        check_classes(
            errors,
            &format!("{field}.classes"),
            self.classes.iter().map(|c| (&c.name, &c.promise)),
            |i, _| format!("{field}.classes[{i}].name"),
        );
        match self.versions.len() {
            0 => errors.push(
                format!("{field}.versions"),
                "must have the version that runs: a model with none leaves the list",
            ),
            1..=VERSIONS_MAX => {}
            n => errors.push(
                format!("{field}.versions"),
                format!("has {n} versions: at most {VERSIONS_MAX} run at once, so the one that leaves goes first"),
            ),
        }
        for (i, version) in self.versions.iter().enumerate() {
            let field = format!("{field}.versions[{i}]");
            if self.versions[..i].iter().any(|v| v.id == version.id) {
                errors.push(
                    format!("{field}.id"),
                    format!(
                        "{} is there twice: two versions differ in a setting",
                        version.id
                    ),
                );
            }
            version.validate(errors, &field);
            if let Some(classes) = &version.classes {
                self.validate_classes(errors, &format!("{field}.classes"), version, classes);
            }
        }
        if let Some(why) = self.volume_size_problem() {
            errors.push(format!("{field}.volumeSize"), why);
        }
        if self.stopped && self.versions.iter().any(|v| v.phase != ModelPhase::Proving) {
            errors.push(
                format!("{field}.stopped"),
                "only a model whose every version is proving can be stopped: one that is fetching has no server yet, and one that serves answers its callers",
            );
        }
        self.validate_scaling(errors, field);
        let total: u64 = self.versions.iter().map(|v| u64::from(v.weight)).sum();
        let serves = self.versions.iter().any(|v| v.phase == ModelPhase::Serving);
        if serves && total != 100 {
            errors.push(
                format!("{field}.versions"),
                format!(
                    "the weights add up to {total}: those of a model that serves add up to 100"
                ),
            );
        }
        if !serves
            && self
                .versions
                .iter()
                .any(|v| !v.phase.on_trial() && v.weight > 0)
        {
            errors.push(
                format!("{field}.versions"),
                "no version serves, so no version has a weight above 0",
            );
        }
    }

    /// What is wrong with the classes of a version's own: only one that takes
    /// over from another has any, or the one that leaves, and only where they
    /// are others.
    fn validate_classes(
        &self,
        errors: &mut Errors,
        field: &str,
        version: &ModelVersion,
        classes: &[PlacedClass],
    ) {
        check_classes(
            errors,
            field,
            classes.iter().map(|c| (&c.name, &c.promise)),
            |i, _| format!("{field}[{i}].name"),
        );
        // The last of two takes over from the one before it, and goes when
        // its callers were taken back: that one serves them again.
        let last = self.versions.last().is_some_and(|v| v.id == version.id);
        let two = self.versions.len() > 1 && self.answers();
        if !two || !(last || version.phase == ModelPhase::Leaving) {
            errors.push(
                field,
                "only the version that is to take over from another has classes of its own, or the one that leaves: those of any other are the model's",
            );
        } else if classes == self.classes {
            errors.push(field, "are the model's: leave them out");
        }
    }
}

/// The classes of an accepted model as its entry holds them.
pub fn classes_of(model: &crate::workload::ModelWorkload) -> Vec<PlacedClass> {
    model
        .traffic
        .iter()
        .map(|(name, class)| PlacedClass {
            name: name.clone(),
            promise: class.promise.clone(),
        })
        .collect()
}

impl ModelVersion {
    /// The id of these settings: the first 8 hex digits of the SHA-256 of one
    /// `field=value` line for each, in the order below, each ended by a line
    /// break. A field that is left out has no line, so a setting added later
    /// changes no id. An amount is written in thousandths, so `1Gi` and
    /// `1024Mi` are the same version. The classes, the number of copies, the
    /// weight and the phase are no part of it: they change while the version
    /// stays.
    ///
    /// This is the one place that computes it. The names of what runs in the
    /// cluster hold it, so a change here would start every model again.
    pub fn computed_id(&self) -> String {
        let mut lines = vec![
            ("source", self.source.to_string()),
            ("gpu.type", self.gpu.kind.to_string()),
            ("gpu.count", self.gpu.count.to_string()),
            ("maxModelLen", self.max_model_len.to_string()),
            ("router", self.router.as_str().to_owned()),
        ];
        if let Some(memory) = &self.cpu_tier {
            lines.push(("cpuTier", memory.millis().to_string()));
        }
        if let Some(stored) = self.kv_cache {
            lines.push(("kvCache", stored.as_str().to_owned()));
        }
        if let Some(ahead) = self.mtp {
            lines.push(("mtp", ahead.to_string()));
        }
        let mut hash = Sha256::new();
        for (field, value) in lines {
            hash.update(format!("{field}={value}\n"));
        }
        hash.finalize()[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The size of the CPU tier in MiB, when there is one.
    pub fn cpu_tier_mi(&self) -> Option<u64> {
        let tier = self.cpu_tier.as_ref()?;
        Some(u64::try_from(tier.millis().div_ceil(1000 << 20)).unwrap_or(u64::MAX))
    }

    /// The processes beside the engine that hold a part of the model.
    fn workers(&self) -> u64 {
        match self.gpu.count {
            1 => 0,
            gpus => gpus.into(),
        }
    }

    /// What one copy keeps of its memory beside a CPU tier, in MiB, but for
    /// what grows with the tier.
    pub fn engine_mi(&self) -> u64 {
        SHARED_MI + ENGINE_MI + WORKER_MI * self.workers()
    }

    /// The largest CPU tier for a copy that has `memory_mi` in all, in MiB
    /// and in whole Gi, as people write it. The tier's pages count towards the
    /// container's memory, and the server takes them all when it starts.
    pub fn cpu_tier_most_mi(&self, memory_mi: u64) -> u64 {
        let left = u128::from(memory_mi.saturating_sub(self.engine_mi()));
        // The engine and each worker map it. The API server does not.
        let most = left * u128::from(MAPPED) / u128::from(MAPPED + 1 + self.workers());
        u64::try_from(most).unwrap_or(u64::MAX) / 1_024 * 1_024
    }

    /// The least memory for each GPU, in MiB and in whole Gi, that leaves the
    /// version's CPU tier its room: the other side of
    /// [`Self::cpu_tier_most_mi`]. None without a tier.
    pub fn memory_per_gpu_least_mi(&self) -> Option<u64> {
        let tier = u128::from(self.cpu_tier_mi()?).next_multiple_of(1_024);
        let mapped = tier * u128::from(MAPPED + 1 + self.workers());
        let copy = mapped.div_ceil(MAPPED.into()) + u128::from(self.engine_mi());
        let each = copy.div_ceil(self.gpu.count.max(1).into());
        Some(u64::try_from(each.next_multiple_of(1_024)).unwrap_or(u64::MAX))
    }

    fn validate(&self, errors: &mut Errors, field: &str) {
        let id = self.computed_id();
        if self.id != id {
            errors.push(
                format!("{field}.id"),
                format!("{:?} is not the id of these settings, which is {id}: a change of a setting is another version", self.id),
            );
        }
        if let Some(why) = self.source.unpinned() {
            errors.push(format!("{field}.source"), why);
        }
        for (key, value) in [
            ("gpu.count", Some(self.gpu.count)),
            ("maxModelLen", Some(self.max_model_len)),
        ] {
            if value == Some(0) {
                errors.push(format!("{field}.{key}"), "must be at least 1");
            }
        }
        if self.cpu_tier.as_ref().is_some_and(|m| m.millis() == 0) {
            errors.push(
                format!("{field}.cpuTier"),
                "must be more than zero: leave it out when there is none",
            );
        }
        if self.mtp == Some(0) {
            errors.push(
                format!("{field}.mtp"),
                "must be at least 1: leave it out when the model guesses none",
            );
        }
        match self.phase {
            ModelPhase::Fetching | ModelPhase::Proving if self.weight > 0 => errors.push(
                format!("{field}.weight"),
                format!(
                    "must be 0 while the version is {}: it answers no caller yet",
                    self.phase.as_str()
                ),
            ),
            ModelPhase::Fetching | ModelPhase::Proving | ModelPhase::Serving
                if self.replicas == 0 =>
            {
                errors.push(
                    format!("{field}.replicas"),
                    "must be at least 1: only a version that is leaving has none",
                )
            }
            ModelPhase::Leaving if self.replicas == 0 && self.weight > 0 => errors.push(
                format!("{field}.weight"),
                "must be 0 once no copy of the version runs",
            ),
            ModelPhase::Fetching
            | ModelPhase::Proving
            | ModelPhase::Serving
            | ModelPhase::Leaving => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "9c925d64d72725edaf899c6cb9c377fd0709d9c5";

    fn version() -> ModelVersion {
        ModelVersion {
            id: String::new(),
            source: ModelSource::parse(&format!("hf://Qwen/Qwen3-8B:{COMMIT}")).unwrap(),
            gpu: ModelGpu {
                kind: Name::new("nvidia-h100-80gb").unwrap(),
                count: 1,
            },
            max_model_len: 131_072,
            router: Router::Blind,
            cpu_tier: None,
            kv_cache: None,
            mtp: None,
            classes: None,
            replicas: 1,
            weight: 0,
            phase: ModelPhase::Proving,
        }
    }

    /// The ids are in the names of what runs: a build that computes others
    /// starts every model again.
    #[test]
    fn the_id_of_a_version_never_changes() {
        assert_eq!(version().computed_id(), "5e4673b0");
        let full = ModelVersion {
            router: Router::CacheAware,
            cpu_tier: Some(Quantity::parse("60Gi").unwrap()),
            kv_cache: Some(KvCache::Fp8),
            mtp: Some(1),
            ..version()
        };
        assert_eq!(full.computed_id(), "fa78ff25");
    }

    #[test]
    fn every_setting_makes_another_version_and_nothing_else_does() {
        let first = version();
        let id = first.computed_id();
        let changed: [fn(&mut ModelVersion); 9] = [
            |v| v.source = ModelSource::parse("s3://acme-models/qwen3-8b").unwrap(),
            |v| v.gpu.kind = Name::new("nvidia-l4").unwrap(),
            |v| v.gpu.count = 2,
            |v| v.max_model_len = 32_768,
            |v| v.router = Router::Precise,
            |v| v.router = Router::CacheAware,
            |v| v.cpu_tier = Some(Quantity::parse("60Gi").unwrap()),
            |v| v.kv_cache = Some(KvCache::Fp8),
            |v| v.mtp = Some(1),
        ];
        let mut ids = std::collections::BTreeSet::from([id.clone()]);
        for change in changed {
            let mut other = first.clone();
            change(&mut other);
            assert!(ids.insert(other.computed_id()), "{other:?}");
        }
        let kept: [fn(&mut ModelVersion); 5] = [
            |v| v.classes = Some(Vec::new()),
            |v| v.replicas = 4,
            |v| v.weight = 100,
            |v| v.phase = ModelPhase::Serving,
            |v| v.phase = ModelPhase::Fetching,
        ];
        for change in kept {
            let mut same = first.clone();
            change(&mut same);
            assert_eq!(same.computed_id(), id, "{same:?}");
        }
    }

    #[test]
    fn an_amount_written_in_another_unit_is_the_same_version() {
        let with = |amount: &str| {
            ModelVersion {
                cpu_tier: Some(Quantity::parse(amount).unwrap()),
                ..version()
            }
            .computed_id()
        };
        assert_eq!(with("60Gi"), with("61440Mi"));
    }

    /// The least memory is the least that the largest tier allows, for one
    /// GPU and for several.
    #[test]
    fn the_least_memory_is_what_the_tier_needs() {
        let with = |tier: &str, count: u32| {
            let mut version = version();
            version.cpu_tier = Some(Quantity::parse(tier).unwrap());
            version.gpu.count = count;
            version
        };
        for tier in ["1Mi", "1Gi", "60Gi", "61000Mi", "60G", "512Gi", "3Ti"] {
            for count in [1, 2, 3, 8] {
                let version = with(tier, count);
                let least = version.memory_per_gpu_least_mi().unwrap();
                let holds = |each: u64| {
                    version.cpu_tier_mi().unwrap()
                        <= version.cpu_tier_most_mi(each * u64::from(count))
                };
                assert!(holds(least), "{tier} on {count}: {least}");
                assert!(!holds(least - 1_024), "{tier} on {count}: {least}");
            }
        }
        assert_eq!(with("60Gi", 1).memory_per_gpu_least_mi(), Some(78 * 1_024));
        assert_eq!(version().memory_per_gpu_least_mi(), None);
        // One that no node could hold is counted, and does not wrap.
        let absurd = with("9000000Pi", 8).memory_per_gpu_least_mi().unwrap();
        assert!(absurd > 1 << 40, "{absurd}");
    }

    /// Only a claim that Tenir would make for a model is one of its own.
    #[test]
    fn a_source_names_a_claim_that_tenir_makes() {
        let from = |source: &str| {
            claimed_from(&ModelSource::parse(source).unwrap()).map(|m| m.to_string())
        };
        let answers = Name::new("answers").unwrap();
        let own = format!("pvc://{}", checkpoints_claim(&answers));
        assert_eq!(from(&own).as_deref(), Some("answers"));
        let folder = format!("{own}/9c925d64d727");
        assert_eq!(from(&folder).as_deref(), Some("answers"));
        for other in [
            "pvc://acme-models/answers-checkpoints",
            "pvc://checkpoints/qwen",
            "pvc://answers-checkpoints-2/qwen",
            // No model has such a name, so Tenir makes no such claim.
            "pvc://acme.answers-checkpoints/qwen",
            "pvc://3-checkpoints/qwen",
            "pvc://a-name-that-is-longer-than-thirty-checkpoints/qwen",
            "s3://answers-checkpoints/qwen",
            "hf://acme/answers-checkpoints",
        ] {
            assert_eq!(from(other), None, "{other}");
        }
    }

    /// Eight hex digits can look like a number, such as `12345678` or
    /// `1e234567`: the file quotes such an id, and reads it back as it was.
    #[test]
    fn an_id_that_looks_like_a_number_reads_back() {
        for id in ["12345678", "1e234567", "00000000", "5e4673b0"] {
            let written = ModelVersion {
                id: id.to_owned(),
                ..version()
            };
            let text = serde_saphyr::to_string(&written).unwrap();
            let value: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
            assert_eq!(value["id"], id, "{text}");
        }
    }

    /// Only a model that answers no caller, and whose files are there, can be
    /// stopped. Nothing of it runs then.
    #[test]
    fn only_a_model_on_trial_can_be_stopped() {
        let model = |phase: ModelPhase, weight: u32, stopped: bool| {
            let mut version = ModelVersion {
                phase,
                weight,
                ..version()
            };
            version.id = version.computed_id();
            let class = serde_json::json!({ "name": "chat", "sheddable": true });
            PlacedModel {
                team: Name::new("support").unwrap(),
                name: Name::new("answers").unwrap(),
                served_name: Name::new("answers").unwrap(),
                callers: Vec::new(),
                classes: vec![serde_json::from_value(class).unwrap()],
                volume_size: None,
                stopped,
                scaling: None,
                versions: vec![version],
            }
        };
        let refused = |model: &PlacedModel| {
            let mut errors = Errors::default();
            model.validate(&mut errors, "models[0]");
            let of = |e: &crate::parse::FieldError| e.field.ends_with(".stopped");
            errors.into_vec().iter().any(of)
        };
        for (phase, weight) in [
            (ModelPhase::Fetching, 0),
            (ModelPhase::Proving, 0),
            (ModelPhase::Serving, 100),
        ] {
            let (on, off) = (model(phase, weight, false), model(phase, weight, true));
            assert!(!refused(&on), "{phase:?}");
            assert_eq!(refused(&off), phase != ModelPhase::Proving, "{phase:?}");
            assert_eq!(on.runs(&on.versions[0]), phase != ModelPhase::Fetching);
            assert!(!off.runs(&off.versions[0]), "{phase:?}");
            // An entry that runs says nothing of it, as before.
            let text = serde_saphyr::to_string(&on).unwrap();
            assert!(!text.contains("stopped"), "{text}");
        }
    }

    /// The copies of a model follow its callers while one version answers them
    /// all, tried beside another or not, and between two numbers.
    #[test]
    fn copies_follow_the_callers_of_the_one_version_that_serves() {
        let at = |phase: ModelPhase, weight, replicas| {
            let mut version = version();
            version.max_model_len += u32::from(phase != ModelPhase::Serving);
            version.id = version.computed_id();
            (version.phase, version.weight, version.replicas) = (phase, weight, replicas);
            version
        };
        let model = |versions: Vec<ModelVersion>, least, calls_per_copy| {
            let class = serde_json::json!({ "name": "chat", "sheddable": true });
            PlacedModel {
                team: Name::new("support").unwrap(),
                name: Name::new("answers").unwrap(),
                served_name: Name::new("answers").unwrap(),
                callers: Vec::new(),
                classes: vec![serde_json::from_value(class).unwrap()],
                volume_size: None,
                stopped: false,
                scaling: Some(ModelScaling {
                    least,
                    calls_per_copy,
                }),
                versions,
            }
        };
        let refused = |model: &PlacedModel| {
            let mut errors = Errors::default();
            model.validate(&mut errors, "models[0]");
            let of = |e: &crate::parse::FieldError| e.field.contains(".scaling");
            errors.into_vec().iter().any(of)
        };
        use ModelPhase::{Leaving, Proving, Serving};
        let serves = || at(Serving, 100, 5);
        let follows = model(vec![serves()], 2, 6);
        assert!(!refused(&follows));
        assert!(!refused(&model(vec![serves(), at(Proving, 0, 1)], 2, 6)));
        for (what, model) in [
            ("on trial", model(vec![at(Proving, 0, 5)], 2, 6)),
            (
                "two serve",
                model(vec![at(Serving, 50, 5), at(Serving, 50, 5)], 2, 6),
            ),
            ("one leaves", model(vec![at(Leaving, 0, 5), serves()], 2, 6)),
            ("none", model(vec![serves()], 0, 6)),
            ("one number", model(vec![serves()], 5, 6)),
            ("no call", model(vec![serves()], 2, 0)),
        ] {
            assert!(refused(&model), "{what}");
        }

        // They are fixed at a number that is no more than may run.
        for (count, fixed) in [(0, 1), (1, 1), (3, 3), (5, 5), (9, 5)] {
            let next = follows.fixed_at(count).unwrap();
            assert_eq!((next.versions[0].replicas, &next.scaling), (fixed, &None));
            assert!(follows.is_fixed_by(&next));
            assert!(follows.copies_changed(&next).is_some());
            assert_eq!(next.fixed_at(count), None);
        }
        let mut more = follows.fixed_at(3).unwrap();
        more.versions[0].replicas = 6;
        assert!(!follows.is_fixed_by(&more) && follows.copies_changed(&more).is_some());
        more.callers = vec![crate::agent::Caller::parse("pod:a/b").unwrap()];
        assert_eq!(follows.copies_changed(&more), None);
        assert_eq!(follows.least_copies(&follows.versions[0]), 2);
        assert_eq!(more.least_copies(&more.versions[0]), 6);
    }

    #[test]
    fn the_words_of_a_setting_are_the_ones_the_file_holds() {
        for router in [Router::Blind, Router::CacheAware, Router::Precise] {
            assert_eq!(serde_json::to_value(router).unwrap(), router.as_str());
        }
        for phase in [
            ModelPhase::Fetching,
            ModelPhase::Proving,
            ModelPhase::Serving,
            ModelPhase::Leaving,
        ] {
            assert_eq!(serde_json::to_value(phase).unwrap(), phase.as_str());
        }
        assert_eq!(
            serde_json::to_value(KvCache::Fp8).unwrap(),
            KvCache::Fp8.as_str()
        );
    }
}
