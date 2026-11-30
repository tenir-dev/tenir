// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The run: the plan's steps in order, from where the state says it
//! stopped. Each step that ends is recorded in the state at once, so a run
//! killed after any step goes on from there. A step that waits on the
//! person, or that this release cannot run, stops the run and says why.

use super::plan::{Plan, Step, StepId};
use super::state::{State, Store};

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Done; the line, when there is one, goes into the state.
    Done(Option<String>),
    /// It waits on the person, for this reason.
    Waits(String),
}

/// What runs each step. Each slice of onboarding adds its steps here.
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
            });
        }
        // The plan says which steps this release can run.
        if !step.built {
            return Ok(End::NotBuilt(Box::new(step.clone())));
        }
        match steps.run(step, state).await? {
            Outcome::Done(note) => {
                state.mark_done(step.id, note);
                store.save(state)?;
                done(step);
            }
            Outcome::Waits(why) => {
                return Ok(End::Waits {
                    step: Box::new(step.clone()),
                    why,
                });
            }
        }
    }
    Ok(match until {
        Some(step) if state.is_done(step) => End::Until(step),
        _ => End::Kept,
    })
}

/// Which change the person agrees to, once, before onboarding makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The kind cluster, its registry, and what is applied to it.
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
    /// Whether a question can be asked at a prompt.
    pub interactive: bool,
    pub store: &'a Store,
    /// Where kind's releases are fetched from.
    pub releases: String,
    /// A registry port the person chose, for the registry onboarding starts.
    pub registry_port: Option<u16>,
    /// GitHub's API, and its pages.
    pub api: String,
    pub web: String,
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
                "it asks first: {question} Run tenir onboard --yes once you agree"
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
                "{about} It asks first: {question} Run tenir onboard --approve {what} once you agree, or approve it on GitHub yourself"
            ),
            None => format!(
                "{about} It is asked at a prompt alone: {question} Run tenir onboard in a terminal, or approve it on GitHub yourself"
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

/// The steps this release runs: the choices, the kind cluster, the record,
/// the two apps, the gate's runner and the gate, and from the sample task to
/// "kept". Every other step says that it is not built yet.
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
                    return Ok(Outcome::Waits(
                        "GitHub could not be read, so there is no owner to choose: run tenir onboard discover"
                            .to_owned(),
                    ));
                }
            },
            StepId::Repository => state.chosen.repository = Some(chosen.repository.clone()),
            StepId::Team => state.chosen.team = Some(chosen.team.clone()),
            StepId::Docker => state.chosen.docker.clone_from(&chosen.docker),
            // The state is the cluster's, by its name.
            StepId::Cluster => {}
            StepId::KindCluster => return self.kind_cluster(state).await,
            StepId::Record => return self.record(state).await,
            StepId::RulesetCheck => return self.ruleset_check(state).await,
            StepId::VerifyApp | StepId::VerifyInstall | StepId::TenirApp | StepId::TenirInstall => {
                return self.click(step.id, state).await;
            }
            StepId::Runner => return self.runner(state).await,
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

impl Release<'_> {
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
                keep_sign_in: Box::new(crate::cmd::login::save),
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
            return Ok(Outcome::Waits(
                "GitHub could not be read, so there is no owner: run tenir onboard discover"
                    .to_owned(),
            ));
        };
        let Some(cluster_made) = state.kind.clone() else {
            anyhow::bail!("the kind cluster of {} is not made yet", chosen.cluster);
        };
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
        let inputs = super::record::Inputs {
            owner: &owner,
            repository: &chosen.repository,
            cluster: &chosen.cluster,
            team: &chosen.team,
            cluster_made: &cluster_made,
            keep: &keep,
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
        Ok(Outcome::Waits(format!(
            "{}'s plan has no rulesets on a private repository, so the gate cannot be required on {}: move it to GitHub Pro or Team, then run tenir onboard again",
            made.repository.split('/').next().unwrap_or_default(),
            made.repository
        )))
    }

    async fn runner(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let (Some(record), Some(cluster_made)) = (state.record.clone(), state.kind.clone()) else {
            anyhow::bail!("the kind cluster and the record repository are not made yet");
        };
        let github = super::gh::GitHub::from_gh(&self.env.api).await?;
        let work = self.env.store.runner(&chosen.cluster);
        let inputs = super::runner::Inputs {
            cluster: &chosen.cluster,
            record: &record,
            network: &cluster_made.network,
            docker_context: chosen.docker.as_deref(),
            work: &work,
            web: &self.env.web,
            say: self.env.say,
        };
        match super::runner::make(&github, &inputs, &mut state.runner).await {
            Ok(note) => Ok(Outcome::Done(Some(note))),
            Err(e) => {
                // What was started stays known, for a run again and for down.
                self.env.store.save(state)?;
                Err(e)
            }
        }
    }

    async fn gate(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let (Some(record), Some(verify)) = (state.record.clone(), state.apps.verify.clone()) else {
            anyhow::bail!("the record repository and the app tenir-verify are not made yet");
        };
        let github = super::gh::GitHub::from_gh(&self.env.api).await?;
        let image_repository = &self.plan.chosen.image_repository;
        state.chosen.image_repository = Some(image_repository.clone());
        let inputs = super::gate::Inputs {
            record: &record,
            verify: &verify,
            image_repository,
            say: self.env.say,
        };
        match super::gate::make(&github, &inputs, &mut state.gate).await {
            Ok(note) => Ok(Outcome::Done(Some(note))),
            Err(e) => {
                self.env.store.save(state)?;
                Err(e)
            }
        }
    }

    /// The release's images, copied into the cluster's registry, and Tenir's
    /// own kept, pinned by digest, for the step `install`.
    async fn images(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let Some(cluster) = state.kind.clone() else {
            anyhow::bail!("the kind cluster is not made yet");
        };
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
        let inputs = super::images::Inputs {
            registry: &cluster.registry_path,
            repository,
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

    /// Tenir installed on the kind cluster, in the person's name, with the
    /// keeper's real credentials; then the keeper's Service, kept for the
    /// commands that reach it.
    async fn install(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let (Some(cluster), Some(record), Some(images), Some(tenir), Some(verify)) = (
            state.kind.clone(),
            state.record.clone(),
            state.images.clone(),
            state.apps.tenir.clone(),
            state.apps.verify.clone(),
        ) else {
            anyhow::bail!(
                "the kind cluster, the record repository, the release's images and the two apps are not made yet"
            );
        };
        let question = format!(
            "Apply Tenir's bootstrap manifests to the cluster {}?",
            chosen.cluster
        );
        if let Some(why) = self.env.agree(Side::Cluster, &question, state)? {
            return Ok(Outcome::Waits(why));
        }
        let inputs = super::install::Inputs {
            cluster: &chosen.cluster,
            context: &cluster.context,
            web: &self.env.web,
            record: &record,
            tenir: &tenir,
            verify: &verify,
            image: &images.tenir_image,
            registry_port: cluster.registry.as_ref().map(|r| r.port),
            say: self.env.say,
        };
        let (note, keeper) = super::install::make(&inputs).await?;
        state.keeper = Some(keeper);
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
        let path = crate::cmd::login::save_context(&crate::cmd::login::Context {
            record: Some(record.repository.clone()),
            client_id: Some(tenir.client_id.clone()),
            client_secret_file: tenir.client_secret_file.clone(),
            verify_app: Some(verify.id),
            keeper: state.keeper.clone(),
        })?;
        // Anyone else signs in with `tenir login`, whose device flow an app
        // made from a manifest has off: one box on the app's own page.
        let owner = record.repository.split('/').next().unwrap_or_default();
        let person = crate::cmd::login::load()?
            .map(|s| s.login)
            .unwrap_or_default();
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
        let (Some(record), Some(made), Some(verify)) = (
            state.record.clone(),
            state.kind.clone(),
            state.apps.verify.clone(),
        ) else {
            anyhow::bail!(
                "the record repository, the kind cluster and the app tenir-verify are not made yet"
            );
        };
        let folder = self
            .env
            .store
            .keys(&chosen.cluster)
            .join(super::sample::NAME);
        let inputs = super::sample::Inputs {
            api: &self.env.api,
            record: &record.repository,
            team: &chosen.team,
            registry: &made.registry_path,
            docker_context: chosen.docker.as_deref(),
            folder: &folder,
            verify_app: verify.id,
            say: self.env.say,
        };
        Ok(Outcome::Done(Some(super::sample::make(&inputs).await?)))
    }

    /// What the steps from the build to "kept" read the record with: the
    /// person's own sign-in, the gate's app, and Tenir's bot.
    async fn to_kept(&self, state: &State) -> anyhow::Result<super::approve::Ctx> {
        let chosen = &self.plan.chosen;
        let (Some(record), Some(verify), Some(tenir)) = (
            state.record.clone(),
            state.apps.verify.clone(),
            state.apps.tenir.clone(),
        ) else {
            anyhow::bail!("the record repository and the two apps are not made yet");
        };
        let sign_in = crate::cmd::login::identity().await?;
        Ok(super::approve::Ctx {
            record: super::pulls::Record {
                github: super::gh::GitHub::new(&self.env.api, &sign_in.token)?,
                repository: record.repository,
                login: sign_in.login,
                verify_app: verify.id,
                cluster: chosen.cluster.clone(),
            },
            bot: format!("{}[bot]", tenir.slug),
            team: chosen.team.clone(),
            since: state.done.get(StepId::KindCluster.name()).map(|d| d.at),
        })
    }

    async fn kind_cluster(&self, state: &mut State) -> anyhow::Result<Outcome> {
        let chosen = &self.plan.chosen;
        let tools = self.env.store.tools();
        let fetching = match super::kind::present(&tools).await {
            Ok(_) => String::new(),
            Err(_) => format!(
                ", after fetching kind {} from GitHub and checking it by its sum",
                super::kind::VERSION
            ),
        };
        let question = format!(
            "Create the kind cluster {} and its registry in Docker{fetching}?",
            chosen.cluster
        );
        if let Some(why) = self.env.agree(Side::Cluster, &question, state)? {
            return Ok(Outcome::Waits(why));
        }
        let inputs = super::kind::Inputs {
            cluster: &chosen.cluster,
            docker_context: chosen.docker.as_deref(),
            registry: chosen.registry.as_deref(),
            registry_port: self.env.registry_port,
            tools: &tools,
            releases: &self.env.releases,
            say: self.env.say,
        };
        let made = super::kind::make(&inputs, &mut state.kind).await;
        // The cluster's registry is kept among the choices from the moment
        // it is there, the one the person named and the port of the one
        // onboarding started, so that a run after down makes the cluster
        // with the same registry, which the record names.
        if let Some(made) = &state.kind {
            state.chosen.registry.clone_from(&chosen.registry);
            if let Some(registry) = made.registry.as_ref().filter(|r| r.started) {
                state.chosen.registry_port = Some(registry.port);
            }
        }
        let judged = match made {
            Ok(judged) => judged,
            Err(e) => {
                // What was made stays known, for a run again and for down.
                self.env.store.save(state)?;
                return Err(e);
            }
        };
        if judged.not_met > 0 {
            // Kept, so that a run again finds the cluster it made.
            self.env.store.save(state)?;
            anyhow::bail!(
                "the cluster {} is made, and tenir preflight finds {} requirement(s) not met: {}",
                chosen.cluster,
                judged.not_met,
                judged.not_met_reasons.join("; ")
            );
        }
        Ok(Outcome::Done(Some(format!(
            "tenir preflight: {} met, 0 not met, {} unknown",
            judged.met, judged.unknown
        ))))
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
            team: plan::DEFAULT_TEAM.into(),
            docker: None,
            registry: None,
            image_repository: tenir_packs::mirror::TENIR_REPOSITORY.into(),
        }
    }

    fn findings() -> Vec<Finding> {
        plan::tests::only_docker_and_gh()
    }

    fn nothing(_: &str) {}

    /// The run's environment in a test: no `--yes`, no prompt.
    fn quiet(store: &Store) -> Env<'_> {
        Env {
            yes: false,
            approve: Vec::new(),
            interactive: false,
            store,
            releases: String::new(),
            registry_port: None,
            api: "http://127.0.0.1:9".to_owned(),
            web: "http://127.0.0.1:9".to_owned(),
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
        assert_eq!(all.len(), 19);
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
            let died = run(&plan, &store, &mut state, &mut first, &mut |_| {}).await;
            assert!(died.is_err(), "the first run dies at {killed_at}");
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
                StepId::Runner => {
                    // The registration token goes through a file of the person's.
                    let token = "AABF3JGZDX3P5PMEXLND6TS6FCWO6".to_owned();
                    self.secrets.push(token.clone());
                    let work = self.store.runner("tenir");
                    std::fs::create_dir_all(&work).expect("runner's folder");
                    std::fs::write(work.join(".registration"), token).expect("token");
                    state.runner = Some(super::super::runner::Made {
                        name: "tenir-tenir-runner".into(),
                        label: "tenir-tenir".into(),
                        id: Some(42),
                        work,
                    });
                }
                StepId::Gate => {
                    state.gate = Some(super::super::gate::Made {
                        ruleset: 77,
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
        assert_eq!(making.secrets.len(), 8);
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
    async fn this_release_records_the_choices_then_asks_before_the_cluster() {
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
        let End::Waits { step, why } = end else {
            panic!("{end:?}")
        };
        assert_eq!(step.id, StepId::KindCluster);
        assert!(
            why.starts_with(
                "it asks first: Create the kind cluster tenir and its registry in Docker"
            ),
            "{why}"
        );
        assert!(
            why.ends_with("Run tenir onboard --yes once you agree"),
            "{why}"
        );
        let state = store.load("tenir").expect("load").expect("state");
        assert_eq!(state.chosen.repository.as_deref(), Some("tenir-record"));
        assert_eq!(state.chosen.team.as_deref(), Some("growth"));
        assert!(state.agreed.cluster.is_none(), "nothing was agreed");
        assert!(state.kind.is_none(), "nothing was made");
    }
}
