// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard next` and `tenir onboard status`: the plan to "kept", as an
//! agent reads it. `next` gives the one step to do now: what it is, who does
//! it, the command, and why, and what waits on the person first. `status`
//! gives every step, done or not. Both only read, as `discover` does, so an
//! agent remembers nothing between two calls: each reads the machine, GitHub
//! and the state again.

use std::fmt::Write as _;
use std::process::ExitCode;

use serde::Serialize;

use super::finding::{Finding, FixBy};
use super::plan::{self, By, Step, StepId};
use super::state::State;

/// What the person does before the step can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Wait {
    /// A click, a fix, their word, or their approval.
    pub what: String,
    /// The command that runs the step once they have done it.
    pub then: String,
    /// The findings they fix first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixes: Vec<Fix>,
}

/// A finding the person fixes, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub id: String,
    pub what: String,
    pub fix: String,
}

/// A step as an agent reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Next {
    pub number: usize,
    pub id: StepId,
    /// `tenir`, a `click` on GitHub, or a `choose` that the run takes with
    /// its default.
    pub by: By,
    pub what: String,
    pub why: String,
    /// The command that runs it, or that changes the choice.
    pub command: String,
    /// What waits on the person first; none when the command runs it now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<Wait>,
}

/// The step `step`, with what waits on the person before it, from the
/// findings and what the state records the person agreed to.
pub fn judge(step: &Step, findings: &[Finding], state: Option<&State>) -> Next {
    let cluster_agreed = state.is_some_and(|s| s.agreed.cluster.is_some());
    let github_agreed = state.is_some_and(|s| s.agreed.github.is_some());
    let asks = step.asks.clone().unwrap_or_default();
    let word = |then: &str| Wait {
        what: format!("your word: {asks}"),
        then: then.to_owned(),
        fixes: Vec::new(),
    };
    let approval = |which: &str| Wait {
        what: format!(
            "your approval, as ops, once its pull request is there: {asks} Approve it on GitHub, or give your word for the command."
        ),
        then: format!("{} --approve {which}", step.again),
        fixes: Vec::new(),
    };
    let waits = if !step.waits_on.is_empty() {
        let fixes: Vec<Fix> = findings
            .iter()
            .filter(|f| step.waits_on.contains(&f.id))
            .map(|f| Fix {
                id: f.id.to_owned(),
                what: f.what.clone(),
                fix: match (&f.fix, f.fix_by) {
                    (Some(fix), Some(FixBy::Person)) => fix.clone(),
                    _ => format!("run {} discover", step.again),
                },
            })
            .collect();
        Some(Wait {
            what: format!("your fix of {}", step.waits_on.join(", ")),
            then: step.command.clone(),
            fixes,
        })
    } else if step.by == By::Click {
        Some(Wait {
            what: "your click on GitHub's page, which tenir onboard opens in your browser, or whose address on this machine it prints".to_owned(),
            then: step.command.clone(),
            fixes: Vec::new(),
        })
    } else {
        match step.id {
            StepId::Install if !cluster_agreed => Some(word(&format!("{} --yes", step.again))),
            StepId::Record if !github_agreed => Some(word(&format!("{} --yes", step.again))),
            StepId::Build => Some(approval("build")),
            StepId::Placement => Some(approval("placement")),
            _ => None,
        }
    };
    Next {
        number: step.number,
        id: step.id,
        by: step.by,
        what: step.what.clone(),
        why: step.why.clone(),
        command: step.command.clone(),
        waits,
    }
}

/// 2 when the step waits on the person, else 0.
fn code(next: Option<&Next>) -> u8 {
    if next.is_some_and(|n| n.waits.is_some()) {
        2
    } else {
        0
    }
}

/// The next step, in words.
fn words(next: &Next, total: usize) -> String {
    let mut out = format!(
        "Step {} of {total}, {} (by {}): {}\n  Why: {}\n",
        next.number, next.id, next.by, next.what, next.why
    );
    match &next.waits {
        Some(wait) => {
            let _ = writeln!(out, "  It waits on {}", wait.what);
            for fix in &wait.fixes {
                let _ = writeln!(
                    out,
                    "    {}: {}\n      fix: {}",
                    fix.id,
                    fix.what,
                    super::finding::hanging(&fix.fix, "      fix: ".len())
                );
            }
            let _ = writeln!(out, "  Then run: {}", wait.then);
        }
        None => {
            let _ = writeln!(out, "  Run: {}", next.command);
        }
    }
    out
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NextReport<'a> {
    cluster: &'a str,
    /// Every step is done.
    done: bool,
    left: usize,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<Next>,
    /// The command after the last step, on a cluster for models.
    #[serde(skip_serializing_if = "Option::is_none")]
    declare: Option<String>,
}

/// One step of `status`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Known {
    number: usize,
    id: StepId,
    by: By,
    what: String,
    /// `done`, `next`, or `to do`.
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<jiff::Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusReport<'a> {
    cluster: &'a str,
    done: bool,
    total: usize,
    steps: Vec<Known>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<Next>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declare: Option<String>,
}

/// The command after the last step, on a cluster for models.
fn then_run(declare: Option<&String>) -> String {
    declare.map_or_else(String::new, |line| format!("  Then run: {line}\n"))
}

/// The plan's steps, done ones too, the next one judged.
struct Read {
    cluster: String,
    goal: &'static str,
    steps: Vec<Step>,
    next: Option<Next>,
    state: Option<State>,
    declare: Option<String>,
}

async fn read(options: &super::Options) -> anyhow::Result<Read> {
    let resolved = super::resolve(options)?;
    let (findings, observed) = super::probe(&resolved, &options.api).await;
    let chosen = super::chosen(&resolved, &observed);
    let state = resolved.state.clone();
    let steps = plan::all(&findings, &chosen, state.as_ref());
    let next = steps
        .iter()
        .find(|step| !state.as_ref().is_some_and(|s| s.is_done(step.id)))
        .map(|step| judge(step, &findings, state.as_ref()));
    Ok(Read {
        cluster: resolved.cluster,
        goal: chosen.goal(),
        declare: state
            .as_ref()
            .filter(|_| next.is_none())
            .and_then(State::declare_a_model),
        steps,
        next,
        state,
    })
}

/// `tenir onboard next`: exits with 0 when the step is the run's to do, or
/// every step is done, and 2 when it waits on the person.
pub(super) async fn next(options: &super::Options) -> anyhow::Result<ExitCode> {
    let Read {
        cluster,
        goal,
        steps,
        next,
        state,
        declare,
    } = read(options).await?;
    let done = steps
        .iter()
        .filter(|s| state.as_ref().is_some_and(|st| st.is_done(s.id)))
        .count();
    let report = NextReport {
        cluster: &cluster,
        done: next.is_none(),
        left: steps.len() - done,
        total: steps.len(),
        step: next.clone(),
        declare: declare.clone(),
    };
    if options.json {
        super::print(&format!("{}\n", serde_json::to_string_pretty(&report)?));
    } else {
        match &next {
            Some(next) => super::print(&words(next, steps.len())),
            None => super::print(&format!(
                "Every step to {goal} on {cluster} is done.\n{}",
                then_run(declare.as_ref())
            )),
        }
    }
    Ok(ExitCode::from(code(next.as_ref())))
}

/// `tenir onboard status`: every step, done or not, and the next one, with
/// the same exit status as `next`.
pub(super) async fn status(options: &super::Options) -> anyhow::Result<ExitCode> {
    let Read {
        cluster,
        goal,
        steps,
        next,
        state,
        declare,
    } = read(options).await?;
    let known: Vec<Known> = steps
        .iter()
        .map(|step| {
            let done = state.as_ref().and_then(|s| s.done.get(step.id.name()));
            Known {
                number: step.number,
                id: step.id,
                by: step.by,
                what: step.what.clone(),
                state: match (done, &next) {
                    (Some(_), _) => "done",
                    (None, Some(n)) if n.id == step.id => "next",
                    _ => "to do",
                },
                at: done.map(|d| d.at),
                note: done.and_then(|d| d.note.clone()),
            }
        })
        .collect();
    let finished = known.iter().filter(|k| k.state == "done").count();
    if options.json {
        let report = StatusReport {
            cluster: &cluster,
            done: next.is_none(),
            total: known.len(),
            steps: known,
            next: next.clone(),
            declare,
        };
        super::print(&format!("{}\n", serde_json::to_string_pretty(&report)?));
    } else {
        let mut out = format!(
            "Onboarding {cluster}: {finished} of {} steps done.\n",
            known.len()
        );
        for k in &known {
            let _ = writeln!(
                out,
                "  {:>2}. {:<5}  {:<14} {}",
                k.number,
                k.state,
                k.id.name(),
                k.what
            );
        }
        match &next {
            Some(next) => out.push_str(&format!("\n{}", words(next, known.len()))),
            None => out.push_str(&format!(
                "\nEvery step to {goal} is done.\n{}",
                then_run(declare.as_ref())
            )),
        }
        super::print(&out);
    }
    Ok(ExitCode::from(code(next.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{Probe, Status};

    fn step(id: StepId) -> Step {
        let chosen = plan::Chosen {
            owner: Some("alice".into()),
            repository: plan::DEFAULT_REPOSITORY.into(),
            cluster: plan::DEFAULT_CLUSTER.into(),
            again: "tenir onboard".into(),
            purpose: Default::default(),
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
        };
        plan::all(&[], &chosen, None)
            .into_iter()
            .find(|s| s.id == id)
            .expect("the step")
    }

    fn agreed() -> State {
        let mut state = State::new("tenir");
        state.agreed.cluster = Some(jiff::Timestamp::now());
        state.agreed.github = Some(jiff::Timestamp::now());
        state
    }

    #[test]
    fn a_step_of_the_run_s_waits_on_nobody() {
        let next = judge(&step(StepId::Sample), &[], Some(&agreed()));
        assert_eq!(next.by, By::Tenir);
        assert_eq!(next.command, "tenir onboard");
        assert!(next.waits.is_none(), "{next:?}");
    }

    #[test]
    fn a_click_waits_on_the_person_and_tenir_onboard_opens_the_page() {
        let next = judge(&step(StepId::VerifyApp), &[], Some(&agreed()));
        let wait = next.waits.expect("waits");
        assert!(wait.what.contains("click on GitHub's page"), "{wait:?}");
        assert_eq!(wait.then, "tenir onboard");
    }

    #[test]
    fn a_question_waits_until_its_side_is_agreed() {
        for (id, side) in [(StepId::Install, "cluster"), (StepId::Record, "github")] {
            let wait = judge(&step(id), &[], None).waits.expect("waits");
            assert!(wait.what.starts_with("your word: "), "{id}: {wait:?}");
            assert_eq!(wait.then, "tenir onboard --yes", "{id}");
            let mut state = State::new("tenir");
            match side {
                "cluster" => state.agreed.cluster = Some(jiff::Timestamp::now()),
                _ => state.agreed.github = Some(jiff::Timestamp::now()),
            }
            assert!(judge(&step(id), &[], Some(&state)).waits.is_none(), "{id}");
        }
    }

    #[test]
    fn the_build_and_the_placement_wait_for_the_person_s_approval() {
        for (id, which) in [(StepId::Build, "build"), (StepId::Placement, "placement")] {
            let wait = judge(&step(id), &[], Some(&agreed())).waits.expect("waits");
            assert!(wait.what.starts_with("your approval, as ops"), "{wait:?}");
            assert_eq!(wait.then, format!("tenir onboard --approve {which}"));
        }
    }

    #[test]
    fn a_missing_finding_of_the_person_s_waits_with_its_fix() {
        let mut images = step(StepId::Images);
        images.waits_on = vec!["registry.named"];
        let finding = Finding::missing(
            "registry.named",
            Probe::Registry,
            "No registry is named.",
            "name one with --registry",
        );
        assert_eq!(finding.status, Status::Missing);
        let wait = judge(&images, &[finding], Some(&agreed()))
            .waits
            .expect("waits");
        assert_eq!(
            wait.fixes,
            [Fix {
                id: "registry.named".into(),
                what: "No registry is named.".into(),
                fix: "name one with --registry".into()
            }]
        );
        assert_eq!(wait.then, "tenir onboard");
    }

    #[test]
    fn the_exit_status_is_2_when_the_step_waits_and_0_otherwise() {
        let waits = judge(&step(StepId::Build), &[], None);
        let runs = judge(&step(StepId::Sample), &[], None);
        assert_eq!(code(Some(&waits)), 2);
        assert_eq!(code(Some(&runs)), 0);
        assert_eq!(code(None), 0, "every step done");
    }
}
