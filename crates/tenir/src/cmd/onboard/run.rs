// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The run: the plan's steps in order, from where the state says it
//! stopped. Each step that ends is recorded in the state at once, so a run
//! killed after any step goes on from there. A step that waits on the
//! person, or that this release cannot run, stops the run and says why.

use super::plan::{By, Plan, Step, StepId};
use super::state::{State, Store};

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Done; the line, when there is one, goes into the state.
    Done(Option<String>),
    /// This release cannot run the step yet.
    NotBuilt,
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
    NotBuilt(Box<Step>),
    Waits {
        step: Box<Step>,
        why: String,
    },
}

/// Runs the plan's steps, saving the state after each one that ends;
/// `done` hears of each.
pub async fn run(
    plan: &Plan,
    store: &Store,
    state: &mut State,
    steps: &mut impl Steps,
    done: &mut dyn FnMut(&Step),
) -> anyhow::Result<End> {
    for step in &plan.steps {
        if state.is_done(step.id) {
            continue;
        }
        if !step.waits_on.is_empty() {
            return Ok(End::Waits {
                step: Box::new(step.clone()),
                why: format!("it needs {} fixed first", step.waits_on.join(", ")),
            });
        }
        match steps.run(step, state).await? {
            Outcome::Done(note) => {
                state.mark_done(step.id, note);
                store.save(state)?;
                done(step);
            }
            Outcome::NotBuilt => return Ok(End::NotBuilt(Box::new(step.clone()))),
            Outcome::Waits(why) => {
                return Ok(End::Waits {
                    step: Box::new(step.clone()),
                    why,
                });
            }
        }
    }
    Ok(End::Kept)
}

/// Which change the person agrees to, once, before onboarding makes it.
/// The GitHub side's comes with its steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The kind cluster, its registry, and what is applied to it.
    Cluster,
}

/// What the steps need from the run: the person's answers and where
/// Tenir keeps its tools.
pub struct Env<'a> {
    /// `--yes`: the person agreed beforehand.
    pub yes: bool,
    /// Whether a question can be asked at a prompt.
    pub interactive: bool,
    pub store: &'a Store,
    /// Where kind's releases are fetched from.
    pub releases: String,
    /// A registry port the person chose, for the registry onboarding starts.
    pub registry_port: Option<u16>,
    /// Says what a step is doing, as it does it.
    pub say: &'a dyn Fn(&str),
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
        }
        self.store.save(state)?;
        Ok(None)
    }
}

/// Asks at the prompt; `true` for a yes.
pub fn ask(question: &str) -> anyhow::Result<bool> {
    use std::io::Write as _;
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    tokio::task::block_in_place(|| std::io::stdin().read_line(&mut answer))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// The steps this release runs: the choices and the kind cluster. Every
/// other step says that it is not built yet.
pub struct Release<'a> {
    pub plan: &'a Plan,
    pub env: &'a Env<'a>,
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
            _ if step.by == By::Choose => {
                anyhow::bail!("{} is not a choice this release makes", step.id)
            }
            _ => return Ok(Outcome::NotBuilt),
        }
        Ok(Outcome::Done(None))
    }
}

impl Release<'_> {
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
        let judged = match super::kind::make(&inputs, &mut state.kind).await {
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
    use crate::cmd::onboard::plan::{self, Chosen};
    use crate::cmd::onboard::state::{self, App};

    fn chosen() -> Chosen {
        Chosen {
            owner: Some("alice".into()),
            repository: plan::DEFAULT_REPOSITORY.into(),
            cluster: plan::DEFAULT_CLUSTER.into(),
            team: plan::DEFAULT_TEAM.into(),
            docker: None,
            registry: None,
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
            interactive: false,
            store,
            releases: String::new(),
            registry_port: None,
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
                StepId::KindCluster => return Ok(Outcome::Done(Some("stood in".to_owned()))),
                _ => {}
            }
            let env = quiet(self.store);
            Release {
                plan: &plan_for(state),
                env: &env,
            }
            .run(step, state)
            .await
            .map(|outcome| match outcome {
                Outcome::NotBuilt => Outcome::Done(Some(format!("{} stood in", step.id))),
                other => other,
            })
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
