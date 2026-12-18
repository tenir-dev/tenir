// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The proof of a placed agent: each of its scenarios runs the stated number
//! of times, each run in a fresh session of the version under proof,
//! through the door's candidate route, and the required share of each
//! scenario's runs must pass. Beside the scenarios, one resume check: a
//! fresh session is opened, suspended, and its ready path called again and
//! timed against the agent's `resumeWithin`.
//!
//! One Job runs a whole proof ([`job`]), in the team's runs namespace, as
//! the team's scenario account, which holds no right in Kubernetes and which
//! the session driver admits on the candidate route of the team's agents
//! and on no serving route. So a proof reaches the version it names alone,
//! and no caller's session. The Job runs `tenir agent-proof` with its
//! [`Plan`] as one argument: for each run of each scenario a session of its
//! own, named from the proof's tag, the scenario and the run, its steps
//! sent in order, and the session ended with `DELETE` on its
//! `_tenir/session` path; then the resume check. Each request is asked
//! again while Agent Substrate's router says the session is still resuming,
//! or the door, the session driver or a pool with no room answers in the
//! agent's stead, as the trial's Job does ([`crate::agent_trial::next`]);
//! each answer is read by the trial's own table
//! ([`crate::agent_trial::classify`]).
//!
//! **A check reads the agent's own answer alone**: one the door marked as
//! the agent's on the candidate route. A step whose last answer is the
//! agent's passes when its status is the scenario's and its body matches the
//! scenario's pattern, and fails otherwise ([`judge_step`]). A session the
//! driver or the router says crashed fails its run, and so does one that
//! never came up within the wakeup probe's time from the request that
//! reached it. Anything else tells nothing of the image: the run neither
//! passes nor fails ([`StepVerdict::Nothing`]). A `suspend` step sends
//! `POST …/_tenir/suspend`, which the session driver answers 204 once the
//! session's save is in storage; any other answer, such as a door that does
//! not suspend a session yet, tells nothing.
//!
//! The Job judges each step as it comes, with this module's code, and
//! prints one line ([`RESULT_PREFIX`]) to its output and to its container's
//! termination message, which the keeper reads from the pod's status, as it
//! reads a trial's. The line holds, for each scenario, one letter for each
//! run, `p` for passed, `f` for failed and `n` for told nothing, and for
//! each run that did not pass the step it stopped at and why, in at most
//! [`WHY_CHARS_MAX`] characters. Kubernetes keeps 4096 bytes of a
//! termination message ([`TERMINATION_BYTES_MAX`]): where the line would not
//! fit, the reasons are cut to 60 characters, then only the first of each
//! scenario is kept, then none ([`line_within`]); every run's letter
//! stays. A proof whose letters alone do not fit, some thousands of runs,
//! tells nothing, and says so.

use serde::{Deserialize, Serialize};
use tenir_record::Name;
use tenir_record::agent::{Per, RESUME_LIMIT_SECONDS};
use tenir_record::platform::PlacedAgent;
use tenir_record::scenario::{Check, Method, Scenario};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;

use crate::agent_trial::{Answer, Class, PROBE_SECONDS, reaches};
use crate::draft::shown_within;

/// The start of the one line the proof's Job prints with what it saw.
pub const RESULT_PREFIX: &str = "tenir-agent-proof: ";

/// The most bytes of a container's termination message that Kubernetes
/// keeps, where the proof's Job writes its line.
pub const TERMINATION_BYTES_MAX: usize = crate::agent_trial::TERMINATION_BYTES_MAX;

/// The most characters of why one run did not pass.
pub const WHY_CHARS_MAX: usize = 200;

/// The most characters of an answer's body that a reason quotes.
pub const QUOTED_CHARS_MAX: usize = 80;

/// The most bytes of an answer's body that the Job reads and matches a
/// scenario's pattern against.
pub const BODY_BYTES_MAX: usize = 64 << 10;

/// The longest line read as a proof's, in characters.
pub const LINE_CHARS_MAX: usize = 32 << 10;

/// How long the Job asks for the answer to one request, besides the agent's
/// own `answerWithin`: the time a fresh session's start may take, as the
/// trial gives it ([`crate::agent_trial::START_WITHIN_SECONDS`]).
pub const START_WITHIN_SECONDS: u64 = crate::agent_trial::START_WITHIN_SECONDS;

/// How long the Job waits for a suspend's answer: the driver answers once
/// the session's save is in storage, which takes seconds.
pub const SUSPEND_WITHIN_SECONDS: u64 = 60;

/// How long the Job waits for the answer to the end of a session.
pub const END_WITHIN_SECONDS: u64 = 30;

/// The first words of a plan refused because its runs cannot fit in the
/// Job's time.
pub const DOES_NOT_FIT: &str = "a proof's Job cannot fit the runs of the scenarios of";

/// How long a request to a session that runs may wait to reach the agent:
/// the door's and the session driver's refusals of a passing condition,
/// asked again after their pause.
pub const REACH_RUNNING_SECONDS: u64 = 10;

/// What a request meets on its way to the agent, which says how long the
/// Job asks for it ([`window`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The run's opening `GET` of the ready path, in a fresh session: the
    /// session starts.
    Open,
    /// A run's first request in a fresh session, where the agent has no
    /// ready path to open it with: the session starts, then the agent
    /// answers.
    Fresh,
    /// The request after a suspend: the session resumes, then the agent
    /// answers.
    AfterSuspend,
    /// A request to the session that runs: the agent answers.
    Running,
}

/// How long the Job asks for a request that meets `reach`, as seconds
/// before it reaches the agent and seconds from the request that reached
/// it, for an agent of `answer_seconds`: a start's
/// [`START_WITHIN_SECONDS`] where the session starts or resumes, the
/// agent's answer time where it answers, and [`REACH_RUNNING_SECONDS`] to
/// reach a session that runs or resumes.
pub fn window(reach: Reach, answer_seconds: u64) -> (u64, u64) {
    match reach {
        Reach::Open => (START_WITHIN_SECONDS, START_WITHIN_SECONDS),
        Reach::Fresh => (START_WITHIN_SECONDS, START_WITHIN_SECONDS + answer_seconds),
        Reach::AfterSuspend => (REACH_RUNNING_SECONDS, START_WITHIN_SECONDS + answer_seconds),
        Reach::Running => (REACH_RUNNING_SECONDS, answer_seconds),
    }
}

/// The longest a request that meets `reach` may take the Job.
pub fn request_worst(reach: Reach, answer_seconds: u64) -> u64 {
    let (before, after) = window(reach, answer_seconds);
    before + after
}

/// What each request of `steps` meets, in order, when the run opens its
/// session with the ready path (`opens`) or not.
pub fn reaches_of(steps: &[PlanStep], opens: bool) -> Vec<Option<Reach>> {
    let mut started = opens;
    let mut suspended = false;
    steps
        .iter()
        .map(|step| match step {
            PlanStep::Suspend => {
                suspended = true;
                None
            }
            PlanStep::Request { .. } => {
                let reach = if suspended {
                    Reach::AfterSuspend
                } else if started {
                    Reach::Running
                } else {
                    Reach::Fresh
                };
                started = true;
                suspended = false;
                Some(reach)
            }
        })
        .collect()
}

/// The longest one run of `steps` may take the Job: its opening, when it
/// opens its session with the ready path, each request at its worst
/// ([`request_worst`]), each suspend's [`SUSPEND_WITHIN_SECONDS`], and the
/// end of its session, [`END_WITHIN_SECONDS`].
pub fn run_worst(steps: &[PlanStep], answer_seconds: u64, opens: bool) -> u64 {
    let open = if opens {
        request_worst(Reach::Open, answer_seconds)
    } else {
        0
    };
    open + steps
        .iter()
        .zip(reaches_of(steps, opens))
        .map(|(step, reach)| match (step, reach) {
            (PlanStep::Request { .. }, Some(reach)) => request_worst(reach, answer_seconds),
            _ => SUSPEND_WITHIN_SECONDS,
        })
        .sum::<u64>()
        + END_WITHIN_SECONDS
}

/// The longest the resume check may take the Job: its opening, a suspend,
/// the ready path after it, and the end of its session.
pub fn resume_worst(answer_seconds: u64) -> u64 {
    request_worst(Reach::Open, answer_seconds)
        + SUSPEND_WITHIN_SECONDS
        + request_worst(Reach::AfterSuspend, answer_seconds)
        + END_WITHIN_SECONDS
}

/// The longest `plan` may take the Job, each run and the resume check at
/// its worst, a run that goes once more after a session that never came up
/// not counted: the Job starts that one only if it fits.
pub fn worst(plan: &Plan) -> u64 {
    plan.scenarios
        .iter()
        .map(|s| u64::from(s.runs) * run_worst(&s.steps, plan.answer_seconds, plan.open.is_some()))
        .sum::<u64>()
        + plan
            .resume
            .as_ref()
            .map_or(0, |_| resume_worst(plan.answer_seconds))
}

/// What a run whose session did not come up comes to: run once more in a
/// new fresh session when that was the run's start (`at_start`), since a
/// worker that does not hold the image yet may only have been pulling it;
/// a failed run otherwise, since a session that does not come back after a
/// suspend is what a `suspend` step is there to find.
pub fn not_up(at_start: bool, why: String) -> (char, String) {
    if at_start {
        ('u', why)
    } else {
        (
            'f',
            format!("{why}; the session did not come back after the suspend"),
        )
    }
}

/// How long a proof's Job may run in all: the guard refuses a longer one.
pub const JOB_DEADLINE_SECONDS: u64 = tenir_packs::render::session_driver::PROOF_DEADLINE_SECONDS;

/// How long before its deadline the Job stops starting runs, so that it
/// ends its last session and prints its line in time.
pub const PRINT_MARGIN_SECONDS: u64 = 120;

/// How long a proof's result may take to be read, from when the keeper
/// started its Job: the Job's own deadline and the pull of Tenir's image
/// fit in it. A keeper that restarts counts again from its first sight.
pub const PROOF_READ_WITHIN: std::time::Duration =
    std::time::Duration::from_secs(JOB_DEADLINE_SECONDS + 15 * 60);

/// What a proof's pod asks for, and may use: as a trial's, within the room
/// the team's quota keeps for a rollout of its driver.
pub const PROOF_CPU_M: u64 = tenir_packs::render::session_driver::TRIAL_CPU_M;
pub const PROOF_MEMORY_MI: u64 = tenir_packs::render::session_driver::TRIAL_MEMORY_MI;

/// The annotation that names the proof a Job runs: the hash of what it
/// proves ([`Plan::key`]).
pub const PROOF_ANNOTATION: &str = "tenir.dev/proof-of";

/// What a proof's Job is told to do: the whole proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// How a session is named: `Tenir-Session` for an agent per session,
    /// `Tenir-Tenant` for one per tenant.
    pub per: Per,
    /// What the proof's sessions are named from, fresh for each proof.
    pub tag: String,
    /// How long the agent may take to answer one request, in seconds.
    pub answer_seconds: u64,
    /// How long the Job may go on starting runs, in seconds.
    pub within_seconds: u64,
    pub scenarios: Vec<PlanScenario>,
    /// The resume check, when the agent has a ready path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<ResumePlan>,
    /// The ready path each run opens its session with, before its first
    /// step, when the agent has one: so that a first step never meets a
    /// session still starting, and a session that never comes up is read
    /// on a `GET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
}

/// One scenario, as the Job runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanScenario {
    pub name: String,
    pub runs: u32,
    /// How many runs must pass: for the keeper, never read by the Job.
    pub required: u32,
    pub steps: Vec<PlanStep>,
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "do")]
pub enum PlanStep {
    /// A request, and what its answer must be.
    Request {
        method: Method,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        status: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
    },
    /// Suspends the session.
    Suspend,
}

/// The resume check: the ready path, and how long a resume may take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumePlan {
    pub ready: String,
    pub within_ms: u64,
}

impl Plan {
    /// What identifies the proof, besides its tag: the same plan of the
    /// same version, placed at the same time, is the same proof, which a
    /// keeper that restarts reads back rather than starts again.
    pub fn key(&self, version: &Name, placed: &str) -> String {
        let mut plan = self.clone();
        plan.tag = String::new();
        let text = format!(
            "{version} {placed} {}",
            serde_json::to_string(&plan).unwrap_or_default()
        );
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in text.bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    /// The name of the session of run `run` (from 1) of scenario number
    /// `scenario` (from 0): fresh for each run of each proof.
    pub fn session(&self, scenario: usize, run: u32) -> String {
        format!("tenir-proof-{}-{scenario}-{run}", self.tag)
    }

    /// The name of the new fresh session of run `run` of scenario number
    /// `scenario`, run once more after its first session never came up.
    pub fn session_again(&self, scenario: usize, run: u32) -> String {
        format!("tenir-proof-{}-{scenario}-{run}-again", self.tag)
    }

    /// The name of the resume check's session.
    pub fn resume_session(&self) -> String {
        format!("tenir-proof-{}-resume", self.tag)
    }

    /// The header that names a session or a tenant for this agent.
    pub fn header(&self) -> &'static str {
        match self.per {
            Per::Session => "tenir-session",
            Per::Tenant => "tenir-tenant",
        }
    }

    /// The sessions the proof opens at most: one for each run, and one for
    /// the resume check.
    pub fn sessions(&self) -> u32 {
        self.scenarios.iter().map(|s| s.runs).sum::<u32>() + u32::from(self.resume.is_some())
    }
}

/// The plan of the proof of `entry`, the placed version of the agent whose
/// directory in the record is `dir`, with `tag` for its sessions' names.
/// Every scenario of the agent's, with its runs and its required share as a
/// task's are counted ([`crate::checks::scenario::counts`]), and the resume
/// check on its ready path.
pub fn plan(entry: &PlacedAgent, dir: &WorkloadDir, tag: &str) -> Result<Plan, String> {
    let w = &entry.workload;
    let mut scenarios = Vec::new();
    for (name, scenario) in &dir.scenarios {
        if !scenario.is_for_agent() {
            return Err(format!(
                "scenario {name} of {w} judges a run, and an agent's scenario makes requests"
            ));
        }
        let (runs, required) = crate::checks::scenario::counts(scenario, dir.workload.pass);
        scenarios.push(PlanScenario {
            name: name.to_string(),
            runs,
            required,
            steps: steps(name, scenario)?,
        });
    }
    // Without its own answerWithin, an agent is given what the session
    // driver gives it.
    let answer_seconds = entry
        .serve
        .answer_within
        .as_ref()
        .map_or(tenir_record::agent::ANSWER_LIMIT_SECONDS, |a| a.seconds());
    let resume = entry.serve.ready.as_ref().map(|ready| ResumePlan {
        ready: ready.as_str().to_owned(),
        within_ms: entry
            .serve
            .resume_within
            .as_ref()
            .map_or(RESUME_LIMIT_SECONDS, |r| r.seconds())
            * 1000,
    });
    let plan = Plan {
        open: entry.serve.ready.as_ref().map(|r| r.as_str().to_owned()),
        per: entry.serve.per,
        tag: tag.to_owned(),
        answer_seconds,
        within_seconds: JOB_DEADLINE_SECONDS - PRINT_MARGIN_SECONDS,
        scenarios,
        resume,
    };
    let worst = worst(&plan);
    if worst > plan.within_seconds {
        let resume = plan
            .resume
            .as_ref()
            .map_or(0, |_| resume_worst(plan.answer_seconds));
        let longest = plan
            .scenarios
            .iter()
            .map(|s| run_worst(&s.steps, plan.answer_seconds, plan.open.is_some()))
            .max()
            .unwrap_or(1)
            .max(1);
        let runs = plan.within_seconds.saturating_sub(resume) / longest;
        let answer = (1..plan.answer_seconds).rev().find(|a| {
            self::worst(&Plan {
                answer_seconds: *a,
                ..plan.clone()
            }) <= plan.within_seconds
        });
        return Err(format!(
            "{DOES_NOT_FIT} {w}: they may take up to {worst} s at their worst, more than the {} s it has for them: each run's opening up to {} s, a run's first request or one after a suspend up to {} s, any other request {} s (its answerWithin of {} s, and {REACH_RUNNING_SECONDS} s to reach the session), each suspend {SUSPEND_WITHIN_SECONDS} s, each end of a session {END_WITHIN_SECONDS} s, and the resume check {resume} s. What fits: at most {runs} runs in all at this answerWithin{}",
            plan.within_seconds,
            request_worst(Reach::Open, plan.answer_seconds),
            request_worst(Reach::AfterSuspend, plan.answer_seconds),
            request_worst(Reach::Running, plan.answer_seconds),
            plan.answer_seconds,
            answer
                .map(|a| format!(
                    ", or an answerWithin of its own of at most {a} s with these runs"
                ))
                .unwrap_or_default(),
        ));
    }
    let text = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
    let max = tenir_packs::render::session_driver::PROOF_PLAN_CHARS_MAX;
    if text.chars().count() > max {
        return Err(format!(
            "the scenarios of {w} come to {} characters as a proof's plan, more than the {max} a proof's Job is given",
            text.chars().count()
        ));
    }
    Ok(plan)
}

/// A scenario's steps as the Job runs them.
fn steps(name: &Name, scenario: &Scenario) -> Result<Vec<PlanStep>, String> {
    let request = |request: &tenir_record::scenario::Request, check: Option<&Check>| {
        let Some(Check::Answer(answer)) = check else {
            return Err(format!(
                "scenario {name}: a request needs a check on its answer"
            ));
        };
        Ok(PlanStep::Request {
            method: request.method,
            path: request.path.as_str().to_owned(),
            body: request.body.clone(),
            status: answer.status,
            pattern: answer.body.clone(),
        })
    };
    if let Some(one) = &scenario.request {
        return Ok(vec![request(one, scenario.check.as_ref())?]);
    }
    scenario
        .steps
        .iter()
        .map(|step| match &step.request {
            Some(r) => request(r, step.check.as_ref()),
            None => Ok(PlanStep::Suspend),
        })
        .collect()
}

/// The tag a proof's sessions are named with: the time, in seconds since
/// the epoch, in hexadecimal. It only keeps two proofs' session names apart.
pub fn tag(now: jiff::Timestamp) -> String {
    format!("{:x}", now.as_second())
}

/// What one step came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepVerdict {
    Pass,
    /// The image failed it: why.
    Fail(String),
    /// It tells nothing of the image: why.
    Nothing(String),
    /// The session never came up within the wakeup probe's time: why. A
    /// worker that does not hold the image yet may only have been pulling
    /// it, so the run is run once more in a new fresh session, and only a
    /// second such step in a row fails it ([`again_after`]).
    NeverCameUp(String),
}

/// What a run comes to that was run once more, in a new fresh session,
/// after its first session never came up (`first`, why): the second run's
/// letter and reason, except that a second session that never came up
/// fails the run, with both reasons.
pub fn again_after(
    first: &str,
    second: (char, Option<(u32, String)>),
) -> (char, Option<(u32, String)>) {
    match second {
        ('u', Some((step, why))) => (
            'f',
            Some((
                step,
                format!("{why}; and so had its first session, run once more in a new one: {first}"),
            )),
        ),
        other => other,
    }
}

/// How one request's answer is judged: `answers` are what the Job got for
/// it, in order, the last of them the one that ended its asking, and `body`
/// the last answer's body as the Job read it, at most [`BODY_BYTES_MAX`]
/// bytes. Only the agent's own answer, which the door marked so, is judged
/// against the scenario's status and pattern; a session that crashed, or
/// that never came up within the wakeup probe's time from the request that
/// reached it, fails; anything else tells nothing.
pub fn judge_step(
    request: &str,
    status: u16,
    pattern: Option<&str>,
    answers: &[Answer],
    body: &str,
) -> StepVerdict {
    let Some(last) = answers.last() else {
        return StepVerdict::Nothing(format!("{request}: no answer came"));
    };
    // What the agent said goes through Tenir's secret filter whole, before
    // it is cut: a secret cut short could escape the filter's patterns.
    let quoted =
        |text: &str| shown_within(&tenir_secrets::filter(text.trim()).text, QUOTED_CHARS_MAX);
    match last.class {
        Class::Agent => {
            if last.status != status {
                return StepVerdict::Fail(format!(
                    "{request} answered {}, and the scenario wants {status}: {}",
                    last.status,
                    quoted(body)
                ));
            }
            match pattern {
                None => StepVerdict::Pass,
                Some(pattern) => match regex::RegexBuilder::new(pattern).multi_line(true).build() {
                    Ok(re) if re.is_match(body) => StepVerdict::Pass,
                    Ok(_) => StepVerdict::Fail(format!(
                        "{request} answered {status}, and its body does not match {pattern:?}: {}",
                        quoted(body)
                    )),
                    Err(e) => StepVerdict::Nothing(format!(
                        "{request}: the scenario's pattern {pattern:?} does not compile: {e}"
                    )),
                },
            }
        }
        Class::Crashed => {
            StepVerdict::Fail(format!("{request}: the session crashed: {}", quoted(body)))
        }
        Class::ResumeFailed => {
            let reaching = answers.iter().find(|a| reaches(a.class));
            let after = reaching.map_or(0, |r| last.after_ms.saturating_sub(r.sent_ms));
            if after >= PROBE_SECONDS * 1000 {
                StepVerdict::NeverCameUp(format!(
                    "{request}: the session never came up: Agent Substrate's router said its resume failed {} after the request that reached it, past the wakeup probe's {PROBE_SECONDS} s",
                    crate::agent_trial::seconds(after)
                ))
            } else {
                StepVerdict::Nothing(format!(
                    "{request}: Agent Substrate's router said the session's resume failed {} after the request that reached it, before the wakeup probe's {PROBE_SECONDS} s were up",
                    crate::agent_trial::seconds(after)
                ))
            }
        }
        class => StepVerdict::Nothing(format!(
            "{request}: {} {}",
            not_the_agent_s(class, last.status),
            quoted(body)
        )),
    }
}

/// Words for an answer that is not the agent's own.
fn not_the_agent_s(class: Class, status: u16) -> String {
    let whose = match class {
        Class::Door => "the door answered",
        Class::Envoy => "the door's Envoy answered",
        Class::Driver => "the team's session driver answered",
        Class::Resuming => "the session was still resuming when the time ran out, last answer",
        Class::TimedOut => "no answer came in its time, last",
        Class::NoRoom => "no worker had room for the session, last answer",
        Class::Terminated => "the connection was terminated before any answer,",
        Class::Transport => "the request could not be sent:",
        _ => "an answer the door did not mark as the agent's own,",
    };
    if status == 0 {
        whose.to_owned()
    } else {
        format!("{whose} {status}")
    }
}

/// How the request of a step is said: its method and path.
pub fn request_words(method: Method, path: &str) -> String {
    let method = match method {
        Method::Get => "GET",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
        Method::Delete => "DELETE",
    };
    format!("{method} {}", shown_within(path, 80))
}

/// What the resume check measured from `answers`, the answers to the
/// request sent after the suspend, in order. As the trial measures a start,
/// a resume is measured only on a clean line: nothing but Agent Substrate's
/// "still resuming" before the agent's own answer, its time from the first
/// request's sending to that answer. Anything else between (no room, a
/// refusal of the door's or the driver's, a reset, a request held past its
/// time) is the platform's wait, not the agent's resume: not measured, which
/// fails nobody.
pub fn resume_from(answers: &[Answer]) -> ResumeSeen {
    let not = |why: String| ResumeSeen {
        why: Some(why),
        ..ResumeSeen::default()
    };
    let Some((last, before)) = answers.split_last() else {
        return not("the request after the suspend got no answer".into());
    };
    if last.class != Class::Agent {
        return not(format!(
            "the request after the suspend got no answer of the agent's own: {}",
            not_the_agent_s(last.class, last.status)
        ));
    }
    if let Some(other) = before.iter().find(|a| a.class != Class::Resuming) {
        return not(format!(
            "something else than the session's resume came before the agent's answer, so its time is not the resume's: {}",
            not_the_agent_s(other.class, other.status)
        ));
    }
    ResumeSeen {
        ms: Some(last.after_ms),
        status: Some(last.status),
        why: None,
    }
}

/// What the Job does after an answer of `class` to a request: for a `GET`,
/// what the trial's Job does ([`crate::agent_trial::next`]). Any other
/// method may change what the agent keeps, so it is sent again only after
/// an answer that shows the request never reached the agent: the router's
/// "still resuming" or "no worker has room", or a refusal of the door's or
/// the session driver's own. After a request held past its time, a
/// connection reset or terminated before any answer, or Envoy's words that
/// another Envoy may say too, the request may have reached the agent: the
/// Job stops, and the step tells nothing.
pub fn next_for(method: Method, class: Class) -> crate::agent_trial::Next {
    use crate::agent_trial::Next;
    if method == Method::Get {
        return crate::agent_trial::next(class);
    }
    match class {
        Class::Resuming | Class::NoRoom => Next::Again(std::time::Duration::ZERO),
        Class::Door | Class::Driver => Next::Again(std::time::Duration::from_secs(
            crate::agent_trial::ASK_AGAIN_AFTER_SECONDS,
        )),
        _ => Next::Stop,
    }
}

/// How a suspend step is judged, from the status of the answer to `POST
/// …/_tenir/suspend`, or none when no answer came: 204 is the session's
/// save in storage; anything else tells nothing.
pub fn judge_suspend(status: Option<u16>, said: &str) -> StepVerdict {
    match status {
        Some(204) => StepVerdict::Pass,
        Some(501) => StepVerdict::Nothing(NO_SUSPEND.to_owned()),
        Some(status) => StepVerdict::Nothing(format!(
            "the suspend was answered {status}: {}",
            shown_within(&tenir_secrets::filter(said.trim()).text, QUOTED_CHARS_MAX)
        )),
        None => StepVerdict::Nothing(format!(
            "the suspend got no answer within {SUSPEND_WITHIN_SECONDS} s"
        )),
    }
}

/// Whether a suspend answered `status`, with a `Retry-After` header or not
/// (`retry`), is asked again: the session driver answers 503 with
/// `Retry-After` while another act on the session is under way or its save
/// outlasts the door's wait, and the suspend has not happened then. A 503
/// without it, a session Agent Substrate reads crashed, is not asked again.
pub fn suspend_again(status: u16, retry: bool) -> bool {
    status == 503 && retry
}

/// What a suspend step says when the session driver answers 501: it takes
/// a scenario's suspend call from the team's scenario account on a
/// candidate route alone.
pub const NO_SUSPEND: &str =
    "the suspend was answered 501: the session driver does not take a scenario's suspend call here";

/// Why one run did not pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunWhy {
    /// The run, from 1.
    pub run: u32,
    /// The step it stopped at, from 1.
    pub step: u32,
    pub why: String,
}

/// What one scenario's runs came to, as the Job prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioSeen {
    pub name: String,
    /// One letter for each run, in order: `p` passed, `f` failed, `n` told
    /// nothing.
    pub runs: String,
    /// Why runs did not pass, in order of their runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<RunWhy>,
}

impl ScenarioSeen {
    fn count(&self, letter: char) -> u32 {
        self.runs.chars().filter(|c| *c == letter).count() as u32
    }

    pub fn passed(&self) -> u32 {
        self.count('p')
    }

    pub fn failed(&self) -> u32 {
        self.count('f')
    }

    /// The runs that told nothing.
    pub fn nothing(&self) -> u32 {
        self.count('n')
    }
}

/// What the resume check saw.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSeen {
    /// From the sending of the request after the suspend to the agent's
    /// answer on its ready path, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// The status of that answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Why no resume was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// What the proof's Job saw, as it prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    #[serde(default)]
    pub scenarios: Vec<ScenarioSeen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<ResumeSeen>,
    /// What stopped the Job before it could ask, when something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The first end of a session the session driver did not take, said
    /// once: it tells nothing of the runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Whether reasons were cut to fit the termination message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// The line the Job prints.
pub fn line(seen: &Seen) -> String {
    format!(
        "{RESULT_PREFIX}{}",
        serde_json::to_string(seen).unwrap_or_else(|e| unreachable!("a result is JSON: {e}"))
    )
}

/// The line the Job writes to its termination message: [`line()`], within
/// [`TERMINATION_BYTES_MAX`]. Where it would not fit, the reasons are cut to
/// 60 characters, then only the first of each scenario is kept, then none,
/// and the line says it was cut; every run's letter stays. Where the letters
/// alone do not fit, the line holds none, and says why.
pub fn line_within(seen: &Seen) -> String {
    let mut seen = seen.clone();
    for error in seen.error.iter_mut().chain(seen.end.iter_mut()) {
        *error = shown_within(error, WHY_CHARS_MAX);
    }
    if let Some(why) = seen.resume.as_mut().and_then(|r| r.why.as_mut()) {
        *why = shown_within(why, WHY_CHARS_MAX);
    }
    let cuts: [fn(&mut Seen); 3] = [
        |seen| {
            for s in &mut seen.scenarios {
                for w in &mut s.why {
                    w.why = shown_within(&w.why, 60);
                }
            }
        },
        |seen| {
            for s in &mut seen.scenarios {
                s.why.truncate(1);
            }
        },
        |seen| {
            for s in &mut seen.scenarios {
                s.why.clear();
            }
            if let Some(why) = seen.resume.as_mut().and_then(|r| r.why.as_mut()) {
                *why = shown_within(why, 60);
            }
        },
    ];
    if line(&seen).len() <= TERMINATION_BYTES_MAX {
        return line(&seen);
    }
    seen.cut = true;
    for cut in cuts {
        cut(&mut seen);
        if line(&seen).len() <= TERMINATION_BYTES_MAX {
            return line(&seen);
        }
    }
    let runs: usize = seen.scenarios.iter().map(|s| s.runs.len()).sum();
    line(&Seen {
        error: Some(format!(
            "the proof's {runs} runs do not fit the {TERMINATION_BYTES_MAX} bytes of the termination message the keeper reads"
        )),
        cut: true,
        ..Seen::default()
    })
}

/// The Job's last line that reads as its result, from its container's
/// termination message, or a log; bounded.
pub fn read(log: &str) -> Option<Seen> {
    log.lines()
        .rev()
        .filter(|l| l.chars().count() <= LINE_CHARS_MAX)
        .find_map(|l| serde_json::from_str(l.trim().strip_prefix(RESULT_PREFIX)?).ok())
        .map(|mut seen: Seen| {
            for s in &mut seen.scenarios {
                s.runs = s
                    .runs
                    .chars()
                    .filter(|c| matches!(c, 'p' | 'f' | 'n'))
                    .take(100)
                    .collect();
                s.why.truncate(100);
                for w in &mut s.why {
                    // What the agent said may reach the record and the
                    // team: through Tenir's secret filter first.
                    w.why = tenir_secrets::filter(
                        &w.why.chars().take(WHY_CHARS_MAX).collect::<String>(),
                    )
                    .text;
                }
            }
            if let Some(why) = seen.resume.as_mut().and_then(|r| r.why.as_mut()) {
                *why = tenir_secrets::filter(why).text;
            }
            if let Some(error) = seen.error.as_mut() {
                *error = tenir_secrets::filter(error).text;
            }
            if let Some(end) = seen.end.as_mut() {
                *end = tenir_secrets::filter(&shown_within(end, WHY_CHARS_MAX)).text;
            }
            seen
        })
}

/// What a proof comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Every scenario passed its share, and the resume check did not fail.
    Kept,
    /// A scenario failed its share, or the resume check failed: why.
    Unmet(String),
    /// The proof decides nothing: too many runs told nothing for a scenario
    /// to pass or fail its share, or the Job's line could not be read. Why.
    TellsNothing(String),
}

/// What one scenario's runs come to, against how many must pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share {
    Passed,
    Failed,
    /// Neither: with the runs that told nothing, it could still go either
    /// way.
    Undecided,
}

/// Whether a scenario of `runs` runs, `required` of which must pass, can no
/// longer pass, from the runs `seen` has so far: more of them failed than
/// the runs it may fail. The proof's Job runs no more of its runs then: the
/// scenario has failed whatever they would come to.
pub fn share_lost(seen: &ScenarioSeen, runs: u32, required: u32) -> bool {
    seen.failed() > runs.saturating_sub(required)
}

/// The words for a scenario whose runs stopped before all of them ran, once
/// its required share could no longer pass: nothing when all ran.
pub fn stopped_words(seen: &ScenarioSeen, runs: u32, required: u32) -> String {
    let ran = seen.runs.chars().count() as u32;
    if ran < runs {
        format!(", stopped after {ran} of its {runs} runs once {required} could no longer pass")
    } else {
        String::new()
    }
}

/// Whether `seen`'s runs pass `required`: passed when that many passed,
/// failed when even every run that told nothing could not make up the
/// share, undecided otherwise.
pub fn share(seen: &ScenarioSeen, required: u32) -> Share {
    if seen.passed() >= required {
        Share::Passed
    } else if seen.passed() + seen.nothing() < required {
        Share::Failed
    } else {
        Share::Undecided
    }
}

/// Whether the resume check passed: `None` when it measured nothing.
pub fn resume_held(resume: Option<&ResumeSeen>, plan: &Plan) -> Option<bool> {
    let within = plan.resume.as_ref()?.within_ms;
    let resume = resume?;
    match (resume.ms, resume.status) {
        (Some(ms), Some(200)) => Some(ms <= within),
        (Some(_), Some(_)) => Some(false),
        _ => None,
    }
}

/// What the proof of `plan` comes to, from what its Job saw.
pub fn verdict(plan: &Plan, seen: &Seen) -> Verdict {
    if let Some(error) = &seen.error {
        return Verdict::TellsNothing(format!("its Job could not run: {error}"));
    }
    let mut failed = Vec::new();
    let mut undecided = Vec::new();
    for scenario in &plan.scenarios {
        let Some(got) = seen.scenarios.iter().find(|s| s.name == scenario.name) else {
            return Verdict::TellsNothing(format!(
                "its Job's line holds nothing of the scenario {}",
                scenario.name
            ));
        };
        match share(got, scenario.required) {
            Share::Passed => {}
            Share::Failed => failed.push(format!(
                "{}: {} of {} runs passed, {} needed{}{}",
                scenario.name,
                got.passed(),
                got.runs.len(),
                scenario.required,
                stopped_words(got, scenario.runs, scenario.required),
                got.why
                    .first()
                    .map(|w| format!(" (run {}, step {}: {})", w.run, w.step, w.why))
                    .unwrap_or_default()
            )),
            Share::Undecided => undecided.push(format!(
                "{}: {} of {} runs passed and {} told nothing, {} needed{}",
                scenario.name,
                got.passed(),
                got.runs.len(),
                got.nothing(),
                scenario.required,
                got.why
                    .iter()
                    .find(|w| w
                        .run
                        .checked_sub(1)
                        .and_then(|i| got.runs.chars().nth(i as usize))
                        == Some('n'))
                    .map(|w| format!(" (run {}, step {}: {})", w.run, w.step, w.why))
                    .unwrap_or_default()
            )),
        }
    }
    if resume_held(seen.resume.as_ref(), plan) == Some(false) {
        failed.push(resume_words(seen.resume.as_ref(), plan));
    }
    if !failed.is_empty() {
        return Verdict::Unmet(failed.join("; "));
    }
    if !undecided.is_empty() {
        return Verdict::TellsNothing(undecided.join("; "));
    }
    Verdict::Kept
}

/// What the resume check says.
pub fn resume_words(resume: Option<&ResumeSeen>, plan: &Plan) -> String {
    let Some(within) = plan.resume.as_ref().map(|r| r.within_ms) else {
        return "resume: not measured, since the agent has no ready path".to_owned();
    };
    let limit = crate::agent_trial::seconds(within);
    match resume {
        Some(ResumeSeen {
            ms: Some(ms),
            status: Some(200),
            ..
        }) => {
            let verb = if *ms <= within { "within" } else { "over" };
            format!(
                "resume: its ready path answered {} after a suspend, {verb} its resumeWithin of {limit}",
                crate::agent_trial::seconds(*ms)
            )
        }
        Some(ResumeSeen {
            ms: Some(ms),
            status: Some(status),
            ..
        }) => format!(
            "resume: its ready path answered {status}, not 200, {} after a suspend",
            crate::agent_trial::seconds(*ms)
        ),
        Some(ResumeSeen { why: Some(why), .. }) => format!("resume: not measured, since {why}"),
        _ => "resume: not measured".to_owned(),
    }
}

/// The path of a version's candidate route on the door, without its host.
pub fn candidate_path(workload: &WorkloadRef, version: &Name) -> String {
    crate::agent_trial::candidate_path(workload, version)
}

/// The arguments of `tenir agent-proof` that the proof's Job runs.
pub fn job_args(url: &str, plan: &Plan) -> Vec<String> {
    vec![
        "agent-proof".into(),
        "--url".into(),
        url.into(),
        "--plan".into(),
        serde_json::to_string(plan).unwrap_or_else(|e| unreachable!("a plan is JSON: {e}")),
    ]
}

/// Where the proof's pod mounts its token for the door and the trust bundle
/// of the door's certificate: the command's defaults, as the trial's.
const DOOR_DIR: &str = "/var/run/secrets/tenir-door";
const CA_DIR: &str = "/run/tenir-door-ca";

/// What a proof's Job is made from.
pub struct ProofJob<'a> {
    pub workload: &'a WorkloadRef,
    /// Tenir's own image, which the Job runs.
    pub tenir_image: &'a str,
    /// The version under proof, which its candidate route names.
    pub version: &'a Name,
    pub plan: &'a Plan,
}

/// The proof's Job: in the team's runs namespace, under the team's scenario
/// account, which holds no right in Kubernetes and which the session driver
/// admits on the candidate route alone. Its pod mounts nothing but a token
/// for the door's audience and the trust bundle of the door's certificate,
/// as a trial's does. It is never run again by Kubernetes: a proof that
/// tells nothing is the keeper's to run again.
pub fn job(spec: &ProofJob<'_>) -> k8s_openapi::api::batch::v1::Job {
    use serde_json::json;
    use tenir_packs::render::session_driver as sd;
    let namespace = tenir_record::agent::runs_namespace(&spec.workload.team);
    let labels = json!({
        "app.kubernetes.io/managed-by": "tenir",
        sd::PROOF_JOB_LABEL.0: sd::PROOF_JOB_LABEL.1,
        sd::PROOF_AGENT_LABEL: spec.workload.name.as_str(),
        sd::PROOF_VERSION_LABEL: spec.version.as_str(),
        "tenir.dev/team": spec.workload.team.as_str(),
    });
    let url = format!(
        "https://{}{}",
        tenir_packs::render::door::HOST,
        candidate_path(spec.workload, spec.version)
    );
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "generateName": "tenir-proof-",
            "namespace": namespace,
            "labels": labels,
        },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": JOB_DEADLINE_SECONDS,
            "ttlSecondsAfterFinished": 3600,
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "serviceAccountName": tenir_record::agent::SCENARIO_ACCOUNT,
                    "automountServiceAccountToken": false,
                    "restartPolicy": "Never",
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "agent-proof",
                        "image": spec.tenir_image,
                        "args": job_args(&url, spec.plan),
                        "resources": {
                            "requests": { "cpu": format!("{PROOF_CPU_M}m"), "memory": format!("{PROOF_MEMORY_MI}Mi") },
                            "limits": { "memory": format!("{PROOF_MEMORY_MI}Mi") },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "door", "mountPath": DOOR_DIR, "readOnly": true },
                            { "name": "door-ca", "mountPath": CA_DIR, "readOnly": true },
                        ],
                    }],
                    "volumes": [
                        { "name": "door", "projected": { "sources": [
                            { "serviceAccountToken": {
                                "audience": tenir_packs::render::door::AUDIENCE,
                                "expirationSeconds": sd::TRIAL_TOKEN_SECONDS,
                                "path": "token",
                            } },
                        ] } },
                        { "name": "door-ca", "projected": { "sources": [
                            { "clusterTrustBundle": {
                                "signerName": sd::TRIAL_CA_SIGNER,
                                "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                                "path": "ca.crt",
                            } },
                        ] } },
                    ],
                },
            },
        },
    }))
    .unwrap_or_else(|e| unreachable!("the proof Job's template is a Job: {e}"))
}

/// The proof's changelog entry: a step for each scenario, with a check for
/// each run, and a step for the resume check. Its outcome is `Done` when
/// the proof keeps the agent, `Failed` when it leaves it unmet. Its reason
/// names the change that placed the entry, `placed`, when there is one: a
/// proof counts for that placement ([`placed_by`]).
#[allow(clippy::too_many_arguments)]
pub fn evidence(
    entry: &PlacedAgent,
    placed: Option<u64>,
    charter: &tenir_record::charter::Charter,
    plan: &Plan,
    seen: &Seen,
    opened: tenir_record::values::Timestamp,
    finished: tenir_record::values::Timestamp,
) -> tenir_record::ChangelogEntry {
    use tenir_record::changelog::{
        ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
    };
    use tenir_record::{ChangeClass, UndoKind, Version};
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(tenir_record::charter::Authority::Ask);
    let mut steps = Vec::new();
    for scenario in &plan.scenarios {
        let got = seen
            .scenarios
            .iter()
            .find(|s| s.name == scenario.name)
            .cloned()
            .unwrap_or_default();
        let checks = got
            .runs
            .chars()
            .enumerate()
            .map(|(i, letter)| {
                let run = i as u32 + 1;
                let why = got
                    .why
                    .iter()
                    .find(|w| w.run == run)
                    .map(|w| format!("step {}: {}", w.step, w.why));
                CheckRecord {
                    name: format!("run {run}"),
                    result: match letter {
                        'p' => CheckResult::Passed,
                        'f' => CheckResult::Failed,
                        _ => CheckResult::Unknown,
                    },
                    at: finished,
                    evidence: match letter {
                        'p' => "every step's answer was the agent's own, as the scenario wants"
                            .to_owned(),
                        'f' => why.unwrap_or_else(|| "failed; its reason was cut to fit".into()),
                        _ => why.map_or_else(
                            || "told nothing; its reason was cut to fit".into(),
                            |w| format!("told nothing: {w}"),
                        ),
                    },
                }
            })
            .collect();
        let share = share(&got, scenario.required);
        let Ok(id) = Name::new(scenario.name.clone()) else {
            continue;
        };
        steps.push(Step {
            id,
            summary: format!(
                "{}: {} of {} runs passed, {} needed{}{}",
                scenario.name,
                got.passed(),
                got.runs.len(),
                scenario.required,
                if got.nothing() > 0 {
                    format!(", {} told nothing", got.nothing())
                } else {
                    String::new()
                },
                stopped_words(&got, scenario.runs, scenario.required)
            ),
            change: None,
            revision: None,
            started_at: opened,
            finished_at: Some(finished),
            result: match share {
                Share::Passed => Some(StepResult::Passed),
                Share::Failed => Some(StepResult::Failed),
                // It did not pass its share: in an entry, every finished
                // step has a result, and this one's summary says how many
                // of its runs told nothing.
                Share::Undecided => Some(StepResult::Failed),
            },
            checks,
        });
    }
    // An end of a session that the driver did not take tells nothing of
    // the runs: said once, as a check that could not be run.
    if let (Some(end), Some(first)) = (&seen.end, steps.first_mut()) {
        first.checks.push(CheckRecord {
            name: "ends".into(),
            result: CheckResult::Unknown,
            at: finished,
            evidence: end.clone(),
        });
    }
    if plan.resume.is_some() {
        let held = resume_held(seen.resume.as_ref(), plan);
        let words = resume_words(seen.resume.as_ref(), plan);
        let check = CheckRecord {
            name: "resume".into(),
            result: match held {
                Some(true) => CheckResult::Passed,
                Some(false) => CheckResult::Failed,
                None => CheckResult::Unknown,
            },
            at: finished,
            evidence: words.clone(),
        };
        match held {
            // Measured: a step of its own, which passed or failed.
            Some(held) => {
                if let Ok(id) = Name::new(RESUME_STEP) {
                    steps.push(Step {
                        id,
                        summary: words,
                        change: None,
                        revision: None,
                        started_at: opened,
                        finished_at: Some(finished),
                        result: Some(if held {
                            StepResult::Passed
                        } else {
                            StepResult::Failed
                        }),
                        checks: vec![check],
                    });
                }
            }
            // Not measured: no step, which would need a result, but a
            // check that could not be run, on the first scenario's step.
            None => {
                if let Some(first) = steps.first_mut() {
                    first.checks.push(check);
                }
            }
        }
    }
    let kept = verdict(plan, seen) == Verdict::Kept;
    tenir_record::ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Prove {} with its scenarios", entry.workload),
        reason: match placed {
            Some(number) => format!(
                "{} serves {} on the platform{PLACED_BY}{number}",
                entry.workload, entry.image
            ),
            None => format!("{} serves {} on the platform", entry.workload, entry.image),
        },
        class,
        undo: UndoKind::None,
        rule: Rule {
            field: format!("authority.{}", class.as_str()),
            authority,
        },
        workloads: vec![entry.workload.clone()],
        opened_at: opened,
        steps,
        approvals: Vec::new(),
        outcome: Some(if kept { Outcome::Done } else { Outcome::Failed }),
    }
}

/// What an agent's status says of a placement whose latest proof passed,
/// before the image's short digest.
pub const PASSED: &str = "its scenarios passed at";

/// What an agent's status says of a placement whose latest proof failed,
/// before the image's short digest.
pub const FAILED: &str = "its scenarios failed at";

/// What an agent's status says of a placement that has no proof yet,
/// before the image's short digest.
pub const NOT_RUN_YET: &str = "its scenarios have not passed yet at";

/// The id of the resume check's step in a proof's entry.
pub const RESUME_STEP: &str = "resume-check";

/// The stem of an agent's proof entries for its image, as a task's:
/// `prove-<team>-<agent>-<digest12>`.
pub fn stem(entry: &PlacedAgent) -> String {
    format!(
        "prove-{}-{}-{}{}",
        entry.workload.team,
        entry.workload.name,
        version_tag(entry)
            .map(|t| format!("{t}-"))
            .unwrap_or_default(),
        crate::checks::scenario::short(&entry.image)
    )
}

/// The name of the version `entry` serves, as a stem or a branch carries
/// it, with no dash, when the entry names it: a version placed beside
/// another, such as a resize, which keeps the image of the version it
/// resizes and so needs a proof of its own. Nothing for a version its image
/// names, whose stem and branch stay as they always were.
pub fn version_tag(entry: &PlacedAgent) -> Option<String> {
    entry.version.as_ref().map(|v| v.as_str().replace('-', ""))
}

/// The latest proof of `entry`'s image, the version that serves, in
/// `cluster`'s changelog.
pub fn proof<'r>(
    record: &'r tenir_record::Snapshot,
    cluster: &Name,
    entry: &PlacedAgent,
) -> Option<&'r tenir_record::ChangelogEntry> {
    let stem = stem(entry);
    record
        .changelog
        .iter()
        .filter(|((c, id), _)| {
            c == cluster
                && id
                    .as_str()
                    .strip_prefix(&stem)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
        .map(|(_, e)| e)
        .max_by_key(|e| e.opened_at)
}

/// What a proof's reason says before the number of the change that placed
/// what it proved.
const PLACED_BY: &str = ", as placed by #";

/// What the reason of a proof of a version placed beside the one that
/// serves says before the template the proof ran on.
const ON_TEMPLATE: &str = ", on the template ";

/// The reason of the proof of `entry`, a version placed beside the one that
/// serves, by the change `placed`, whose runs met the version on the actor
/// template `template`: a proof counts for that placement and that template
/// alone ([`proof_beside`]).
pub fn beside_reason(entry: &PlacedAgent, template: &str, placed: u64) -> String {
    format!(
        "{}'s new version {}, at {}, placed beside the version that serves, before new sessions get it{ON_TEMPLATE}{template}{PLACED_BY}{placed}",
        entry.workload,
        entry
            .version_name()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        entry.image
    )
}

/// The reason of the proof of `entry`, the version that serves, placed by
/// the change `placed` when it is known, whose runs met it on the actor
/// template `template`.
pub fn serving_reason(entry: &PlacedAgent, template: &str, placed: Option<u64>) -> String {
    let placed = placed
        .map(|n| format!("{PLACED_BY}{n}"))
        .unwrap_or_default();
    format!(
        "{} serves {} on the platform{ON_TEMPLATE}{template}{placed}",
        entry.workload, entry.image
    )
}

/// The template a proof ran on, as its reason names it; nothing for a proof
/// written before proofs named it.
pub fn proven_template(proof: &tenir_record::ChangelogEntry) -> Option<&str> {
    let before = proof
        .reason
        .rsplit_once(PLACED_BY)
        .map_or(proof.reason.as_str(), |(before, _)| before);
    Some(before.rsplit_once(ON_TEMPLATE)?.1)
}

/// The latest proof of `entry`, a version placed beside the one that serves
/// by the change `placed`, that ran on `template`, in `cluster`'s
/// changelog: a proof of an earlier placement, or of another template that
/// a charter change since renders the version as, does not count.
pub fn proof_beside<'r>(
    record: &'r tenir_record::Snapshot,
    cluster: &Name,
    entry: &PlacedAgent,
    placed: u64,
    template: &str,
) -> Option<&'r tenir_record::ChangelogEntry> {
    let stem = stem(entry);
    record
        .changelog
        .iter()
        .filter(|((c, id), _)| {
            c == cluster
                && id
                    .as_str()
                    .strip_prefix(&stem)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
        .map(|(_, e)| e)
        .filter(|e| placed_by(e) == Some(placed) && proven_template(e) == Some(template))
        .max_by_key(|e| e.opened_at)
}

/// Whether the latest verdict of `entry`, the version that serves, with
/// the template `template`, placed by the change `placed`, stands, so that
/// no proof of it runs. A verdict is of this version when it names its
/// template, or names none, as one written before verdicts named theirs: a
/// name its image gives can be had by another form of the image once the
/// first was dropped, and that form's verdict is not this one's. It stands
/// when it proves that placement; or when it names this template and
/// another version of the agent was proven after it, so that this version
/// served before, stopped, and serves new sessions again without a trial.
/// An earlier version back with no verdict of it is proven as the version
/// that serves.
pub fn stands(
    record: &tenir_record::Snapshot,
    cluster: &Name,
    entry: &PlacedAgent,
    template: Option<&str>,
    placed: Option<u64>,
) -> bool {
    let Some(latest) = proof(record, cluster, entry) else {
        return false;
    };
    let named = proven_template(latest);
    if named.is_none_or(|t| Some(t) == template) && proves(latest, placed) {
        return true;
    }
    template.is_some() && named == template && proven_after(record, cluster, entry, latest)
}

/// Whether another version of `entry`'s agent was proven after `proof`, in
/// `cluster`'s changelog: the version `proof` is of stopped serving new
/// sessions since, and serves them again.
pub fn proven_after(
    record: &tenir_record::Snapshot,
    cluster: &Name,
    entry: &PlacedAgent,
    proof: &tenir_record::ChangelogEntry,
) -> bool {
    let own = stem(entry);
    record.changelog.iter().any(|((c, id), e)| {
        c == cluster
            && id.as_str().starts_with("prove-")
            && e.workloads == [entry.workload.clone()]
            && !id
                .as_str()
                .strip_prefix(&own)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            && e.opened_at > proof.opened_at
    })
}

/// When a proof's last step finished, or when it opened.
pub fn finished_at(proof: &tenir_record::ChangelogEntry) -> tenir_record::values::Timestamp {
    proof
        .steps
        .iter()
        .filter_map(|s| s.finished_at)
        .max()
        .unwrap_or(proof.opened_at)
}

/// The number of the change that placed what `proof` proved, as its reason
/// names it.
pub fn placed_by(proof: &tenir_record::ChangelogEntry) -> Option<u64> {
    proof.reason.rsplit_once(PLACED_BY)?.1.parse().ok()
}

/// Whether `proof` counts for the placement by the change `placed`: a
/// proof of an earlier placement of the same image does not. Where the
/// change that placed the entry is not known, any proof of its image does.
pub fn proves(proof: &tenir_record::ChangelogEntry, placed: Option<u64>) -> bool {
    placed.is_none_or(|n| placed_by(proof) == Some(n))
}

/// What the status says of an agent's proof entry.
pub fn proof_words(entry: &tenir_record::ChangelogEntry) -> String {
    let mut words: Vec<String> = entry.steps.iter().map(|s| s.summary.clone()).collect();
    if entry.outcome != Some(tenir_record::changelog::Outcome::Done) {
        use tenir_record::changelog::{CheckResult, StepResult};
        if let Some(check) = entry
            .steps
            .iter()
            .filter(|s| s.result == Some(StepResult::Failed))
            .flat_map(|s| &s.checks)
            .find(|c| c.result == CheckResult::Failed)
        {
            words.push(format!("first failure: {}", check.evidence));
        }
    }
    // A resume check that measured nothing is a check, not a step.
    words.extend(
        entry
            .steps
            .iter()
            .flat_map(|s| &s.checks)
            .filter(|c| {
                c.name == "resume" && c.result == tenir_record::changelog::CheckResult::Unknown
            })
            .map(|c| c.evidence.clone()),
    );
    words.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_trial::classify;

    fn answer(status: u16, said: &str, own: bool, sent_ms: u64, after_ms: u64) -> Answer {
        Answer {
            status,
            after_ms,
            sent_ms,
            said: said.into(),
            door: None,
            class: classify(status, said, None, own),
        }
    }

    const POST: &str = "POST /v1/notes";

    #[test]
    fn only_the_agent_s_own_answer_is_judged_against_the_check() {
        // The agent's own 200 whose body matches passes.
        let own = [answer(200, "noted", true, 0, 40)];
        assert_eq!(
            judge_step(POST, 200, Some("^noted$"), &own, "noted"),
            StepVerdict::Pass
        );
        // Its own other status fails, and says both.
        let StepVerdict::Fail(why) =
            judge_step(POST, 200, None, &[answer(500, "boom", true, 0, 9)], "boom")
        else {
            panic!("a 500 of the agent's fails")
        };
        assert!(
            why.contains("answered 500, and the scenario wants 200: `boom`"),
            "{why}"
        );
        // Its body that does not match fails.
        let StepVerdict::Fail(why) = judge_step(POST, 200, Some("acme"), &own, "noted") else {
            panic!("a body that does not match fails")
        };
        assert!(why.contains("does not match \"acme\""), "{why}");
        // The same 200 without the door's mark is not the agent's: it tells
        // nothing, whatever it says.
        let unmarked = [answer(200, "noted", false, 0, 40)];
        assert!(matches!(
            judge_step(POST, 200, Some("^noted$"), &unmarked, "noted"),
            StepVerdict::Nothing(_)
        ));
        // The driver's refusal tells nothing.
        let driver = [answer(
            403,
            "the team's scenario account calls notes only on the candidate route of a version",
            false,
            0,
            5,
        )];
        let StepVerdict::Nothing(why) = judge_step(POST, 200, None, &driver, &driver[0].said)
        else {
            panic!("the driver's answer tells nothing")
        };
        assert!(
            why.starts_with("POST /v1/notes: the team's session driver answered 403"),
            "{why}"
        );
        // No answer at all tells nothing.
        assert!(matches!(
            judge_step(POST, 200, None, &[], ""),
            StepVerdict::Nothing(_)
        ));
    }

    #[test]
    fn a_crash_fails_a_run_and_a_failed_resume_only_past_the_probe_s_time() {
        let crashed = [answer(503, "the session has crashed", false, 0, 9)];
        assert!(matches!(
            judge_step(POST, 200, None, &crashed, &crashed[0].said),
            StepVerdict::Fail(_)
        ));
        let resuming = answer(503, "actor is still resuming", false, 0, 9_000);
        let soon = [
            resuming.clone(),
            answer(
                500,
                "error resuming actor growth/notes--p1",
                false,
                9_000,
                12_000,
            ),
        ];
        assert!(matches!(
            judge_step(POST, 200, None, &soon, &soon[1].said),
            StepVerdict::Nothing(_)
        ));
        let late = [
            resuming,
            answer(
                500,
                "error resuming actor growth/notes--p1",
                false,
                9_000,
                31_000,
            ),
        ];
        let StepVerdict::NeverCameUp(why) = judge_step(POST, 200, None, &late, &late[1].said)
        else {
            panic!("a session that never came up past the probe's time is run once more")
        };
        assert!(why.contains("never came up"), "{why}");
    }

    /// A scenario's runs stop once its required share can no longer pass,
    /// and its entry and verdict say after how many.
    #[test]
    fn a_scenario_stops_once_its_share_can_no_longer_pass_and_says_so() {
        let got = |runs: &str| ScenarioSeen {
            name: "s0".into(),
            runs: runs.into(),
            why: Vec::new(),
        };
        // 3 of 3 needed: the first failure ends it.
        assert!(share_lost(&got("f"), 3, 3));
        assert!(!share_lost(&got("p"), 3, 3));
        // 4 of 5 needed: one failure may be borne, a second not; a run that
        // told nothing is not a failure.
        assert!(!share_lost(&got("pf"), 5, 4));
        assert!(!share_lost(&got("nf"), 5, 4));
        assert!(share_lost(&got("pff"), 5, 4));
        let p = plan(&[(3, 3)], None);
        let Verdict::Unmet(why) = verdict(&p, &seen(&["f"], None)) else {
            panic!("unmet")
        };
        assert!(why.contains("s0: 0 of 1 runs passed, 3 needed, stopped after 1 of its 3 runs once 3 could no longer pass"), "{why}");
        assert_eq!(stopped_words(&got("ppp"), 3, 3), "");
    }

    /// A run whose session never came up is run once more in a new fresh
    /// session: the second run decides, and only a second session that
    /// never came up fails it.
    #[test]
    fn a_session_that_never_came_up_is_run_once_more_and_fails_only_twice() {
        let first = "POST /notes: the session never came up";
        assert_eq!(again_after(first, ('p', None)), ('p', None));
        let nothing = ('n', Some((1, "the door answered 503".to_owned())));
        assert_eq!(again_after(first, nothing.clone()), nothing);
        let (letter, why) = again_after(
            first,
            ('u', Some((1, "POST /notes: never came up again".into()))),
        );
        assert_eq!(letter, 'f');
        let (step, why) = why.unwrap();
        assert_eq!(step, 1);
        assert!(
            why.contains("never came up again") && why.contains(first),
            "{why}"
        );
        let p = plan(&[(3, 3)], None);
        assert_ne!(p.session_again(0, 1), p.session(0, 1));
        assert!(p.session_again(0, 100).len() <= 64);
    }

    /// A resume is measured only with nothing but "still resuming" before
    /// the agent's own answer; any wait of the platform's leaves it not
    /// measured.
    #[test]
    fn a_resume_is_measured_only_on_a_clean_line() {
        let resuming = |sent, after| answer(503, "actor is still resuming", false, sent, after);
        let own = |sent, after| answer(200, "ok", true, sent, after);
        let clean = resume_from(&[
            resuming(0, 9_000),
            resuming(9_000, 12_000),
            own(12_000, 12_400),
        ]);
        assert_eq!(
            (clean.ms, clean.status, clean.why),
            (Some(12_400), Some(200), None)
        );
        assert_eq!(resume_from(&[own(0, 700)]).ms, Some(700));
        for (what, other) in [
            (
                "no room",
                answer(503, "no worker has room for the session", false, 0, 5_000),
            ),
            (
                "the driver's refusal",
                answer(
                    503,
                    "growth's session driver: try again later",
                    false,
                    0,
                    50,
                ),
            ),
            (
                "the door's refusal",
                Answer {
                    door: Some("budget".into()),
                    ..answer(503, "busy", false, 0, 10)
                },
            ),
            (
                "a reset",
                answer(
                    503,
                    crate::agent_trial::CONNECTION_TERMINATION,
                    false,
                    0,
                    30,
                ),
            ),
            (
                "a request held past its time",
                answer(504, "upstream request timeout", false, 0, 20_000),
            ),
        ] {
            let mut other = other;
            other.class = classify(other.status, &other.said, other.door.as_deref(), false);
            let seen = resume_from(&[resuming(0, 9_000), other, own(29_000, 29_500)]);
            assert_eq!(seen.ms, None, "{what}");
            assert!(seen.why.unwrap().contains("not the resume's"), "{what}");
        }
        let last = resume_from(&[resuming(0, 9_000), resuming(9_000, 18_000)]);
        assert!(last.ms.is_none() && last.why.unwrap().contains("no answer of the agent's own"));
        assert!(resume_from(&[]).ms.is_none());
    }

    /// A request that is not a `GET` is sent again only after an answer
    /// that shows it never reached the agent.
    #[test]
    fn a_request_that_may_have_reached_the_agent_is_not_sent_again() {
        use crate::agent_trial::Next;
        for class in [Class::Resuming, Class::NoRoom, Class::Door, Class::Driver] {
            assert!(
                matches!(next_for(Method::Post, class), Next::Again(_)),
                "{class:?}"
            );
        }
        for class in [
            Class::TimedOut,
            Class::Terminated,
            Class::Envoy,
            Class::Transport,
            Class::Unknown,
            Class::Agent,
            Class::Crashed,
            Class::ResumeFailed,
        ] {
            assert_eq!(next_for(Method::Post, class), Next::Stop, "{class:?}");
            assert_eq!(next_for(Method::Delete, class), Next::Stop, "{class:?}");
        }
        // A GET is asked again as the trial asks its ready path.
        for class in [Class::TimedOut, Class::Terminated, Class::Envoy] {
            assert_eq!(
                next_for(Method::Get, class),
                crate::agent_trial::next(class)
            );
            assert!(
                matches!(next_for(Method::Get, class), Next::Again(_)),
                "{class:?}"
            );
        }
    }

    /// A suspend is asked again only while the driver says another act is
    /// under way.
    #[test]
    fn a_suspend_is_asked_again_only_while_another_act_is_under_way() {
        assert!(suspend_again(503, true));
        assert!(!suspend_again(503, false), "a crashed session");
        for status in [204, 404, 409, 405, 501] {
            assert!(!suspend_again(status, true), "{status}");
        }
    }

    #[test]
    fn a_suspend_passes_on_204_alone_and_a_door_without_it_tells_nothing() {
        assert_eq!(judge_suspend(Some(204), ""), StepVerdict::Pass);
        assert_eq!(
            judge_suspend(Some(501), "not built yet"),
            StepVerdict::Nothing(NO_SUSPEND.into())
        );
        assert!(matches!(
            judge_suspend(Some(403), "no"),
            StepVerdict::Nothing(_)
        ));
        assert!(matches!(judge_suspend(None, ""), StepVerdict::Nothing(_)));
    }

    fn plan(runs: &[(u32, u32)], resume: Option<u64>) -> Plan {
        Plan {
            per: Per::Session,
            tag: "abc".into(),
            answer_seconds: 60,
            within_seconds: 3000,
            scenarios: runs
                .iter()
                .enumerate()
                .map(|(i, (runs, required))| PlanScenario {
                    name: format!("s{i}"),
                    runs: *runs,
                    required: *required,
                    steps: vec![PlanStep::Suspend],
                })
                .collect(),
            open: None,
            resume: resume.map(|ms| ResumePlan {
                ready: "/healthz".into(),
                within_ms: ms,
            }),
        }
    }

    fn seen(runs: &[&str], resume: Option<ResumeSeen>) -> Seen {
        Seen {
            scenarios: runs
                .iter()
                .enumerate()
                .map(|(i, r)| ScenarioSeen {
                    name: format!("s{i}"),
                    runs: (*r).into(),
                    why: r
                        .chars()
                        .enumerate()
                        .filter(|(_, c)| *c != 'p')
                        .map(|(n, c)| RunWhy {
                            run: n as u32 + 1,
                            step: 1,
                            why: if c == 'n' {
                                NO_SUSPEND.into()
                            } else {
                                "answered 500".into()
                            },
                        })
                        .collect(),
                })
                .collect(),
            resume,
            ..Seen::default()
        }
    }

    #[test]
    fn a_proof_keeps_on_the_required_share_and_runs_that_tell_nothing_decide_nothing() {
        let p = plan(&[(5, 4)], None);
        assert_eq!(verdict(&p, &seen(&["ppppf"], None)), Verdict::Kept);
        let Verdict::Unmet(why) = verdict(&p, &seen(&["pppff"], None)) else {
            panic!("two failures of five, four needed, is unmet")
        };
        assert!(
            why.contains("s0: 3 of 5 runs passed, 4 needed (run 4, step 1: answered 500)"),
            "{why}"
        );
        // Three passed and two told nothing: could go either way.
        let Verdict::TellsNothing(why) = verdict(&p, &seen(&["pppnn"], None)) else {
            panic!("undecided")
        };
        assert!(
            why.contains("2 told nothing") && why.contains("501"),
            "{why}"
        );
        // Every run told nothing: no verdict.
        assert!(matches!(
            verdict(&p, &seen(&["nnnnn"], None)),
            Verdict::TellsNothing(_)
        ));
        // Two told nothing and two failed: four can no longer pass.
        assert!(matches!(
            verdict(&p, &seen(&["pnnff"], None)),
            Verdict::Unmet(_)
        ));
        // A line that misses a scenario tells nothing.
        assert!(matches!(
            verdict(&p, &Seen::default()),
            Verdict::TellsNothing(_)
        ));
    }

    #[test]
    fn a_resume_over_resume_within_fails_and_one_not_measured_does_not() {
        let p = plan(&[(1, 1)], Some(5_000));
        let measured = |ms| ResumeSeen {
            ms: Some(ms),
            status: Some(200),
            why: None,
        };
        assert_eq!(
            verdict(&p, &seen(&["p"], Some(measured(1_200)))),
            Verdict::Kept
        );
        let Verdict::Unmet(why) = verdict(&p, &seen(&["p"], Some(measured(7_300)))) else {
            panic!("a resume over its time is unmet")
        };
        assert!(
            why.contains("answered 7.3 s after a suspend, over its resumeWithin of 5.0 s"),
            "{why}"
        );
        let not = ResumeSeen {
            ms: None,
            status: None,
            why: Some(NO_SUSPEND.into()),
        };
        assert_eq!(verdict(&p, &seen(&["p"], Some(not.clone()))), Verdict::Kept);
        assert!(resume_words(Some(&not), &p).starts_with("resume: not measured, since"));
    }

    #[test]
    fn the_line_fits_the_termination_message_and_keeps_every_run_s_letter() {
        let runs: String = "pf".repeat(50);
        let mut s = seen(&[&runs, &runs, &runs], None);
        for scenario in &mut s.scenarios {
            for w in &mut scenario.why {
                w.why = "x".repeat(WHY_CHARS_MAX);
            }
        }
        assert!(line(&s).len() > TERMINATION_BYTES_MAX);
        let fitted = line_within(&s);
        assert!(fitted.len() <= TERMINATION_BYTES_MAX, "{}", fitted.len());
        let back = read(&fitted).unwrap();
        assert!(back.cut);
        assert_eq!(back.scenarios.len(), 3);
        assert!(back.scenarios.iter().all(|s| s.runs == runs));
        // A small one is not cut.
        let small = seen(&["ppf"], None);
        assert_eq!(read(&line_within(&small)).unwrap(), small);
        // Letters that cannot fit at all tell nothing, and say why.
        let hundred = "p".repeat(100);
        let huge = seen(&[hundred.as_str(); 60], None);
        let back = read(&line_within(&huge)).unwrap();
        assert!(back.scenarios.is_empty());
        assert!(back.error.unwrap().contains("do not fit"));
        // Nothing else reads as a line.
        assert_eq!(read("noise\ntenir-agent-proof: {"), None);
    }

    /// Every entry a proof writes is one the record takes: kept, unmet,
    /// with a scenario undecided beside a failed one, and with its resume
    /// measured or not.
    #[test]
    fn every_proof_s_entry_is_a_valid_changelog_entry() {
        use tenir_record::Validate;
        let charter: tenir_record::Charter = tenir_record::from_yaml(include_str!(
            "../../../fixtures/records/trees/agents-placed/charter/lab.yaml"
        ))
        .unwrap();
        let file: tenir_record::workload::Workload = tenir_record::from_yaml(include_str!(
            "../../../fixtures/records/trees/agents-placed/workloads/growth/notes/workload.yaml"
        ))
        .unwrap();
        let w = WorkloadRef::parse("growth/notes").unwrap();
        let entry = PlacedAgent::of(&w, &file, None).unwrap();
        let at = tenir_record::values::Timestamp::parse("2026-12-15T09:00:00Z").unwrap();
        let measured = Some(ResumeSeen {
            ms: Some(900),
            status: Some(200),
            why: None,
        });
        let not = Some(ResumeSeen {
            why: Some(NO_SUSPEND.into()),
            ..ResumeSeen::default()
        });
        for (runs, resume, kept) in [
            (vec!["ppppp"], measured.clone(), true),
            (vec!["ppppp"], not.clone(), true),
            (vec!["pppff"], measured.clone(), false),
            (vec!["fffff", "ppnnn"], not, false),
            (
                vec!["ppppp"],
                Some(ResumeSeen {
                    ms: Some(9_000),
                    status: Some(200),
                    why: None,
                }),
                false,
            ),
        ] {
            let p = plan(&vec![(5, 4); runs.len()], Some(5_000));
            let seen = seen(&runs, resume);
            let proof = evidence(&entry, Some(12), &charter, &p, &seen, at, at);
            assert_eq!(proof.validate(), Vec::new(), "{runs:?}");
            assert_eq!(
                proof.outcome == Some(tenir_record::changelog::Outcome::Done),
                kept,
                "{runs:?}"
            );
            assert_eq!(placed_by(&proof), Some(12));
            assert!(proves(&proof, Some(12)) && !proves(&proof, Some(13)) && proves(&proof, None));
        }
    }

    /// A version its image names keeps the stem it always had. A version
    /// that names itself, such as a resize, which keeps the image of the
    /// version it resizes, has a stem of its own, which neither stem begins
    /// the other's: the proof of the one is never read as the other's.
    /// Fails when the stem comes from the image alone.
    #[test]
    fn a_resize_is_proven_under_a_stem_of_its_own() {
        let (first, dir) = notes_entry(|t| t.to_owned());
        let resized = notes_entry(|t| t.replace("memory: 512Mi", "memory: 384Mi")).1;
        let w = first.workload.clone();
        let serving = first
            .beside(&w, &resized.workload)
            .unwrap()
            .switched()
            .unwrap()
            .unwrap();
        assert!(serving.version.is_some(), "a resize names itself");
        assert_eq!(stem(&first), "prove-growth-notes-7a1c3e5f90b2");
        let (old, new) = (stem(&first), stem(&serving));
        assert_ne!(old, new);
        assert!(!new.starts_with(&format!("{old}-")) && !old.starts_with(&format!("{new}-")));
        assert!(version_tag(&serving).is_some_and(|t| !t.contains('-')));
        let _ = dir;
    }

    /// The fixture's notes, placed as accepted, with `edit` made to its file.
    fn notes_entry(edit: impl Fn(&str) -> String) -> (PlacedAgent, WorkloadDir) {
        let text = edit(include_str!(
            "../../../fixtures/records/trees/agents-placed/workloads/growth/notes/workload.yaml"
        ));
        let file: tenir_record::workload::Workload = tenir_record::from_yaml(&text).unwrap();
        let w = WorkloadRef::parse("growth/notes").unwrap();
        let entry = PlacedAgent::of(&w, &file, None).unwrap();
        let scenario: Scenario = tenir_record::from_yaml(
            "kind: Scenario\nversion: v1alpha1\ngoal: Keep a note\nruns: 2\nrequest: { method: POST, path: /notes, body: hi }\ncheck: { answer: { status: 201 } }\n",
        )
        .unwrap();
        let dir = WorkloadDir {
            workload: file,
            scenarios: [(Name::new("keep").unwrap(), scenario)].into(),
        };
        (entry, dir)
    }

    /// The steps of the design's own example: a request, a suspend, and a
    /// request.
    fn request_suspend_request() -> Vec<PlanStep> {
        let request = |method| PlanStep::Request {
            method,
            path: "/x".into(),
            body: None,
            status: 200,
            pattern: None,
        };
        vec![
            request(Method::Post),
            PlanStep::Suspend,
            request(Method::Get),
        ]
    }

    /// A run's time is counted as each of its requests meets the session: a
    /// start for its opening and after a suspend, the answer time alone for
    /// a session that runs. The design's own example, 5 runs of request,
    /// suspend and request, and a scenario of 3 runs of 3 requests fit at
    /// the session driver's default answer time; a plan that cannot fit is
    /// refused, in words that say the count.
    #[test]
    fn a_run_s_time_is_counted_as_its_requests_meet_the_session_and_a_plan_that_cannot_fit_is_refused()
     {
        let budget = JOB_DEADLINE_SECONDS - PRINT_MARGIN_SECONDS;
        let answer = tenir_record::agent::ANSWER_LIMIT_SECONDS;
        // Opened with the ready path: running, suspend, after the suspend.
        let design = request_suspend_request();
        assert_eq!(
            reaches_of(&design, true),
            [Some(Reach::Running), None, Some(Reach::AfterSuspend)]
        );
        assert_eq!(run_worst(&design, answer, true), 90 + 310 + 60 + 355 + 30);
        assert_eq!(resume_worst(answer), 90 + 60 + 355 + 30);
        assert_eq!(5 * 845 + 535, 4760);
        assert!(5 * run_worst(&design, answer, true) + resume_worst(answer) <= budget);
        let three = vec![request_suspend_request()[0].clone(); 3];
        assert_eq!(run_worst(&three, answer, true), 90 + 3 * 310 + 30);
        assert_eq!(3 * 1050 + 535, 3685);
        assert!(3 * run_worst(&three, answer, true) + resume_worst(answer) <= budget);
        // Without a ready path, a run's first request meets a fresh session.
        assert_eq!(reaches_of(&three, false)[0], Some(Reach::Fresh));
        // At the driver's 5 minutes, 40 runs of one request do not fit.
        let (entry, mut dir) = notes_entry(|t| t.replace("  answerWithin: 1m\n", ""));
        for s in dir.scenarios.values_mut() {
            s.runs = Some(40);
        }
        let why = super::plan(&entry, &dir, "t").unwrap_err();
        assert!(why.starts_with(DOES_NOT_FIT), "{why}");
        assert!(
            why.contains("may take up to") && why.contains("any other request 310 s"),
            "{why}"
        );
        let most = (budget - resume_worst(answer))
            / run_worst(
                &dir.scenarios
                    .values()
                    .next()
                    .map(|s| steps(&Name::new("keep").unwrap(), s).unwrap())
                    .unwrap(),
                answer,
                true,
            );
        assert!(
            why.contains(&format!("at most {most} runs in all at this answerWithin")),
            "{why}"
        );
        assert!(
            why.contains("or an answerWithin of its own of at most"),
            "{why}"
        );
    }

    /// A session that does not come up at a run's start is run once more;
    /// one that does not come back after a suspend fails the run.
    #[test]
    fn only_a_run_s_start_is_run_once_more_and_a_session_that_does_not_come_back_fails_it() {
        assert_eq!(not_up(true, "never came up".into()).0, 'u');
        let (letter, why) = not_up(false, "never came up".into());
        assert_eq!(letter, 'f');
        assert!(why.contains("did not come back after the suspend"), "{why}");
    }

    /// Each run opens its session with the agent's ready path, counted in
    /// its time.
    #[test]
    fn each_run_opens_its_session_with_the_ready_path() {
        let (entry, dir) = notes_entry(str::to_owned);
        let p = super::plan(&entry, &dir, "t").unwrap();
        assert_eq!(p.open.as_deref(), Some("/healthz"));
        let steps = &p.scenarios[0].steps;
        assert_eq!(
            run_worst(steps, 60, true) - run_worst(steps, 60, false),
            request_worst(Reach::Open, 60)
                - (request_worst(Reach::Fresh, 60) - request_worst(Reach::Running, 60))
        );
    }

    /// A proof of an agent per tenant names a fresh tenant for each run, in
    /// `Tenir-Tenant`, and is made whatever its runs against `sessions.max`:
    /// the Job ends each run's tenant, which the session driver does on the
    /// candidate route, so its candidate sessions never reach their cap.
    #[test]
    fn a_proof_of_an_agent_per_tenant_with_more_runs_than_its_sessions_is_made() {
        let (entry, mut dir) = notes_entry(|t| {
            t.replace("per: session", "per: tenant").replace(
                "sessions: { max: 50, expireAfter: 7d }",
                "sessions: { max: 2, expireAfter: 7d }",
            )
        });
        for s in dir.scenarios.values_mut() {
            s.runs = Some(5);
        }
        assert_eq!(entry.serve.per, Per::Tenant);
        let p = super::plan(&entry, &dir, "t").unwrap();
        assert_eq!(p.header(), "tenir-tenant");
        assert_eq!(p.scenarios[0].runs, 5);
        let names: std::collections::BTreeSet<String> = (1..=5).map(|r| p.session(0, r)).collect();
        assert_eq!(names.len(), 5, "a fresh tenant for each run");
    }

    /// An agent without its own answerWithin is given the session driver's.
    #[test]
    fn the_answer_time_defaults_to_the_driver_s() {
        let (entry, dir) = notes_entry(|t| t.replace("  answerWithin: 1m\n", ""));
        assert_eq!(
            super::plan(&entry, &dir, "t").unwrap().answer_seconds,
            tenir_record::agent::ANSWER_LIMIT_SECONDS
        );
        let (entry, dir) = notes_entry(str::to_owned);
        assert_eq!(super::plan(&entry, &dir, "t").unwrap().answer_seconds, 60);
    }

    /// What the agent said goes through the secret filter whole, before it
    /// is cut: a key that the cut would end short is still hidden.
    #[test]
    fn the_secret_filter_runs_on_the_whole_answer_before_it_is_cut() {
        let key = "sk-ant-api03-Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5kM8pR1tX4zB7";
        let body = format!(
            "{}ANTHROPIC_API_KEY={key}",
            "x".repeat(QUOTED_CHARS_MAX - 30)
        );
        let StepVerdict::Fail(why) =
            judge_step(POST, 200, None, &[answer(500, &body, true, 0, 9)], &body)
        else {
            panic!("a 500 of the agent's fails")
        };
        assert!(!why.contains("sk-ant-api03"), "{why}");
        assert!(!why.contains(&key[..20]), "{why}");
    }

    /// A line read back passes what the agent said through the secret
    /// filter, and a run numbered 0 is read without a fault.
    #[test]
    fn a_line_read_back_hides_a_secret_and_takes_a_run_0() {
        let mut s = seen(&["pfn"], None);
        s.scenarios[0].why[0].why = "answered 500: ANTHROPIC_API_KEY=sk-ant-api03-Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5kM8pR1tX4zB7".into();
        s.scenarios[0].why[1].run = 0;
        let back = read(&line(&s)).unwrap();
        assert!(
            !back.scenarios[0].why[0].why.contains("Kx9mP2nQ8rT4"),
            "{back:?}"
        );
        assert!(matches!(
            verdict(&plan(&[(3, 3)], None), &back),
            Verdict::Unmet(_)
        ));
    }

    #[test]
    fn the_keeper_s_own_proof_job_runs_as_the_scenario_account_on_the_candidate_route() {
        use tenir_packs::render::session_driver as sd;
        let workload = WorkloadRef::parse("growth/notes").unwrap();
        let version = Name::new("v4be1a3c5").unwrap();
        let p = plan(&[(3, 3)], Some(5_000));
        let job = serde_json::to_value(job(&ProofJob {
            workload: &workload,
            tenir_image: "ghcr.io/tenir-dev/tenir:0.8.2",
            version: &version,
            plan: &p,
        }))
        .unwrap();
        let spec = &job["spec"];
        let pod = &spec["template"]["spec"];
        assert_eq!(
            pod["serviceAccountName"],
            tenir_record::agent::SCENARIO_ACCOUNT
        );
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(spec["backoffLimit"], 0);
        assert_eq!(
            spec["activeDeadlineSeconds"].as_u64().unwrap(),
            sd::PROOF_DEADLINE_SECONDS
        );
        assert_eq!(job["metadata"]["namespace"], "tenir-runs-growth");
        let labels = &job["metadata"]["labels"];
        assert_eq!(labels[sd::PROOF_JOB_LABEL.0], sd::PROOF_JOB_LABEL.1);
        assert_eq!(labels[sd::PROOF_AGENT_LABEL], "notes");
        assert_eq!(labels[sd::PROOF_VERSION_LABEL], "v4be1a3c5");
        assert_eq!(labels.as_object().unwrap().len(), 5);
        assert_eq!(spec["template"]["metadata"]["labels"], *labels);
        let args: Vec<&str> = pod["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(
            [args[0], args[1], args[3]],
            ["agent-proof", "--url", "--plan"]
        );
        let url = regex::Regex::new(&sd::trial_url_pattern(&workload.team)).unwrap();
        assert!(url.is_match(args[2]), "{}", args[2]);
        assert!(
            args[2].ends_with("/growth/notes/_candidate/v4be1a3c5"),
            "{}",
            args[2]
        );
        assert_eq!(serde_json::from_str::<Plan>(args[4]).unwrap(), p);
        assert!(args[4].chars().count() <= sd::PROOF_PLAN_CHARS_MAX);
        let token = &pod["volumes"][0]["projected"]["sources"][0]["serviceAccountToken"];
        assert_eq!(token["audience"], tenir_packs::render::door::AUDIENCE);
        assert!(pod["containers"][0].get("env").is_none());
        assert!(pod["containers"][0].get("command").is_none());
    }

    /// A proof of a version placed beside names the change that placed it
    /// and the template it ran on, and counts for both alone; a serving
    /// version's proof names no template. Fails when a proof of another
    /// template or another placement is taken for the version's.
    #[test]
    fn a_proof_beside_counts_for_its_placement_and_its_template_alone() {
        let charter: tenir_record::Charter = tenir_record::from_yaml(include_str!(
            "../../../fixtures/records/trees/agents-placed/charter/lab.yaml"
        ))
        .unwrap();
        let (entry, _) = notes_entry(|t| t.to_owned());
        let at = tenir_record::values::Timestamp::parse("2026-12-15T09:00:00Z").unwrap();
        let p = plan(&[(5, 4)], None);
        let mut proof = evidence(
            &entry,
            Some(12),
            &charter,
            &p,
            &seen(&["ppppp"], None),
            at,
            at,
        );
        assert_eq!(proven_template(&proof), None);
        // A serving version's proof names its template too, placed by a
        // known change or not.
        for placed in [Some(12), None] {
            let mut serving = proof.clone();
            serving.reason = serving_reason(&entry, "growth-notes-abc123", placed);
            assert_eq!(proven_template(&serving), Some("growth-notes-abc123"));
            assert_eq!(placed_by(&serving), placed);
        }
        proof.reason = beside_reason(&entry, "growth-notes-abc123", 12);
        assert_eq!(placed_by(&proof), Some(12));
        assert_eq!(proven_template(&proof), Some("growth-notes-abc123"));
        let cluster = Name::new("lab").unwrap();
        let mut record = tenir_record::Snapshot::default();
        record.changelog.insert(
            (
                cluster.clone(),
                tenir_record::Id::new(format!("{}-1", stem(&entry))).unwrap(),
            ),
            proof,
        );
        assert!(proof_beside(&record, &cluster, &entry, 12, "growth-notes-abc123").is_some());
        assert!(proof_beside(&record, &cluster, &entry, 13, "growth-notes-abc123").is_none());
        assert!(proof_beside(&record, &cluster, &entry, 12, "growth-notes-def456").is_none());
    }

    /// A verdict of another form under the same name, which the image gives
    /// both, does not stand for a version back: only one that names the
    /// template it serves with, and after which another version was proven.
    /// Fails when any verdict under the stem stands.
    #[test]
    fn a_version_back_stands_on_a_verdict_of_its_own_template_alone() {
        let charter: tenir_record::Charter = tenir_record::from_yaml(include_str!(
            "../../../fixtures/records/trees/agents-placed/charter/lab.yaml"
        ))
        .unwrap();
        let (entry, _) = notes_entry(|t| t.to_owned());
        let (other, _) = notes_entry(|t| t.replace("sha256:7a1c", "sha256:8b2d"));
        let cluster = Name::new("lab").unwrap();
        let at = |s: &str| tenir_record::values::Timestamp::parse(s).unwrap();
        let verdict = |of: &PlacedAgent, template: &str, placed: u64, when: &str| {
            let p = plan(&[(5, 4)], None);
            let mut v = evidence(
                of,
                Some(placed),
                &charter,
                &p,
                &seen(&["ppppp"], None),
                at(when),
                at(when),
            );
            v.reason = serving_reason(of, template, Some(placed));
            v
        };
        let mut record = tenir_record::Snapshot::default();
        let add = |record: &mut tenir_record::Snapshot,
                   of: &PlacedAgent,
                   v: tenir_record::ChangelogEntry| {
            let n = record.changelog.len();
            record.changelog.insert(
                (
                    cluster.clone(),
                    tenir_record::Id::new(format!("{}-{n}", stem(of))).unwrap(),
                ),
                v,
            );
        };
        add(
            &mut record,
            &entry,
            verdict(&entry, "notes-aaaa", 1, "2026-12-15T09:00:00Z"),
        );
        // Placed back by another change than the one its verdict names.
        assert!(!stands(
            &record,
            &cluster,
            &entry,
            Some("notes-aaaa"),
            Some(7)
        ));
        add(
            &mut record,
            &other,
            verdict(&other, "notes-bbbb", 2, "2026-12-15T10:00:00Z"),
        );
        assert!(stands(
            &record,
            &cluster,
            &entry,
            Some("notes-aaaa"),
            Some(7)
        ));
        // Another form under the same name: no verdict of it.
        assert!(!stands(
            &record,
            &cluster,
            &entry,
            Some("notes-cccc"),
            Some(7)
        ));
        assert!(!stands(&record, &cluster, &entry, Some("notes-cccc"), None));
        // Its own placement, its own template.
        assert!(stands(
            &record,
            &cluster,
            &entry,
            Some("notes-aaaa"),
            Some(1)
        ));
    }

    /// The guard on the keeper's Jobs in a team's runs namespace admits the
    /// proof's Job of a version placed beside the one that serves as it
    /// does a serving version's: its candidate route matches the guard's
    /// URL, and its version label the guard's label rule, for a resize's
    /// name, the longest a version gets, with its six hex digits after a
    /// dash. Fails when either rule holds a next version's name out.
    #[test]
    fn the_guard_admits_the_proof_job_of_a_version_placed_beside() {
        use tenir_packs::render::session_driver as sd;
        let (first, _) = notes_entry(|t| t.to_owned());
        let resized = notes_entry(|t| t.replace("memory: 512Mi", "memory: 384Mi")).1;
        let w = first.workload.clone();
        let beside = first.beside(&w, &resized.workload).unwrap();
        let next = beside.next.as_deref().unwrap();
        let version = next.version_name().unwrap();
        assert!(version.as_str().contains('-'), "{version}");
        let p = plan(&[(3, 3)], Some(5_000));
        let job = serde_json::to_value(job(&ProofJob {
            workload: &w,
            tenir_image: "ghcr.io/tenir-dev/tenir:0.8.2",
            version: &version,
            plan: &p,
        }))
        .unwrap();
        let url = job["spec"]["template"]["spec"]["containers"][0]["args"][2]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            regex::Regex::new(&sd::trial_url_pattern(&w.team))
                .unwrap()
                .is_match(&url),
            "{url}"
        );
        assert!(url.ends_with(&format!("/_candidate/{version}")), "{url}");
        let rules = sd::trial_rules(
            &w.team,
            &sd::On {
                tenir_image: "ghcr.io/tenir-dev/tenir:0.8.2",
                substrate_namespace: "ate-system",
                pull_secret: None,
                keeper_namespace: "tenir-system",
                pool_namespace: "tenir-workers",
            },
        );
        let label = "^[a-z0-9]([-a-z0-9]*[a-z0-9])?$";
        let rule = format!("labels['{}'].matches('{label}')", sd::PROOF_VERSION_LABEL);
        assert!(
            rules.iter().any(|(r, _)| r.contains(&rule)),
            "the guard's label rule changed: look at it again"
        );
        let labels = &job["metadata"]["labels"];
        let named = labels[sd::PROOF_VERSION_LABEL].as_str().unwrap();
        assert_eq!(named, version.as_str());
        assert!(
            regex::Regex::new(label).unwrap().is_match(named) && named.len() <= 63,
            "{named}"
        );
    }

    #[test]
    fn each_run_s_session_is_its_own_and_fresh_for_each_proof() {
        let p = plan(&[(3, 3), (2, 2)], Some(5_000));
        let mut names: Vec<String> = (0..2)
            .flat_map(|s| (1..=3).map(move |r| (s, r)))
            .map(|(s, r)| p.session(s, r))
            .collect();
        names.push(p.resume_session());
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len());
        assert!(names.iter().all(|n| n.len() <= 64
            && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')));
        let mut other = p.clone();
        other.tag = tag("2026-12-15T10:00:00Z".parse().unwrap());
        assert_ne!(other.session(0, 1), p.session(0, 1));
        assert_eq!(
            other.key(&Name::new("v1").unwrap(), "t"),
            p.key(&Name::new("v1").unwrap(), "t")
        );
        assert_ne!(
            p.key(&Name::new("v2").unwrap(), "t"),
            p.key(&Name::new("v1").unwrap(), "t")
        );
        assert_eq!(p.sessions(), 6);
    }
}
