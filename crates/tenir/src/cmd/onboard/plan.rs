// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The plan: from the findings and the state, the ordered steps to "kept".
//! Each step is done by `tenir` itself, is a `click` on one page on GitHub,
//! or is a `choose`, a default from discovery that the person may change.
//! A step the state records as done is left out. The plan names every step,
//! including those this release cannot run yet, which say so when run.

use serde::{Deserialize, Serialize};

use super::finding::{Finding, Status};
use super::state::State;
use crate::cmd::for_models::{Given, Purpose};

pub const DEFAULT_REPOSITORY: &str = "tenir-record";
pub const DEFAULT_CLUSTER: &str = "tenir";
pub const DEFAULT_TEAM: &str = "growth";

/// A step, by a name that stays the same from one release to the next:
/// the state keeps it, and an agent asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepId {
    Owner,
    Repository,
    Cluster,
    Team,
    Preflight,
    Record,
    RulesetCheck,
    VerifyApp,
    VerifyInstall,
    TenirApp,
    TenirInstall,
    Images,
    Gate,
    Install,
    Context,
    Sample,
    Build,
    Placement,
    Kept,
}

impl StepId {
    pub const ALL: [StepId; 19] = [
        Self::Owner,
        Self::Repository,
        Self::Cluster,
        Self::Team,
        Self::Preflight,
        Self::Record,
        Self::RulesetCheck,
        Self::VerifyApp,
        Self::VerifyInstall,
        Self::TenirApp,
        Self::TenirInstall,
        // Before the gate: its first trial pulls Tenir's image, which may
        // come from the person's registry.
        Self::Images,
        Self::Gate,
        Self::Install,
        Self::Context,
        Self::Sample,
        Self::Build,
        Self::Placement,
        Self::Kept,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Repository => "repository",
            Self::Cluster => "cluster",
            Self::Team => "team",
            Self::Preflight => "preflight",
            Self::Record => "record",
            Self::RulesetCheck => "ruleset-check",
            Self::VerifyApp => "verify-app",
            Self::VerifyInstall => "verify-install",
            Self::TenirApp => "tenir-app",
            Self::TenirInstall => "tenir-install",
            Self::Images => "images",
            Self::Gate => "gate",
            Self::Install => "install",
            Self::Context => "context",
            Self::Sample => "sample",
            Self::Build => "build",
            Self::Placement => "placement",
            Self::Kept => "kept",
        }
    }

    pub fn by(self) -> By {
        match self {
            Self::Owner | Self::Repository | Self::Cluster | Self::Team => By::Choose,
            Self::VerifyApp | Self::VerifyInstall | Self::TenirApp | Self::TenirInstall => {
                By::Click
            }
            _ => By::Tenir,
        }
    }

    /// Whether this release of `tenir` can run the step.
    pub fn built(self) -> bool {
        matches!(self.by(), By::Choose | By::Click)
            || matches!(
                self,
                Self::Preflight
                    | Self::Record
                    | Self::RulesetCheck
                    | Self::Gate
                    | Self::Images
                    | Self::Install
                    | Self::Context
                    | Self::Sample
                    | Self::Build
                    | Self::Placement
                    | Self::Kept
            )
    }

    /// The findings that must not be missing for the step to run.
    pub fn needs(self) -> &'static [&'static str] {
        match self {
            Self::Cluster | Self::Team => &[],
            Self::Owner => &["github.cli", "github.owner"],
            Self::Repository => &["github.record"],
            Self::Preflight => &["cluster.context", "registry.named"],
            Self::Record => &[
                "github.cli",
                "github.scopes",
                "github.owner",
                "github.rulesets",
                "github.record",
                "cluster.preflight",
            ],
            Self::RulesetCheck | Self::Gate => &["github.rulesets"],
            Self::VerifyApp | Self::VerifyInstall | Self::TenirApp | Self::TenirInstall => {
                &["github.apps"]
            }
            Self::Images => &["registry.named"],
            Self::Install => &["cluster.context", "cluster.preflight"],
            Self::Context | Self::Sample | Self::Build | Self::Placement | Self::Kept => &[],
        }
    }
}

impl std::fmt::Display for StepId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Who does a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    /// `tenir onboard` does it.
    Tenir,
    /// The person, on one page on GitHub that `tenir onboard` opens.
    Click,
    /// A default from discovery, which the person may change with a flag.
    Choose,
}

impl std::fmt::Display for By {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tenir => "tenir",
            Self::Click => "click",
            Self::Choose => "choose",
        })
    }
}

/// What the plan is for: the chosen values, or the defaults from discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chosen {
    /// `None` while GitHub cannot be read.
    pub owner: Option<String>,
    pub repository: String,
    pub cluster: String,
    /// The command that goes on with this onboarding, which names the cluster
    /// on a machine that has onboarded another.
    #[serde(skip)]
    pub again: String,
    pub team: String,
    /// What the cluster is for.
    #[serde(rename = "for", skip_serializing_if = "Purpose::is_tasks")]
    pub purpose: Purpose,
    /// What the person said of its GPUs.
    #[serde(skip)]
    pub given: Given,
    /// The context of the person's kubeconfig, or `None` while there is
    /// none to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The kubeconfig that holds it, when it is not the one `kubectl` uses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<std::path::PathBuf>,
    /// The registry Tenir pushes wrapped images to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// The mirror and the Secrets that go with it, by their names.
    #[serde(skip_serializing_if = "super::state::RegistryNames::is_empty")]
    pub registry_names: super::state::RegistryNames,
    /// Agent Substrate's storage settings for snapshots, which the charter
    /// passes on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<tenir_record::charter::SnapshotSettings>,
    /// The nodes' image credential provider, which the charter names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_credential_provider: Option<tenir_record::charter::ImageCredentialProvider>,
    /// The volume of Agent Substrate's database, which the charter names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_volume: Option<tenir_record::charter::DatabaseVolume>,
    /// The repository Tenir's own image is pulled from.
    pub image_repository: String,
    /// Where the cluster's pods reach the registry when not at its own
    /// name, given for this run alone: the step `install` tells the keeper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_endpoint: Option<tenir_oci::wrap::Endpoint>,
}

impl Chosen {
    /// What the plan ends with.
    pub fn goal(&self) -> &'static str {
        match self.purpose {
            Purpose::Tasks => "\"kept\"",
            Purpose::Models => "a first model",
        }
    }

    pub fn record(&self) -> String {
        format!(
            "{}/{}",
            self.owner.as_deref().unwrap_or("<owner>"),
            self.repository
        )
    }
}

/// The two apps' names for an owner: GitHub's names are unique on all of
/// GitHub and at most 34 characters long, and `tenir` is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppNames {
    pub verify: String,
    pub tenir: String,
}

pub fn app_names(owner: &str) -> AppNames {
    let mut slug = String::new();
    for c in owner.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let cut = |name: String| -> String {
        let cut: String = name.chars().take(34).collect();
        cut.trim_end_matches('-').to_owned()
    };
    AppNames {
        verify: cut(format!("tenir-verify-{}", slug.trim_matches('-'))),
        tenir: cut(format!("tenir-{}", slug.trim_matches('-'))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// Its place among all the plan's steps, done ones included.
    pub number: usize,
    pub id: StepId,
    pub by: By,
    pub what: String,
    pub why: String,
    /// Whether this release can run it; one that cannot says so when run.
    pub built: bool,
    pub needs: Vec<&'static str>,
    /// The findings it waits on now: missing, and the person's to fix.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waits_on: Vec<&'static str>,
    /// What it asks before it acts, unless the person has answered already.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asks: Option<String>,
    /// The command that runs it, or changes the choice.
    pub command: String,
    /// The command that goes on with this onboarding.
    #[serde(skip)]
    pub again: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub chosen: Chosen,
    /// The steps to do, in order.
    pub steps: Vec<Step>,
    /// The steps the state records as done, in order.
    pub done: Vec<StepId>,
    pub total: usize,
}

impl Plan {
    pub fn next(&self) -> Option<&Step> {
        self.steps.first()
    }

    /// How many of the steps to do are clicks.
    pub fn clicks(&self) -> usize {
        self.steps.iter().filter(|s| s.by == By::Click).count()
    }
}

fn status(findings: &[Finding], id: &str) -> Option<Status> {
    findings.iter().find(|f| f.id == id).map(|f| f.status)
}

/// The plan from the findings, the state and what is chosen.
/// Every step of the plan, the done ones too, in order.
pub fn all(findings: &[Finding], chosen: &Chosen, state: Option<&State>) -> Vec<Step> {
    let done = |id: StepId| state.is_some_and(|s| s.is_done(id));
    let included: Vec<StepId> = StepId::ALL
        .into_iter()
        .filter(|id| match id {
            // The plan is read on the record when it could not be before.
            StepId::RulesetCheck => {
                done(*id) || status(findings, "github.rulesets") == Some(Status::Unknown)
            }
            // What a model runs on is built once the first one is accepted.
            StepId::Sample | StepId::Build | StepId::Placement | StepId::Kept => {
                chosen.purpose == Purpose::Tasks
            }
            _ => true,
        })
        .collect();
    included
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let waits_on: Vec<&'static str> = if done(*id) {
                Vec::new()
            } else {
                id.needs()
                    .iter()
                    .copied()
                    .filter(|need| findings.iter().any(|f| f.id == *need && f.blocks()))
                    .collect()
            };
            let (what, why, asks) = words(*id, chosen);
            Step {
                number: index + 1,
                id: *id,
                by: id.by(),
                what,
                why,
                built: id.built(),
                needs: id.needs().to_vec(),
                waits_on,
                asks,
                command: command(*id, chosen),
                again: chosen.again.clone(),
            }
        })
        .collect()
}

pub fn build(findings: &[Finding], chosen: &Chosen, state: Option<&State>) -> Plan {
    let steps = all(findings, chosen, state);
    let total = steps.len();
    let (done, steps): (Vec<Step>, Vec<Step>) = steps
        .into_iter()
        .partition(|step| state.is_some_and(|s| s.is_done(step.id)));
    Plan {
        chosen: chosen.clone(),
        steps,
        done: done.into_iter().map(|step| step.id).collect(),
        total,
    }
}

fn command(id: StepId, chosen: &Chosen) -> String {
    let again = &chosen.again;
    let flag = |flag: &str, value: &str| format!("{again} {flag} {value}");
    match id {
        StepId::Owner => flag("--owner", chosen.owner.as_deref().unwrap_or("<owner>")),
        StepId::Repository => flag("--record", &chosen.repository),
        StepId::Cluster => flag(
            "--context",
            chosen.context.as_deref().unwrap_or("<context>"),
        ),
        StepId::Team => flag("--team", &chosen.team),
        _ => again.clone(),
    }
}

/// What a step does, why, and what it asks first.
fn words(id: StepId, chosen: &Chosen) -> (String, String, Option<String>) {
    let record = chosen.record();
    let cluster = &chosen.cluster;
    let team = &chosen.team;
    let apps = app_names(chosen.owner.as_deref().unwrap_or("owner"));
    let (what, why, asks) = match id {
        StepId::Owner => (
            format!(
                "The record's owner: {}.",
                chosen.owner.as_deref().unwrap_or("not known until gh can be read")
            ),
            "The record repository and the two GitHub apps belong to it.".to_owned(),
            None,
        ),
        StepId::Repository => (
            format!("The record repository: {record}, private."),
            "The record holds everything Tenir knows and does; every change to it is a pull request.".to_owned(),
            None,
        ),
        StepId::Cluster => (
            format!(
                "The cluster: {}, a context of your kubeconfig, named {cluster} in the record.",
                chosen.context.as_deref().unwrap_or("the context you name with --context")
            ),
            "Tenir is installed on it, through your own credentials, and the charter is its, by this name.".to_owned(),
            None,
        ),
        StepId::Team => (
            format!("The first team: {team}, with you in it."),
            match chosen.purpose {
                Purpose::Tasks => "The sample task is this team's, and the charter gives it a share of the cluster.",
                Purpose::Models => "The first model is this team's, and the charter gives it the GPUs that are there.",
            }
            .to_owned(),
            None,
        ),
        StepId::Preflight => (
            format!(
                "Read the cluster {cluster} through its context, and judge what it offers against what this release's packs need{}.",
                match (chosen.registry.as_deref(), chosen.purpose) {
                    (None, Purpose::Models) => String::new(),
                    (registry, _) => format!(
                        ", with the registry {} and the Secrets you made for it",
                        registry.unwrap_or("you name with --registry")
                    ),
                }
            ),
            "Tenir builds the platform on it, and onboarding changes nothing on it until Tenir is installed.".to_owned(),
            None,
        ),
        StepId::Record => (
            format!(
                "Create {record}, private, and commit its first files: the charter of {cluster} with team {team} and its share, and the gate's workflow."
            ),
            "Every change to the platform is a pull request on the record, which the gate judges.".to_owned(),
            Some(format!("Create the private repository {record} on GitHub, with the charter of {cluster} as its first commit?")),
        ),
        StepId::RulesetCheck => (
            format!("Check on {record} whether its owner's plan allows a ruleset on a private repository."),
            "Where it does, the ruleset tenir-gate requires the gate's check; where it does not, the keeper enforces the gate. No plan is paid for either way.".to_owned(),
            None,
        ),
        StepId::VerifyApp => (
            format!("Create the app {} on GitHub, on the page this opens.", apps.verify),
            "It posts the gate's check, tenir/verify, and nothing else. Its key goes to the record's protected environment alone.".to_owned(),
            None,
        ),
        StepId::VerifyInstall => (
            format!("Install {} on {record} alone.", apps.verify),
            "The gate's check comes from this installation alone.".to_owned(),
            None,
        ),
        StepId::TenirApp => (
            format!("Create Tenir's app {} on GitHub, on the page this opens.", apps.tenir),
            "Tenir opens its pull requests and reads the record as this app. Its key goes to the cluster alone.".to_owned(),
            None,
        ),
        StepId::TenirInstall => (
            format!("Install and authorise {} on {record} alone. The same click signs you in.", apps.tenir),
            "The keeper acts through this installation, and you act as yourself through the sign-in.".to_owned(),
            None,
        ),
        StepId::Gate => (
            format!(
                "Set up the gate on {record}: its variables, the environment tenir-verify with the key, the Actions permissions, and the ruleset tenir-gate where the owner's plan allows one; then a test pull request shows that the check comes from {}, on GitHub's runners.",
                apps.verify
            ),
            "A change merges only once the gate has passed on it.".to_owned(),
            None,
        ),
        StepId::Images => (
            "Pin Tenir's own image by its digest, and when you name a mirror, check that it holds every image this release's packs pin.".to_owned(),
            "The cluster pulls each image from where the release pins it, or from your mirror. Onboarding copies nothing: copying into a mirror is yours, with tenir copy-images if you like.".to_owned(),
            None,
        ),
        StepId::Install => (
            format!(
                "Install Tenir on the cluster {cluster}, as you, through the context {}: Argo CD, the keeper and its Secrets. Then wait for the keeper.",
                chosen.context.as_deref().unwrap_or("you name")
            ),
            "The keeper builds and keeps the platform from the record.".to_owned(),
            Some(format!("Apply Tenir's bootstrap manifests to the cluster {cluster}?")),
        ),
        StepId::Context => (
            "Keep the record's name, Tenir's app's Client ID and its client secret's file, the tenir-verify app's ID and the keeper's address beside your sign-in, in context.json.".to_owned(),
            "Then tenir's commands need no variables: a flag or its variable still comes first.".to_owned(),
            None,
        ),
        StepId::Sample => (
            format!("Make the sample agent echo on the cluster, with a Job that pushes it to the registry with your push Secret, declare it as team {team}'s workload, and accept it."),
            "It is the task Tenir runs and keeps at the end.".to_owned(),
            None,
        ),
        StepId::Build => (
            format!("Approve the platform's first build on {cluster} in your name, as ops, when its pull request is there; then wait until the build is done."),
            "The charter asks ops about installs, and one approval covers every step of the build. If a step fails, the undo of the build is asked for too, and never approved unasked.".to_owned(),
            Some(format!("Approve the first build of the platform on {cluster} in your name, as ops?")),
        ),
        StepId::Placement => (
            format!("Approve the placement of {team}/echo on {cluster} in your name, as ops, when its pull request is there; then wait until it is merged."),
            "The charter asks ops about a new team's first placement.".to_owned(),
            Some(format!("Approve the placement of {team}/echo on {cluster} in your name, as ops?")),
        ),
        StepId::Kept => (
            format!("Wait until {team}/echo is kept: its scenario proven."),
            "From then on Tenir runs it and keeps it.".to_owned(),
            None,
        ),
    };
    (what, why, asks)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cmd::onboard::finding::Probe;

    fn chosen() -> Chosen {
        Chosen {
            owner: Some("alice".into()),
            repository: DEFAULT_REPOSITORY.into(),
            cluster: DEFAULT_CLUSTER.into(),
            again: "tenir onboard".into(),
            purpose: Purpose::Tasks,
            given: Given::default(),
            team: DEFAULT_TEAM.into(),
            context: Some("lab".into()),
            kubeconfig: None,
            registry: Some("registry.example.com/acme".into()),
            registry_names: Default::default(),
            snapshot_storage: None,
            image_credential_provider: None,
            database_volume: None,
            image_repository: tenir_packs::mirror::TENIR_REPOSITORY.into(),
            registry_endpoint: None,
        }
    }

    /// The findings on a machine with a signed-in `gh`, a context
    /// that answers and a registry named.
    pub(crate) fn only_gh() -> Vec<Finding> {
        let mut findings: Vec<Finding> = [
            "github.cli",
            "github.scopes",
            "github.owner",
            "github.rulesets",
            "cluster.context",
            "cluster.preflight",
            "registry.named",
        ]
        .into_iter()
        .map(|id| Finding::found(id, Probe::Github, "found"))
        .collect();
        for id in ["github.record", "github.apps"] {
            findings.push(Finding::made_by_a_step(
                id,
                Probe::Github,
                "not yet",
                "a step makes it",
            ));
        }
        findings
    }

    #[test]
    fn every_step_with_four_clicks() {
        let plan = build(&only_gh(), &chosen(), None);
        let ids: Vec<&str> = plan.steps.iter().map(|s| s.id.name()).collect();
        assert_eq!(
            ids,
            [
                "owner",
                "repository",
                "cluster",
                "team",
                "preflight",
                "record",
                "verify-app",
                "verify-install",
                "tenir-app",
                "tenir-install",
                "images",
                "gate",
                "install",
                "context",
                "sample",
                "build",
                "placement",
                "kept",
            ]
        );
        assert_eq!(plan.clicks(), 4);
        assert_eq!(plan.total, 18);
        assert!(plan.done.is_empty());
        for step in &plan.steps {
            assert!(step.waits_on.is_empty(), "{step:?}");
            assert!(step.built, "{step:?}");
        }
        assert_eq!(plan.steps.iter().filter(|s| s.by == By::Choose).count(), 4);
        let record = plan
            .steps
            .iter()
            .find(|s| s.id == StepId::Record)
            .expect("record");
        assert_eq!(
            record.asks.as_deref(),
            Some(
                "Create the private repository alice/tenir-record on GitHub, with the charter of tenir as its first commit?"
            )
        );
    }

    /// A cluster for models has no sample task, and nothing to build before
    /// its first model.
    #[test]
    fn the_steps_for_models_are_those_for_tasks_up_to_the_context() {
        let models = Chosen {
            purpose: Purpose::Models,
            ..chosen()
        };
        let of = |chosen: &Chosen| -> Vec<StepId> {
            let plan = build(&only_gh(), chosen, None);
            plan.steps.iter().map(|s| s.id).collect()
        };
        let (tasks, models) = (of(&chosen()), of(&models));
        assert_eq!(models, tasks[..14]);
        assert_eq!(models.last(), Some(&StepId::Context));
    }

    /// The gate's first trial pulls Tenir's image, which may come from the
    /// person's registry: the images are copied there first.
    #[test]
    fn the_images_are_copied_before_the_gate_is_tried() {
        let place = |id: StepId| StepId::ALL.iter().position(|s| *s == id).expect("a step");
        assert!(place(StepId::Images) < place(StepId::Gate));
        // What each needs is made before it: the registry and its files by
        // preflight, the record and the apps by the clicks.
        assert!(place(StepId::Preflight) < place(StepId::Images));
        assert!(place(StepId::TenirInstall) < place(StepId::Gate));
        assert!(place(StepId::Gate) < place(StepId::Install));
        let steps: Vec<StepId> = build(&only_gh(), &chosen(), None)
            .steps
            .iter()
            .map(|s| s.id)
            .collect();
        let images = steps.iter().position(|s| *s == StepId::Images);
        assert_eq!(images.map(|at| steps[at + 1]), Some(StepId::Gate));
    }

    /// A release before this one tried the gate before the images: a state
    /// it saved after the gate goes on with the images, the gate left done.
    #[test]
    fn a_state_saved_after_the_gate_and_before_the_images_goes_on_with_the_images() {
        let mut state = State::new("tenir");
        for id in StepId::ALL {
            if id == StepId::Images {
                break;
            }
            state.mark_done(id, None);
        }
        state.mark_done(StepId::Gate, None);
        let plan = build(&only_gh(), &chosen(), Some(&state));
        assert_eq!(plan.next().map(|s| s.id), Some(StepId::Images));
        let next: Vec<StepId> = plan.steps.iter().map(|s| s.id).take(2).collect();
        assert_eq!(next, [StepId::Images, StepId::Install]);
        assert!(plan.done.contains(&StepId::Gate));
    }

    #[test]
    fn a_done_step_is_left_out() {
        let mut state = State::new("tenir");
        state.mark_done(StepId::Owner, None);
        state.mark_done(StepId::Repository, None);
        let plan = build(&only_gh(), &chosen(), Some(&state));
        assert_eq!(plan.done, [StepId::Owner, StepId::Repository]);
        assert_eq!(plan.next().map(|s| s.id), Some(StepId::Cluster));
        assert!(
            plan.steps
                .iter()
                .all(|s| !matches!(s.id, StepId::Owner | StepId::Repository))
        );
        assert_eq!(
            plan.next().map(|s| s.number),
            Some(3),
            "numbers count the done steps"
        );
        assert_eq!(plan.total, 18);
    }

    #[test]
    fn a_blocking_finding_holds_the_steps_that_need_it() {
        let mut findings = only_gh();
        let scopes = findings
            .iter_mut()
            .find(|f| f.id == "github.scopes")
            .expect("scopes");
        *scopes = Finding::missing(
            "github.scopes",
            Probe::Github,
            "lacks workflow",
            "gh auth refresh -h github.com -s workflow",
        );
        let plan = build(&findings, &chosen(), None);
        let waiting: Vec<StepId> = plan
            .steps
            .iter()
            .filter(|s| !s.waits_on.is_empty())
            .map(|s| s.id)
            .collect();
        assert_eq!(waiting, [StepId::Record]);
    }

    #[test]
    fn conditional_steps_appear_when_the_findings_ask_for_them() {
        let mut findings = only_gh();
        for f in &mut findings {
            if f.id == "github.rulesets" {
                f.status = Status::Unknown;
            }
        }
        let plan = build(&findings, &chosen(), None);
        assert!(plan.steps.iter().any(|s| s.id == StepId::RulesetCheck));
        assert_eq!(plan.total, 19);
    }

    #[test]
    fn app_names_fit_github() {
        assert_eq!(
            app_names("AveryQuinn"),
            AppNames {
                verify: "tenir-verify-averyquinn".into(),
                tenir: "tenir-averyquinn".into()
            }
        );
        let long = app_names("a-very-long-organisation-name-of-thirty-nine");
        assert!(
            long.verify.len() <= 34 && long.tenir.len() <= 34,
            "{long:?}"
        );
        assert!(!long.verify.ends_with('-'));
    }
}
