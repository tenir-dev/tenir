// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The run: the plan's steps in order, from where the state says it
//! stopped. Each step that ends is recorded in the state at once, so a run
//! killed after any step goes on from there. A step that waits on the
//! person, that this release cannot run, or that fails stops the run, and
//! the run says which step it was.

use super::plan::{Chosen, Plan, Step, StepId};
use super::state::{State, Store};
use tenir_record::charter::SnapshotStorage;

use crate::cmd::for_models::{self, Purpose, Settled};
use crate::cmd::snapshot_storage;

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Done; the line, when there is one, goes into the state.
    Done(Option<String>),
    /// It waits on the person, for this reason.
    Waits(String),
    /// The same, and this command goes on, and no other.
    WaitsToRun(String, String),
}

/// What runs each step. Each part of onboarding adds its steps here.
pub trait Steps {
    async fn run(&mut self, step: &Step, state: &mut State) -> anyhow::Result<Outcome>;
}

/// Where a run stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// Every step is done.
    Kept,
    /// The step the run was asked to stop after is done.
    Until(StepId),
    NotBuilt(Box<Step>),
    Waits {
        step: Box<Step>,
        why: String,
        /// The command that goes on, where it is not the same again.
        run: Option<String>,
    },
    /// The step failed, for this reason. The steps done before it stay
    /// saved, and a run again goes on from it.
    Failed {
        step: Box<Step>,
        why: String,
    },
}

/// Runs the plan's steps, saving the state after each one that ends;
/// `done` hears of each.
#[cfg(test)]
pub async fn run(
    plan: &Plan,
    store: &Store,
    state: &mut State,
    steps: &mut impl Steps,
    done: &mut dyn FnMut(&Step),
) -> anyhow::Result<End> {
    run_until(plan, store, state, steps, done, None).await
}

/// The same, stopping once the step `until` is done.
pub async fn run_until(
    plan: &Plan,
    store: &Store,
    state: &mut State,
    steps: &mut impl Steps,
    done: &mut dyn FnMut(&Step),
    until: Option<StepId>,
) -> anyhow::Result<End> {
    for step in &plan.steps {
        if until.is_some_and(|u| state.is_done(u)) {
            return Ok(End::Until(until.expect("some")));
        }
        if state.is_done(step.id) {
            continue;
        }
        if !step.waits_on.is_empty() {
            return Ok(End::Waits {
                step: Box::new(step.clone()),
                why: format!("it needs {} fixed first", step.waits_on.join(", ")),
                run: None,
            });
        }
        // The plan says which steps this release can run.
        if !step.built {
            return Ok(End::NotBuilt(Box::new(step.clone())));
        }
        let outcome = match steps.run(step, state).await {
            Ok(outcome) => outcome,
            // Such as the sample's acceptance, when the gate has not judged
            // it in time.
            Err(e) if crate::cmd::exit::of(&e) == crate::cmd::exit::WAITS => {
                return Ok(End::Waits {
                    step: Box::new(step.clone()),
                    why: format!("{e:#}"),
                    run: None,
                });
            }
            Err(e) => {
                return Ok(End::Failed {
                    step: Box::new(step.clone()),
                    why: format!("{e:#}"),
                });
            }
        };
        match outcome {
            Outcome::Done(note) => {
                state.mark_done(step.id, note);
                store.save(state)?;
                done(step);
            }
            Outcome::Waits(why) => {
                return Ok(End::Waits {
                    step: Box::new(step.clone()),
                    why,
                    run: None,
                });
            }
            Outcome::WaitsToRun(why, run) => {
                return Ok(End::Waits {
                    step: Box::new(step.clone()),
                    why,
                    run: Some(run),
                });
            }
        }
    }
    Ok(match until {
        Some(step) if state.is_done(step) => End::Until(step),
        _ => End::Kept,
    })
}

/// Keeps among the choices what was given for the cluster, so that a run
/// again with no flags takes the same cluster and settings: the context,
/// the kubeconfig, the registry, its mirror and its Secrets, the settings
/// for snapshots, the nodes' image credential provider and the volume of
/// Agent Substrate's database.
fn keep_given(state: &mut State, chosen: &Chosen, context: &str) {
    state.chosen.gpus.clone_from(&chosen.given);
    if chosen.purpose == Purpose::Models {
        state.chosen.snapshot = None;
    }
    state.chosen.context = Some(context.to_owned());
    state.chosen.kubeconfig.clone_from(&chosen.kubeconfig);
    state.chosen.registry.clone_from(&chosen.registry);
    state
        .chosen
        .registry_names
        .clone_from(&chosen.registry_names);
    state
        .chosen
        .snapshot_storage
        .clone_from(&chosen.snapshot_storage);
    // The settings replace the bucket that a state of 0.8.0 or 0.8.1 kept.
    if state.chosen.snapshot_storage.is_some() {
        state.chosen.snapshot = None;
    }
    state
        .chosen
        .image_credential_provider
        .clone_from(&chosen.image_credential_provider);
    state
        .chosen
        .database_volume
        .clone_from(&chosen.database_volume);
}

/// Why the run waits when preflight finds `count` requirements of the
/// cluster not met: each one, as `<pack>/<id>: <reason>`, and the command
/// that says what each needs.
fn not_met(
    count: usize,
    reasons: &[String],
    cluster: &str,
    context: &str,
    kubeconfig: Option<&std::path::Path>,
    purpose: Purpose,
) -> String {
    let kubeconfig = kubeconfig
        .map(|path| format!(" --kubeconfig {}", path.display()))
        .unwrap_or_default();
    // Without a charter, preflight judges a cluster for tasks.
    let more = match purpose {
        Purpose::Tasks => {
            format!("; tenir preflight --context {context}{kubeconfig} says what each needs")
        }
        Purpose::Models => String::new(),
    };
    let reasons: Vec<&str> = reasons
        .iter()
        .map(|reason| reason.trim_end_matches('.'))
        .collect();
    format!(
        "tenir preflight finds {count} requirement(s) of the cluster {cluster} not met, through the context {context}: {}{more}",
        reasons.join("; ")
    )
}

/// Which change the person agrees to, once, before onboarding makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The person's cluster, and what is applied to it through their context.
    Cluster,
    /// The record repository, and the gate on GitHub.
    Github,
}

/// An approval that `--approve` gives beforehand, in the person's name as
/// ops, to Tenir's pull request of that kind once it is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Approval {
    /// The platform's first build.
    Build,
    /// The sample task's placement.
    Placement,
}

impl std::fmt::Display for Approval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Build => "build",
            Self::Placement => "placement",
        })
    }
}

/// What the steps need from the run: the person's answers and where
/// Tenir keeps its tools.
pub struct Env<'a> {
    /// `--yes`: the person agreed beforehand.
    pub yes: bool,
    /// `--approve`: the approvals the person gave beforehand.
    pub approve: Vec<Approval>,
    /// The command that goes on with this onboarding, for the lines that
    /// name it.
    pub again: String,
    /// Whether a question can be asked at a prompt.
    pub interactive: bool,
    /// Whether what no node says is asked: at a terminal that shows it, and
    /// not with `--yes`.
    pub asks: bool,
    pub store: &'a Store,
    /// GitHub's API, and its pages.
    pub api: String,
    pub web: String,
    /// Where the step `sample` reaches registries not at their own names.
    pub sample_endpoints: Vec<tenir_oci::Endpoint>,
    /// Tells the person what to do, even when the run prints JSON.
    pub tell: &'a (dyn Fn(&str) + Sync),
    /// Says what a step is doing, as it does it.
    pub say: &'a (dyn Fn(&str) + Sync),
}

impl Env<'_> {
    /// `None` once the person agrees, kept in the state at once; otherwise
    /// why the step waits.
    pub fn agree(
        &self,
        side: Side,
        question: &str,
        state: &mut State,
    ) -> anyhow::Result<Option<String>> {
        let given = match side {
            Side::Cluster => state.agreed.cluster.is_some(),
            Side::Github => state.agreed.github.is_some(),
        };
        if given {
            return Ok(None);
        }
        let yes = if self.yes {
            true
        } else if self.interactive {
            if !ask(question)? {
                return Ok(Some(format!("you answered no to: {question}")));
            }
            true
        } else {
            false
        };
        if !yes {
            return Ok(Some(format!(
                "it asks first: {question} Run {} --yes once you agree",
                self.again
            )));
        }
        let now = Some(jiff::Timestamp::now());
        match side {
            Side::Cluster => state.agreed.cluster = now,
            Side::Github => state.agreed.github = now,
        }
        self.store.save(state)?;
        Ok(None)
    }

    /// `None` once the person approves: beforehand with `--approve what`,
    /// or at the prompt after `about`. Otherwise why the step waits. An
    /// approval without `what`, the undo of a build, is asked at a prompt
    /// alone. `--yes` gives none.
    pub fn approval(
        &self,
        what: Option<Approval>,
        about: &[String],
        question: &str,
    ) -> anyhow::Result<Option<String>> {
        if what.is_some_and(|what| self.approve.contains(&what)) {
            return Ok(None);
        }
        if self.interactive {
            for line in about {
                (self.tell)(line);
            }
            if ask(question)? {
                return Ok(None);
            }
            return Ok(Some(format!("you answered no to: {question}")));
        }
        let about = about.join(" ");
        Ok(Some(match what {
            Some(what) => format!(
                "{about} It asks first: {question} Run {} --approve {what} once you agree, or approve it on GitHub yourself",
                self.again
            ),
            None => format!(
                "{about} It is asked at a prompt alone: {question} Run {} in a terminal, or approve it on GitHub yourself",
                self.again
            ),
        }))
    }
}

/// Asks at the prompt, through the secret filter; `true` for a yes.
pub fn ask(question: &str) -> anyhow::Result<bool> {
    use std::io::Write as _;
    print!("{} [y/N] ", super::shown::shown(question));
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    tokio::task::block_in_place(|| std::io::stdin().read_line(&mut answer))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Asks at the prompt for a line, through the secret filter.
pub fn ask_text(question: &str) -> anyhow::Result<String> {
    use std::io::Write as _;
    print!("{} ", super::shown::shown(question));
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let read = tokio::task::block_in_place(|| std::io::stdin().read_line(&mut answer))?;
    if read == 0 {
        anyhow::bail!("no answer was given");
    }
    Ok(answer.trim().to_owned())
}

/// The steps this release runs: the choices, preflight on the person's
/// cluster, the record, the two apps and the gate, and from the sample task
/// to "kept". Every other step says that it is not built yet.
pub struct Release<'a> {
    pub plan: &'a Plan,
    pub env: &'a Env<'a>,
    /// The listener of the four clicks, once started.
    pub listener: Option<super::apps::Listener>,
    /// The changes named as waiting for ops, which onboarding leaves.
    pub named: super::approve::Named,
}

impl Steps for Release<'_> {
    async fn run(&mut self, step: &Step, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        match step.id {
            StepId::Owner => match &chosen.owner {
                Some(owner) => state.chosen.owner = Some(owner.clone()),
                None => {
                    return Ok(Outcome::Waits(format!(
                        "GitHub could not be read, so there is no owner to choose: run {} discover",
                        self.env.again
                    )));
                }
            },
            StepId::Repository => state.chosen.repository = Some(chosen.repository.clone()),
            StepId::Team => state.chosen.team = Some(chosen.team.clone()),
            // The state is the cluster's, by its name.
            StepId::Cluster => {}
            StepId::Preflight => return self.preflight(state).await,
            StepId::Record => return self.record(state).await,
            StepId::RulesetCheck => return self.ruleset_check(state).await,
            StepId::VerifyApp | StepId::VerifyInstall | StepId::TenirApp | StepId::TenirInstall => {
                return self.click(step.id, state).await;
            }
            StepId::Gate => return self.gate(state).await,
            StepId::Images => return self.images(state).await,
            StepId::Install => return self.install(state).await,
            StepId::Context => return self.context(state),
            StepId::Sample => return self.sample(state).await,
            StepId::Build | StepId::Placement | StepId::Kept => {
                let ctx = self.to_kept(state).await?;
                let named = &mut self.named;
                return match step.id {
                    StepId::Build => super::approve::build(&ctx, self.env, named).await,
                    StepId::Placement => super::approve::placement(&ctx, self.env, named).await,
                    _ => super::kept::kept(&ctx, self.env, named).await,
                };
            }
        }
        Ok(Outcome::Done(None))
    }
}

impl<'a> Release<'a> {
    /// The charter's `registry` from what is chosen: where wrapped images
    /// go, the mirror, and the Secrets by their names.
    fn registry(state: &State) -> anyhow::Result<tenir_record::charter::Registry> {
        Self::registry_if_any(state)?.ok_or_else(|| anyhow::anyhow!("no registry is named yet"))
    }

    /// The same, or `None` on a cluster for models where none is named: Tenir
    /// pushes nothing for models.
    fn registry_if_any(state: &State) -> anyhow::Result<Option<tenir_record::charter::Registry>> {
        let chosen = &state.chosen;
        match chosen.registry.as_deref() {
            Some(wraps) => chosen.registry_names.registry(wraps).map(Some),
            None if chosen.purpose == Some(Purpose::Models) => Ok(None),
            None => anyhow::bail!("no registry is named yet"),
        }
    }

    /// One of the four clicks: the listener, started at the first, then
    /// what the person's click on GitHub made.
    async fn click(&mut self, id: StepId, state: &mut State) -> anyhow::Result<Outcome> {
        use super::apps::{self, Listener, Progress, Settings, Target};
        let Some(record) = state.record.clone() else {
            anyhow::bail!("the record repository is not made yet");
        };
        if self.listener.is_none() {
            let github = super::gh::GitHub::from_gh(&self.env.api).await?;
            let owner_name = record
                .repository
                .split('/')
                .next()
                .unwrap_or_default()
                .to_owned();
            let owner = github
                .expect(
                    reqwest::Method::GET,
                    &format!("/users/{owner_name}"),
                    None,
                    &[200],
                )
                .await?;
            let repository = github
                .expect(
                    reqwest::Method::GET,
                    &format!("/repos/{}", record.repository),
                    None,
                    &[200],
                )
                .await?;
            let target = Target {
                owner: owner_name.clone(),
                owner_id: owner["id"].as_u64().unwrap_or_default(),
                organization: owner["type"].as_str() == Some("Organization"),
                repository: record.repository.clone(),
                repository_id: repository["id"].as_u64().unwrap_or_default(),
            };
            let listener = Listener::start(Settings {
                web: self.env.web.clone(),
                api: self.env.api.clone(),
                target,
                names: super::plan::app_names(&owner_name),
                keys: self.env.store.keys(&self.plan.chosen.cluster),
                port: state.apps.port,
                before: Progress {
                    verify: state.apps.verify.clone(),
                    tenir: state.apps.tenir.clone(),
                    signed_in: None,
                    error: None,
                },
                keep_sign_in: Box::new(crate::cmd::login::save_from_onboarding),
            })
            .await?;
            state.apps.port = Some(listener.port());
            self.env.store.save(state)?;
            (self.env.tell)(&format!(
                "Open {} in your browser. It takes you to the four pages on GitHub that make the two apps and install them on {} alone: one click on each.",
                listener.address, record.repository
            ));
            if self.env.interactive {
                let _ = super::exec::change(
                    &super::exec::Change::Open {
                        url: listener.address.clone(),
                    },
                    std::time::Duration::from_secs(10),
                )
                .await;
            }
            self.listener = Some(listener);
        }
        let listener = self.listener.as_ref().expect("started");
        let installed = |app: &Option<super::state::App>| {
            app.as_ref().is_some_and(|a| a.installation_id.is_some())
        };
        let progress = match id {
            StepId::VerifyApp => {
                listener
                    .wait(apps::CLICK_LIMIT, |p| p.verify.is_some())
                    .await?
            }
            StepId::VerifyInstall => {
                listener
                    .wait(apps::CLICK_LIMIT, |p| installed(&p.verify))
                    .await?
            }
            StepId::TenirApp => {
                listener
                    .wait(apps::CLICK_LIMIT, |p| p.tenir.is_some())
                    .await?
            }
            _ => {
                listener
                    .wait(apps::CLICK_LIMIT, |p| {
                        installed(&p.tenir) && p.signed_in.is_some()
                    })
                    .await?
            }
        };
        state.apps.verify.clone_from(&progress.verify);
        state.apps.tenir.clone_from(&progress.tenir);
        let app = |a: &Option<super::state::App>| a.clone().expect("waited for");
        let note = match id {
            StepId::VerifyApp => {
                let a = app(&progress.verify);
                format!("{}, App ID {}", a.slug, a.id)
            }
            StepId::VerifyInstall => {
                let a = app(&progress.verify);
                format!(
                    "installation {} on {} alone",
                    a.installation_id.unwrap_or_default(),
                    record.repository
                )
            }
            StepId::TenirApp => {
                let a = app(&progress.tenir);
                format!("{}, App ID {}", a.slug, a.id)
            }
            _ => {
                let (verify, tenir) = (app(&progress.verify), app(&progress.tenir));
                for (made, wanted) in [
                    (&verify, &apps::VERIFY_PERMISSIONS[..]),
                    (&tenir, &apps::TENIR_PERMISSIONS[..]),
                ] {
                    let found = apps::permissions(&self.env.api, made).await?;
                    let wanted: Vec<(String, String)> = wanted
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                        .collect();
                    if found != wanted {
                        anyhow::bail!(
                            "the app {} has the permissions {found:?}, where the gate guide's are {wanted:?}",
                            made.slug
                        );
                    }
                }
                format!(
                    "installation {} on {} alone; signed in as {}; both apps have the gate guide's permissions",
                    tenir.installation_id.unwrap_or_default(),
                    record.repository,
                    progress.signed_in.clone().unwrap_or_default()
                )
            }
        };
        Ok(Outcome::Done(Some(note)))
    }

    async fn record(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let Some(owner) = chosen.owner.clone() else {
            return Ok(Outcome::Waits(format!(
                "GitHub could not be read, so there is no owner: run {} discover",
                self.env.again
            )));
        };
        let (Some(context), Ok(named)) =
            (state.chosen.context.clone(), Self::registry_if_any(state))
        else {
            anyhow::bail!("preflight has not read the cluster {} yet", chosen.cluster);
        };
        let kubeconfig = state.chosen.kubeconfig.clone();
        let snapshot = state.chosen.snapshot_storage.clone();
        let provider = state.chosen.image_credential_provider.clone();
        let volume = state.chosen.database_volume.clone();
        let full = format!("{owner}/{}", chosen.repository);
        let question = format!(
            "Create the private repository {full} on GitHub, with the charter of {} as its first commit?",
            chosen.cluster
        );
        if let Some(why) = self.env.agree(Side::Github, &question, state)? {
            return Ok(Outcome::Waits(why));
        }
        let github = super::gh::GitHub::from_gh(&self.env.api).await?;
        let keep = self.env.store.keys(&chosen.cluster);
        let ask = named.as_ref().map(|named| {
            crate::cmd::preflight::RegistryAsk::of(tenir_record::charter::RegistryUse::Named(named))
        });
        let before = state.clone();
        let made = |made: &super::record::Made| {
            let mut state = before.clone();
            state.record = Some(made.clone());
            self.env.store.save(&state).map(drop)
        };
        let inputs = super::record::Inputs {
            owner: &owner,
            repository: &chosen.repository,
            cluster: &chosen.cluster,
            team: &chosen.team,
            context: &context,
            kubeconfig: kubeconfig.as_deref(),
            registry: ask.as_ref(),
            snapshot: snapshot.as_ref(),
            image_credential_provider: provider.as_ref(),
            database_volume: volume.as_ref(),
            models: before.models(),
            keep: &keep,
            made: &made,
            say: self.env.say,
        };
        match super::record::make(&github, &inputs, &mut state.record).await {
            Ok(note) => Ok(Outcome::Done(Some(note))),
            Err(e) => {
                // What was made stays known, for a run again.
                self.env.store.save(state)?;
                Err(e)
            }
        }
    }

    async fn ruleset_check(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let Some(made) = state.record.clone() else {
            anyhow::bail!("the record repository is not made yet");
        };
        let github = super::gh::GitHub::from_gh(&self.env.api).await?;
        if super::record::rulesets_allowed(&github, &made).await? {
            return Ok(Outcome::Done(Some(format!(
                "{} may have a ruleset",
                made.repository
            ))));
        }
        Ok(Outcome::Done(Some(format!(
            "{}'s plan allows no ruleset on a private repository, so the keeper enforces the gate on {}",
            made.repository.split('/').next().unwrap_or_default(),
            made.repository
        ))))
    }

    async fn gate(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let (Some(record), Some(verify)) = (state.record.clone(), state.apps.verify.clone()) else {
            anyhow::bail!("the record repository and the app tenir-verify are not made yet");
        };
        Self::registry_if_any(state)?;
        let registry = state.chosen.registry.clone();
        let github = super::gh::GitHub::from_gh(&self.env.api).await?;
        let image_repository = &self.plan.chosen.image_repository;
        state.chosen.image_repository = Some(image_repository.clone());
        let inputs = super::gate::Inputs {
            record: &record,
            verify: &verify,
            image_repository,
            registry: registry.as_deref(),
            say: self.env.say,
        };
        match super::gate::make(&github, &inputs, &mut state.gate).await {
            Ok(note) => Ok(Outcome::Done(Some(note))),
            Err(e) if e.downcast_ref::<super::gate::SignInMissing>().is_some() => {
                self.env.store.save(state)?;
                Ok(Outcome::Waits(e.to_string()))
            }
            Err(e) => {
                // The mirror lost Tenir's image since the step `images`:
                // a run again checks it before the gate is tried again.
                if e.downcast_ref::<super::gate::ImageMissing>().is_some() {
                    state.undo(StepId::Images);
                }
                self.env.store.save(state)?;
                Err(e)
            }
        }
    }

    /// Tenir's own image, pinned by digest for the step `install`, and the
    /// release's images in the mirror, when the charter names one.
    async fn images(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let repository = &self.plan.chosen.image_repository;
        state.chosen.image_repository = Some(repository.clone());
        // The gate judges with the image the cluster runs: a gate done with
        // another repository, or without onboarding keeping which, is told
        // this one before its image is copied.
        let told = state.gate.as_ref().map(|g| g.image_repository.as_ref());
        if state.is_done(StepId::Gate)
            && let Some(told) = told
            && told != Some(repository)
            && let Some(record) = state.record.clone()
        {
            (self.env.say)(&format!(
                "Telling the gate on {} that Tenir's image comes from {repository}.",
                record.repository
            ));
            let github = super::gh::GitHub::from_gh(&self.env.api).await?;
            if let Some(made) = state.gate.as_mut() {
                super::gate::name_image_repository(&github, &record, repository, made).await?;
            }
            self.env.store.save(state)?;
        }
        let mirror = state.chosen.registry_names.mirror.clone();
        // A mirror this machine may not read is read on the cluster, with
        // the Secret the keeper reads it with: the read Secret, else the
        // push Secret.
        let named = Self::registry_if_any(state).ok().flatten();
        let reader = named.as_ref().map(|r| {
            r.read_secret
                .as_ref()
                .unwrap_or(&r.push_secret)
                .as_str()
                .to_owned()
        });
        let pull_secret = named
            .as_ref()
            .and_then(|r| r.pull_secret.as_ref().map(|p| p.as_str().to_owned()));
        let context = state.chosen.context.clone();
        let kubeconfig = state.chosen.kubeconfig.clone();
        let endpoints: Vec<tenir_oci::Endpoint> = self
            .plan
            .chosen
            .registry_endpoint
            .iter()
            .chain(&self.env.sample_endpoints)
            .cloned()
            .collect();
        let cluster = match (&context, &reader) {
            (Some(context), Some(reader)) => Some(super::images::Cluster {
                context,
                kubeconfig: kubeconfig.as_deref(),
                reader,
                pull_secret: pull_secret.as_deref(),
                endpoints: &endpoints,
            }),
            _ => None,
        };
        let needs = match (state.models(), &state.record) {
            (Some(models), Some(record)) => {
                let charter = models.judged_by(&state.cluster, &self.plan.chosen.team)?;
                Some((
                    crate::cmd::preflight::needs_of_models(&charter),
                    record.repository.clone(),
                ))
            }
            _ => None,
        };
        let models = needs
            .as_ref()
            .map(|(needs, record)| super::images::ForModels {
                needs,
                cluster: &self.plan.chosen.cluster,
                record,
            });
        let inputs = super::images::Inputs {
            repository,
            mirror: mirror.as_deref(),
            models,
            cluster,
            say: self.env.say,
        };
        Ok(match super::images::make(&inputs).await? {
            super::images::Ended::Done { made, note } => {
                state.images = Some(made);
                Outcome::Done(Some(note))
            }
            super::images::Ended::Waits(why) => Outcome::Waits(why),
        })
    }

    /// Tenir installed on the person's cluster, through their context, with the
    /// keeper's real credentials; then the keeper's Service, kept for the
    /// commands that reach it.
    async fn install(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let (Some(context), Some(record), Some(images), Some(tenir), Some(verify)) = (
            state.chosen.context.clone(),
            state.record.clone(),
            state.images.clone(),
            state.apps.tenir.clone(),
            state.apps.verify.clone(),
        ) else {
            anyhow::bail!(
                "the cluster's context, the record repository, the release's images and the two apps are not there yet"
            );
        };
        // The build that follows installs Agent Substrate: the Secret its
        // object-store plugin reads is there first, the named one, or the
        // one of a bucket that a charter of 0.8.0 or 0.8.1 names.
        let (storage, file) = install_storage(&state.chosen);
        if let Some(storage) = &storage
            && let Some(why) = self
                .secret_waits(
                    storage,
                    &context,
                    state.chosen.kubeconfig.as_deref(),
                    file.as_deref(),
                )
                .await?
        {
            return Ok(Outcome::Waits(why));
        }
        // After `down`, Kubernetes can still be deleting Tenir's namespace,
        // which takes nothing new until it is gone.
        if let Some(why) = super::down::leaving(
            state.chosen.kubeconfig.as_deref(),
            &context,
            &chosen.cluster,
            self.env.say,
        )
        .await?
        {
            return Ok(Outcome::Waits(why));
        }
        let question = format!(
            "Apply Tenir's bootstrap manifests to the cluster {}?",
            chosen.cluster
        );
        if let Some(why) = self.env.agree(Side::Cluster, &question, state)? {
            return Ok(Outcome::Waits(why));
        }
        let registry = Self::registry_if_any(state)?;
        if let Some(registry) = &registry
            && let Some(why) = self
                .registry_waits(
                    registry,
                    &context,
                    state.chosen.kubeconfig.as_deref(),
                    state,
                )
                .await?
        {
            return Ok(Outcome::Waits(why));
        }
        let inputs = super::install::Inputs {
            cluster: &chosen.cluster,
            context: &context,
            kubeconfig: state.chosen.kubeconfig.as_deref(),
            web: &self.env.web,
            record: &record,
            tenir: &tenir,
            verify: &verify,
            image: &images.tenir_image,
            registry,
            registry_endpoint: self.plan.chosen.registry_endpoint.as_ref(),
            say: self.env.say,
        };
        let (note, keeper) = super::install::make(&inputs).await?;
        state.keeper = Some(keeper);
        state.taken_off = None;
        Ok(Outcome::Done(Some(note)))
    }

    /// The context file beside the sign-in, from what the steps before made,
    /// without the keeper's address until the step `install` has kept one.
    fn context(&self, state: &State) -> anyhow::Result<Outcome> {
        let (Some(record), Some(verify), Some(tenir)) = (
            state.record.clone(),
            state.apps.verify.clone(),
            state.apps.tenir.clone(),
        ) else {
            anyhow::bail!("the record repository and the two apps are not made yet");
        };
        let whose = crate::cmd::login::Whose::of_onboarding(&state.cluster, &tenir.client_id);
        let sign_in = whose.load()?;
        let made = state
            .context()
            .ok_or_else(|| anyhow::anyhow!("the record and the two apps are not made yet"))?;
        let path = match crate::cmd::known::onboarded(&made)? {
            None => crate::cmd::login::context_path()?,
            Some(beside) => {
                for line in beside.lines() {
                    (self.env.tell)(&line);
                }
                self.env.store.path(&state.cluster)
            }
        };
        // Anyone else signs in with `tenir login`, whose device flow an app
        // made from a manifest has off: one box on the app's own page.
        let owner = record.repository.split('/').next().unwrap_or_default();
        let person = sign_in.map(|s| s.login).unwrap_or_default();
        let settings = if person.eq_ignore_ascii_case(owner) {
            format!("{}/settings/apps/{}", self.env.web, tenir.slug)
        } else {
            format!(
                "{}/organizations/{owner}/settings/apps/{}",
                self.env.web, tenir.slug
            )
        };
        (self.env.tell)(&format!(
            "Anyone else on the record signs in with tenir login once Enable Device Flow is ticked for {} on {settings}.",
            tenir.slug
        ));
        let keeper = match &state.keeper {
            Some(keeper) => format!("the keeper at {keeper}"),
            None => "no keeper's address yet, since Tenir is not installed".to_owned(),
        };
        Ok(Outcome::Done(Some(format!(
            "{}: the record {}, Tenir's app's Client ID, tenir-verify's ID {}, {keeper}",
            path.display(),
            record.repository,
            verify.id
        ))))
    }

    async fn sample(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let (Some(record), Some(registry), Some(verify), Some(tenir)) = (
            state.record.clone(),
            state.chosen.registry.clone(),
            state.apps.verify.clone(),
            state.apps.tenir.clone(),
        ) else {
            anyhow::bail!("the record repository, the registry and the two apps are not there yet");
        };
        let Some(context) = state.chosen.context.clone() else {
            anyhow::bail!("preflight has not read the cluster {} yet", chosen.cluster);
        };
        let kubeconfig = state.chosen.kubeconfig.clone();
        let named = Self::registry(state)?;
        // Tenir's image as the step images pinned it, or else as its
        // release publishes it, for a state that went on without that step.
        let tenir_image = match &state.images {
            Some(images) => images.tenir_image.clone(),
            None => tenir_packs::mirror::tenir_image(
                &crate::cmd::packs()?,
                &self.plan.chosen.image_repository,
            )
            .ok_or_else(|| anyhow::anyhow!("this build's packs name no image of Tenir's own"))?,
        };
        let inputs = super::sample::Inputs {
            api: &self.env.api,
            record: &record.repository,
            team: &chosen.team,
            registry: &registry,
            context: &context,
            kubeconfig: kubeconfig.as_deref(),
            tenir_image: &tenir_image,
            push_secret: named.push_secret.as_str(),
            pull_secret: named.pull_secret.as_ref().map(tenir_record::Name::as_str),
            endpoints: &self.env.sample_endpoints,
            verify_app: verify.id,
            whose: crate::cmd::login::Whose::of_onboarding(&state.cluster, &tenir.client_id),
            say: self.env.say,
        };
        Ok(Outcome::Done(Some(super::sample::make(&inputs).await?)))
    }

    /// What the steps from the build to "kept" read the record with: the
    /// person's own sign-in, the gate's app, and Tenir's bot.
    async fn to_kept(&self, state: &State) -> anyhow::Result<super::approve::Ctx<'a>> {
        let chosen = &self.plan.chosen;
        super::approve::Ctx::of(
            state,
            &self.env.api,
            &chosen.cluster,
            &chosen.team,
            Some(self.env.say),
        )
        .await
    }

    /// The person's cluster, read through their context with preflight,
    /// and the registry it pulls from: kept among the choices once
    /// preflight finds every requirement met. When the settings for
    /// snapshots name a Secret that is not in ate-system yet, it says how to
    /// make it and waits until it is there. It leaves nothing on the
    /// cluster, so it asks nothing.
    async fn preflight(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let Some(context) = chosen.context.clone() else {
            return Ok(Outcome::Waits(
                "no context of your kubeconfig is named, and none is current: name the cluster Tenir is installed on with --context, and its kubeconfig with --kubeconfig".to_owned(),
            ));
        };
        if chosen.registry.is_none() && chosen.purpose == Purpose::Tasks {
            return Ok(Outcome::Waits(
                "no registry is named: Tenir creates none, so name the one the cluster pulls from with --registry, such as --registry ghcr.io/acme/agents".to_owned(),
            ));
        };
        let registry = chosen.registry.as_deref();
        let named = registry.map(|wraps| chosen.registry_names.registry(wraps));
        let named = named.transpose()?;
        let storage = chosen
            .snapshot_storage
            .clone()
            .map(SnapshotStorage::Settings);
        let mut waits = Vec::new();
        if let Some(storage) = &storage
            && let Some(why) = self
                .secret_waits(storage, &context, chosen.kubeconfig.as_deref(), None)
                .await?
        {
            waits.push(why);
        }
        if let Some(named) = &named
            && let Some(why) = self
                .registry_waits(named, &context, chosen.kubeconfig.as_deref(), state)
                .await?
        {
            waits.push(why);
        }
        if !waits.is_empty() {
            // What was given is kept, so that the run again that the wait
            // asks for, with no flags, takes the same cluster and settings.
            keep_given(state, chosen, &context);
            self.env.store.save(state)?;
            return Ok(Outcome::Waits(waits.join("\n\n")));
        }
        (self.env.say)(&format!(
            "Reading the cluster {} through the context {context} with tenir preflight.",
            chosen.cluster
        ));
        let ask = named.as_ref().map(|named| {
            crate::cmd::preflight::RegistryAsk::of(tenir_record::charter::RegistryUse::Named(named))
        });
        if chosen.purpose == Purpose::Models {
            return self
                .preflight_for_models(state, &context, ask.as_ref())
                .await;
        }
        let judged = super::cluster::read_preflight(
            chosen.kubeconfig.as_deref(),
            &context,
            ask.as_ref(),
            storage.as_ref(),
            chosen.database_volume.as_ref(),
            false,
        )
        .await
        .map(|(judged, _)| judged)
        .map_err(|why| anyhow::anyhow!("tenir preflight could not read {context}: {why}"))?;
        keep_given(state, chosen, &context);
        if judged.not_met > 0 {
            // Meeting a requirement is the person's fix, as making a Secret
            // is: the run waits for it, and a run again reads the cluster
            // again.
            self.env.store.save(state)?;
            return Ok(Outcome::Waits(not_met(
                judged.not_met,
                &judged.not_met_reasons,
                &chosen.cluster,
                &context,
                chosen.kubeconfig.as_deref(),
                Purpose::Tasks,
            )));
        }
        // Before anything is made, and while the flag still chooses it: the
        // record's charter keeps the size from the next step on.
        if !judged.database_runs && !state.is_done(StepId::Record) {
            let volume = chosen.database_volume.as_ref();
            let size = crate::cmd::preflight::database_volume_size(volume)?;
            (self.env.tell)(&format!(
                "Agent Substrate's database will ask for a volume of {size}, and Tenir cannot know whether the quota on the cluster's disks allows it.{}",
                if volume.is_some_and(|v| v.size.is_some()) {
                    ""
                } else {
                    " To ask for less, stop here and run tenir onboard again with --database-volume-size."
                }
            ));
        }
        Ok(Outcome::Done(Some(format!(
            "tenir preflight on {context}: {}",
            judged.line()
        ))))
    }

    /// The same for a cluster for models: its GPUs come from its nodes, and
    /// only what they do not say is asked. The charter that the next step
    /// writes is what the cluster is judged by.
    async fn preflight_for_models(
        &self,
        state: &mut State,
        context: &str,
        ask: Option<&crate::cmd::preflight::RegistryAsk>,
    ) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let kubeconfig = chosen.kubeconfig.as_deref();
        let kubectl = for_models::kubectl(kubeconfig, context);
        let unread =
            |why: String| anyhow::anyhow!("tenir preflight could not read {context}: {why}");
        let observed = super::cluster::read_for_models(kubeconfig, context, ask)
            .await
            .map_err(unread)?;
        let mut given = chosen.given.clone();
        let written = state.written();
        let said = super::cluster::said(written.is_some());
        let mut settled = match written {
            Some(models) => for_models::kept(&observed.collection, models),
            None => for_models::settle(&observed.collection, &given),
        }
        .map_err(unread)?;
        if self.env.asks {
            for_models::ask(&settled, &mut given, &kubectl, &mut ask_text)?;
            if given != chosen.given {
                settled = for_models::settle(&observed.collection, &given).map_err(unread)?;
            }
        }
        keep_given(state, chosen, context);
        state.chosen.gpus = given;
        self.env.store.save(state)?;
        let waits = settled.waits(&self.env.again, &kubectl);
        if let Some(wait) = waits {
            return Ok(match wait.run {
                Some(run) => Outcome::WaitsToRun(wait.why, run),
                None => Outcome::Waits(wait.why),
            });
        }
        let Settled::Ready(mut models) = settled else {
            anyhow::bail!("the GPUs of {context} are not settled");
        };
        let judged = super::cluster::judge_for_models(
            observed,
            &models,
            said,
            (&chosen.cluster, &chosen.team),
            kubeconfig,
            context,
        )
        .map_err(unread)?;
        if judged.not_met > 0 {
            return Ok(Outcome::Waits(not_met(
                judged.not_met,
                &judged.not_met_reasons,
                &chosen.cluster,
                context,
                kubeconfig,
                Purpose::Models,
            )));
        }
        for line in models.told(&chosen.team) {
            (self.env.tell)(&line);
        }
        models.not_checked = judged
            .not_checked_reasons
            .iter()
            .map(|why| super::shown::shown(why))
            .collect();
        state.chosen.models = Some(models);
        Ok(Outcome::Done(Some(format!(
            "tenir preflight on {context}: {}",
            judged.line()
        ))))
    }

    /// Why the run waits for the Secrets that `registry` names, when one is
    /// not in Tenir's namespace yet, with the commands that make each, from
    /// the files a state of 0.8.0 or 0.8.1 kept where it kept them. `None`
    /// when they are there, or when whether they are could not be read:
    /// preflight then says why.
    async fn registry_waits(
        &self,
        registry: &tenir_record::charter::Registry,
        context: &str,
        kubeconfig: Option<&std::path::Path>,
        state: &State,
    ) -> anyhow::Result<Option<String>> {
        use tenir_record::charter::RegistryUse;
        let reader = super::cluster::reader(kubeconfig, context)
            .await
            .map_err(|e| anyhow::anyhow!("reading {context}: {e}"))?;
        let names = RegistryUse::Named(registry).named_secrets();
        let missing = crate::cmd::registry_secrets::missing(&reader, &names).await;
        if missing.is_empty() {
            return Ok(None);
        }
        let kept = &state.chosen.registry_auth;
        let file = |name: &str| {
            if name == registry.push_secret.as_str() {
                kept.push.as_deref()
            } else if Some(name)
                == registry
                    .read_secret
                    .as_ref()
                    .map(tenir_record::Name::as_str)
            {
                kept.read.as_deref()
            } else {
                kept.read.as_deref().or(kept.push.as_deref())
            }
        };
        let secrets: Vec<(&str, Option<&std::path::Path>)> = missing
            .iter()
            .map(|name| (name.as_str(), file(name)))
            .collect();
        let kubeconfig = kubeconfig.map(|p| p.display().to_string());
        Ok(Some(format!(
            "{} for the registry {} {} not in {} yet. Tenir writes no registry credential: make {} there, of type kubernetes.io/dockerconfigjson, from a Docker configuration whose auths hold the credentials you choose to give, then run tenir onboard again:\n{}",
            match &missing[..] {
                [one] => format!("The Secret {one}"),
                _ => format!("The Secrets {}", missing.join(", ")),
            },
            registry.wraps,
            if missing.len() == 1 { "is" } else { "are" },
            crate::cmd::registry_secrets::namespace(),
            if missing.len() == 1 { "it" } else { "them" },
            crate::cmd::registry_secrets::secret_commands(
                &secrets,
                Some(context),
                kubeconfig.as_deref()
            )
        )))
    }

    /// Why the run waits for the Secret that `storage` has the object-store
    /// plugin read, when it is not in Agent Substrate's namespace yet, with
    /// the commands that make it, from `file` when the keys' file is known.
    /// `None` when it is there, or when whether it is could not be read:
    /// preflight then says why.
    async fn secret_waits(
        &self,
        storage: &SnapshotStorage,
        context: &str,
        kubeconfig: Option<&std::path::Path>,
        file: Option<&std::path::Path>,
    ) -> anyhow::Result<Option<String>> {
        let Some(secret) = storage.secret() else {
            return Ok(None);
        };
        let reader = super::cluster::reader(kubeconfig, context)
            .await
            .map_err(|e| anyhow::anyhow!("reading {context}: {e}"))?;
        if !matches!(
            snapshot_storage::secret_there(&reader, secret).await,
            Ok(false)
        ) {
            return Ok(None);
        }
        let kubeconfig = kubeconfig.map(|p| p.display().to_string());
        let whose = match storage {
            SnapshotStorage::Settings(_) => "that the settings for snapshots name",
            SnapshotStorage::Bucket(_) => {
                "of the bucket that the record's charter names in the form of 0.8.0 and 0.8.1"
            }
        };
        Ok(Some(format!(
            "the Secret {secret} {whose} is not in {} yet. Make it there with the keys of your store, from a file of plain NAME=value lines, with no quotes and no export, which kubectl would keep or refuse, then run tenir onboard again:\n{}",
            snapshot_storage::namespace(),
            snapshot_storage::secret_commands(secret, Some(context), kubeconfig.as_deref(), file)
        )))
    }
}

/// Where snapshots go, as the step install checks it before the build: the
/// settings chosen, or the bucket that a state of 0.8.0 or 0.8.1 kept and
/// the record's charter names, with its keys' file, for the commands.
fn install_storage(
    chosen: &super::state::Choices,
) -> (Option<SnapshotStorage>, Option<std::path::PathBuf>) {
    match (&chosen.snapshot_storage, &chosen.snapshot) {
        (Some(settings), _) => (Some(SnapshotStorage::Settings(settings.clone())), None),
        (None, Some(old)) => (
            old.charter_form().map(SnapshotStorage::Bucket),
            Some(old.keys.clone()),
        ),
        (None, None) => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::OpenOptionsExt as _;

    use super::*;
    use crate::cmd::onboard::finding::Finding;
    use crate::cmd::onboard::plan::{self, By, Chosen};
    use crate::cmd::onboard::state::{self, App};

    fn chosen() -> Chosen {
        Chosen {
            owner: Some("alice".into()),
            repository: plan::DEFAULT_REPOSITORY.into(),
            cluster: plan::DEFAULT_CLUSTER.into(),
            again: "tenir onboard".into(),
            purpose: Purpose::Tasks,
            given: Default::default(),
            team: plan::DEFAULT_TEAM.into(),
            context: None,
            kubeconfig: None,
            registry: None,
            registry_names: Default::default(),
            snapshot_storage: None,
            image_credential_provider: None,
            database_volume: None,
            image_repository: tenir_packs::mirror::TENIR_REPOSITORY.into(),
            registry_endpoint: None,
        }
    }

    fn findings() -> Vec<Finding> {
        plan::tests::only_gh()
    }

    fn nothing(_: &str) {}

    /// The run's environment in a test: no `--yes`, no prompt.
    fn quiet(store: &Store) -> Env<'_> {
        Env {
            yes: false,
            approve: Vec::new(),
            again: "tenir onboard".to_owned(),
            interactive: false,
            asks: false,
            store,
            api: "http://127.0.0.1:9".to_owned(),
            web: "http://127.0.0.1:9".to_owned(),
            sample_endpoints: Vec::new(),
            tell: &nothing,
            say: &nothing,
        }
    }

    fn plan_for(state: &State) -> Plan {
        plan::build(&findings(), &chosen(), Some(state))
    }

    /// Stand-ins of the later steps: each records that it ran, and the run
    /// dies when it reaches `die_at`, before that step ends.
    struct Recording {
        ran: Vec<StepId>,
        die_at: Option<StepId>,
    }

    impl Steps for Recording {
        async fn run(&mut self, step: &Step, _state: &mut State) -> anyhow::Result<Outcome> {
            if Some(step.id) == self.die_at {
                anyhow::bail!("killed during {}", step.id);
            }
            self.ran.push(step.id);
            Ok(Outcome::Done(None))
        }
    }

    #[tokio::test]
    async fn a_run_killed_after_any_step_goes_on_from_there() {
        let all: Vec<StepId> = plan_for(&State::new("tenir"))
            .steps
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(all.len(), 18);
        for (k, killed_at) in all.iter().enumerate() {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let store = Store::at(dir.path());
            // The first run dies in step k: steps 0..k are done and saved.
            let mut state = State::new("tenir");
            let mut first = Recording {
                ran: Vec::new(),
                die_at: Some(*killed_at),
            };
            let plan = plan_for(&state);
            let died = run(&plan, &store, &mut state, &mut first, &mut |_| {})
                .await
                .expect("run");
            // The run says which step failed, and why.
            let End::Failed { step, why } = died else {
                panic!("the first run fails at {killed_at}: {died:?}")
            };
            assert_eq!(step.id, *killed_at);
            assert_eq!(why, format!("killed during {killed_at}"));
            assert_eq!(first.ran, all[..k]);
            // A new process: the state from the file alone, and a new plan.
            let mut state = store
                .load("tenir")
                .expect("load")
                .unwrap_or_else(|| State::new("tenir"));
            let plan = plan_for(&state);
            assert_eq!(
                plan.next().map(|s| s.id),
                Some(*killed_at),
                "the plan goes on from {killed_at}"
            );
            let mut second = Recording {
                ran: Vec::new(),
                die_at: None,
            };
            let end = run(&plan, &store, &mut state, &mut second, &mut |_| {})
                .await
                .expect("run");
            assert_eq!(end, End::Kept);
            assert_eq!(second.ran, all[k..], "nothing done is done again");
            let state = store.load("tenir").expect("load").expect("state");
            assert!(all.iter().all(|id| state.is_done(*id)));
            assert!(plan_for(&state).steps.is_empty());
        }
    }

    /// A release before this one tried the gate before the images. A state
    /// it saved after the gate goes on with the images, and one it saved
    /// when the gate stopped copies the images before the gate is tried
    /// again.
    #[tokio::test]
    async fn a_state_saved_in_the_order_before_goes_on() {
        let before_images: Vec<StepId> = StepId::ALL
            .into_iter()
            .take_while(|id| *id != StepId::Images)
            .collect();
        for gate_done in [true, false] {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let store = Store::at(dir.path());
            let mut state = State::new("tenir");
            for id in &before_images {
                state.mark_done(*id, None);
            }
            if gate_done {
                state.mark_done(StepId::Gate, None);
            }
            store.save(&state).expect("save");
            let mut state = store.load("tenir").expect("load").expect("state");
            let plan = plan_for(&state);
            let mut going_on = Recording {
                ran: Vec::new(),
                die_at: None,
            };
            let end = run(&plan, &store, &mut state, &mut going_on, &mut |_| {})
                .await
                .expect("run");
            assert_eq!(end, End::Kept);
            let mut after = vec![StepId::Images];
            if !gate_done {
                after.push(StepId::Gate);
            }
            after.extend([
                StepId::Install,
                StepId::Context,
                StepId::Sample,
                StepId::Build,
                StepId::Placement,
                StepId::Kept,
            ]);
            assert_eq!(going_on.ran, after, "the gate done: {gate_done}");
        }
    }

    /// Stand-ins of the later steps that make what they will make: the apps'
    /// keys, client secrets and webhook secrets in files beside the state,
    /// and the person's sign-in beside `login.json`.
    struct Making<'a> {
        store: &'a Store,
        secrets: Vec<String>,
    }

    const KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA2a2rwplBQLzHPZe5RJr9vAAiHYpjkCCIKgbI8kPbbL6jb4Kl\nXAJ5Wxmm2zt6j8mKVvDGCdgS1dJ1Zrm8W2tIgV0nTKyCw+vVcKhj3ZXDX+TlO1ZX\n-----END RSA PRIVATE KEY-----\n";

    impl Making<'_> {
        fn secret_file(&self, name: &str, text: &str) -> std::path::PathBuf {
            use std::io::Write as _;
            let dir = self.store.keys("tenir");
            std::fs::create_dir_all(&dir).expect("keys' folder");
            let path = dir.join(name);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .expect("secret file");
            file.write_all(text.as_bytes()).expect("write");
            path
        }

        fn app(&mut self, slug: &str, id: u64) -> App {
            let client_secret = format!("{:040x}", id * 7_919_731);
            let webhook_secret = format!("whsec{:032x}", id * 104_729);
            self.secrets
                .extend([client_secret.clone(), webhook_secret.clone()]);
            App {
                id,
                slug: slug.to_owned(),
                client_id: format!("Iv23li{id:014}"),
                installation_id: None,
                key_file: self.secret_file(&format!("{slug}.pem"), KEY),
                client_secret_file: Some(
                    self.secret_file(&format!("{slug}.client-secret"), &client_secret),
                ),
                webhook_secret_file: Some(
                    self.secret_file(&format!("{slug}.webhook-secret"), &webhook_secret),
                ),
            }
        }
    }

    impl Steps for Making<'_> {
        async fn run(&mut self, step: &Step, state: &mut State) -> anyhow::Result<Outcome> {
            match step.id {
                StepId::VerifyApp => {
                    state.apps.verify = Some(self.app("tenir-verify-alice", 5_957_373))
                }
                StepId::TenirApp => state.apps.tenir = Some(self.app("tenir-alice", 5_957_378)),
                StepId::VerifyInstall => {
                    if let Some(app) = &mut state.apps.verify {
                        app.installation_id = Some(186_604_145);
                    }
                }
                StepId::TenirInstall => {
                    if let Some(app) = &mut state.apps.tenir {
                        app.installation_id = Some(186_604_298);
                    }
                    // The sign-in goes beside the state, as `tenir login` keeps it.
                    let token = "ghu_16C7e42F292c6912E7710c838347Ae178B4a".to_owned();
                    let refresh = "ghr_1B4a2e77838347a7E420ce178F2E7c6912E169246c34E1ccbF66C46812d16D5B1A9Dc86A1498".to_owned();
                    self.secrets.extend([token.clone(), refresh.clone()]);
                    let login = format!(
                        "{{\"login\":\"alice\",\"token\":\"{token}\",\"refreshToken\":\"{refresh}\"}}"
                    );
                    let parent = self.store.keys("tenir");
                    let parent = parent.parent().expect("parent").parent().expect("parent");
                    std::fs::write(parent.join("login.json"), login).expect("login");
                }
                StepId::Gate => {
                    state.gate = Some(super::super::gate::Made {
                        ruleset: Some(77),
                        checked_with: Some(3),
                        image_repository: None,
                    });
                }
                _ => {}
            }
            // The choices are this release's own; every other step is stood in.
            if step.by != By::Choose {
                return Ok(Outcome::Done(Some(format!("{} stood in", step.id))));
            }
            let env = quiet(self.store);
            Release {
                plan: &plan_for(state),
                env: &env,
                listener: None,
                named: Default::default(),
            }
            .run(step, state)
            .await
        }
    }

    #[tokio::test]
    async fn no_key_token_or_client_secret_in_the_state_after_a_full_run() {
        let home = tempfile::TempDir::new().expect("temp dir");
        let store = Store::at(home.path().join("onboard"));
        let mut state = State::new("tenir");
        let plan = plan_for(&state);
        let mut making = Making {
            store: &store,
            secrets: vec![KEY.lines().nth(1).expect("key line").to_owned()],
        };
        let end = run(&plan, &store, &mut state, &mut making, &mut |_| {})
            .await
            .expect("run");
        assert_eq!(end, End::Kept);
        let text = std::fs::read_to_string(store.path("tenir")).expect("state");
        assert_eq!(making.secrets.len(), 7);
        for secret in &making.secrets {
            assert!(
                !text.contains(secret.as_str()),
                "the state holds a secret: {text}"
            );
        }
        assert!(!text.contains("BEGIN"), "{text}");
        assert!(tenir_secrets::filter(&text).findings.is_empty(), "{text}");
        let state = store.load("tenir").expect("load").expect("state");
        assert_eq!(state.chosen.owner.as_deref(), Some("alice"));
        for app in [
            state.apps.verify.expect("verify"),
            state.apps.tenir.expect("tenir"),
        ] {
            assert!(app.kept());
            assert_eq!(state::mode(&app.key_file), 0o600);
            assert!(app.installation_id.is_some());
        }
        assert_eq!(state::mode(&store.path("tenir")), 0o600);
    }

    #[tokio::test]
    async fn this_release_records_the_choices_then_waits_for_a_context() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = Store::at(dir.path());
        let mut state = State::new("tenir");
        let plan = plan_for(&state);
        let mut done = Vec::new();
        let env = quiet(&store);
        let end = run(
            &plan,
            &store,
            &mut state,
            &mut Release {
                plan: &plan,
                env: &env,
                listener: None,
                named: Default::default(),
            },
            &mut |s| done.push(s.id),
        )
        .await
        .expect("run");
        assert_eq!(
            done,
            [
                StepId::Owner,
                StepId::Repository,
                StepId::Cluster,
                StepId::Team
            ]
        );
        let End::Waits { step, why, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(step.id, StepId::Preflight);
        assert!(why.contains("--context"), "{why}");
        let state = store.load("tenir").expect("load").expect("state");
        assert_eq!(state.chosen.repository.as_deref(), Some("tenir-record"));
        assert_eq!(state.chosen.team.as_deref(), Some("growth"));
        assert!(state.agreed.cluster.is_none(), "nothing was agreed");
        assert!(state.chosen.context.is_none(), "no context was read");
    }

    #[test]
    fn a_requirement_not_met_names_each_and_the_command_that_says_more() {
        let reasons = [
            "agent-substrate/certificate-apis: certificates.k8s.io does not serve clustertrustbundles.".to_owned(),
            "worker-pool/memory: no node offers 8Gi.".to_owned(),
        ];
        assert_eq!(
            not_met(2, &reasons, "lab", "gke-lab", None, Purpose::Tasks),
            "tenir preflight finds 2 requirement(s) of the cluster lab not met, through the context gke-lab: agent-substrate/certificate-apis: certificates.k8s.io does not serve clustertrustbundles; worker-pool/memory: no node offers 8Gi; tenir preflight --context gke-lab says what each needs"
        );
        let kubeconfig = std::path::Path::new("/home/alice/.kube/lab");
        assert!(
            not_met(2, &reasons, "lab", "gke-lab", Some(kubeconfig), Purpose::Tasks).ends_with(
                "tenir preflight --context gke-lab --kubeconfig /home/alice/.kube/lab says what each needs"
            )
        );
    }

    #[test]
    fn the_step_install_checks_the_secret_of_the_bucket_a_state_of_0_8_0_kept() {
        let mut chosen = state::Choices {
            snapshot: Some(state::LegacyBucket {
                endpoint: "https://objects.example.com".into(),
                bucket: "acme-snapshots".into(),
                region: "us-east-1".into(),
                keys: "/home/alice/snapshot-keys.env".into(),
            }),
            ..state::Choices::default()
        };
        let (storage, file) = install_storage(&chosen);
        let storage = storage.expect("the bucket");
        assert_eq!(storage.secret(), Some("ate-snapshot-store-keys"));
        assert_eq!(storage.location().as_deref(), Some("s3://acme-snapshots/"));
        assert_eq!(
            file.as_deref(),
            Some(std::path::Path::new("/home/alice/snapshot-keys.env"))
        );
        // The settings, once given, take its place.
        chosen.snapshot_storage = Some(tenir_record::charter::SnapshotSettings {
            settings: [(
                "storage.snapshotLocation".to_owned(),
                "gs://acme/".to_owned(),
            )]
            .into(),
            plugin: Default::default(),
            secret: None,
        });
        let (storage, file) = install_storage(&chosen);
        assert_eq!(
            storage.and_then(|s| s.location()).as_deref(),
            Some("gs://acme/")
        );
        assert_eq!(file, None);
        assert_eq!(install_storage(&state::Choices::default()).0, None);
    }
}
