// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir agent-proof`: the proof of a placed agent, run by the keeper's
//! Job in the team's runs namespace as the team's scenario account, which
//! holds no right in Kubernetes and which the session driver admits on the
//! candidate route alone. It calls the door as any caller does, on the
//! candidate route of the version under proof, with the pod's projected
//! token for the door's audience, and the door's certificate is checked
//! against the cluster's trust bundle.
//!
//! For each run of each scenario of its plan
//! ([`tenir_keeper::agent_proof::Plan`]), in turn, it names a session of its
//! own and sends the run's steps to it in order: a request, asked again
//! while Agent Substrate's router says the session is still resuming, or the
//! door, the session driver or a pool with no room answers in the agent's
//! stead, as the trial's Job asks; or a suspend, `POST
//! …/_tenir/suspend`. Each step is judged as it comes
//! ([`tenir_keeper::agent_proof::judge_step`],
//! [`tenir_keeper::agent_proof::judge_suspend`]), and a run stops at its
//! first step that does not pass. Then it ends the session with `DELETE`
//! on its `_tenir/session` path, the tenant's for an agent per tenant: on
//! the candidate route the session driver ends a tenant the scenario account
//! named. Last, the resume check:
//! a fresh session's ready path, a suspend, and the ready path again, timed
//! from its sending to the agent's answer.
//!
//! It prints one line, [`tenir_keeper::agent_proof::line_within`], to its
//! output and to its container's termination message, and exits 0 whatever
//! the agent answered: what the runs mean is the keeper's to say. It follows
//! no redirect and uses no proxy, and the token goes to the door alone. It
//! starts no run once its plan's time is up; such runs tell nothing.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use reqwest::Url;
use reqwest::header::AUTHORIZATION;
use tenir_keeper::agent_proof::{
    self, BODY_BYTES_MAX, Plan, PlanStep, Reach, ResumeSeen, RunWhy, ScenarioSeen, Seen,
    StepVerdict,
};
use tenir_keeper::agent_trial::{Class, Next};
use tenir_record::scenario::Method;

use super::agent_trial::{Asked, ask_until_each, body_within, chain, client_from, token_from};

/// The door's own refusals carry it.
const REFUSAL_HEADER: &str = tenir_packs::render::door::REFUSAL_HEADER;
/// The door's mark of an agent's own answer on a candidate route.
const AGENT_ANSWER_HEADER: &str = tenir_packs::render::door::AGENT_ANSWER_HEADER;
/// Where Kubernetes takes a container's termination message from.
const TERMINATION_LOG: &str = "/dev/termination-log";

#[derive(Debug, Clone, clap::Args)]
pub struct AgentProof {
    /// The version's candidate route on the door:
    /// `https://agents.tenir-door.svc/<team>/<agent>/_candidate/<version>`.
    #[arg(long)]
    pub url: String,
    /// The proof's plan, as the keeper writes it: JSON.
    #[arg(long)]
    pub plan: String,
    /// The pod's projected token for the door's audience.
    #[arg(long, default_value = "/var/run/secrets/tenir-door/token")]
    pub token_file: PathBuf,
    /// The trust bundle that the door's certificate is checked against.
    #[arg(long, default_value = "/run/tenir-door-ca/ca.crt")]
    pub ca_file: PathBuf,
}

pub fn run(args: &AgentProof) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let seen = runtime.block_on(proof(args));
    let line = agent_proof::line_within(&seen);
    let _ = std::fs::write(TERMINATION_LOG, &line);
    println!("{line}");
    Ok(ExitCode::SUCCESS)
}

/// The door as the Job calls it: the client, the candidate route, and the
/// header that names a session.
struct Door {
    client: reqwest::Client,
    base: Url,
    token_file: PathBuf,
    header: &'static str,
    /// The first end of a session not taken, to be said once.
    odd_end: std::sync::Mutex<Option<String>>,
}

impl Door {
    /// The address of `path` on the candidate route, which must stay under
    /// it.
    fn url(&self, path: &str) -> Result<Url, String> {
        if !path.starts_with('/') {
            return Err(format!("{path:?}: a path starts with /"));
        }
        tenir_record::agent::UrlPath::parse(path).map_err(|e| format!("{path:?}: {e}"))?;
        let url = Url::parse(&format!("{}{path}", self.base))
            .map_err(|e| format!("{path:?}: not a path: {e}"))?;
        let under = format!("{}/", self.base.path().trim_end_matches('/'));
        if url.scheme() != "https"
            || url.host_str() != self.base.host_str()
            || !url.path().starts_with(&under)
        {
            return Err(format!(
                "the proof's requests stay under {under} on the door, and {path:?} does not"
            ));
        }
        Ok(url)
    }

    /// The token, read again for each request: the kubelet renews it.
    fn token(&self) -> Result<reqwest::header::HeaderValue, String> {
        token_from(&self.token_file)
    }

    /// Asks `method` of `path` with `body` in the session `session`, again
    /// while the session is not yet the agent's to answer, for as long as
    /// what the request meets, `reach`, gives it at the agent's answer time
    /// of `answer` seconds ([`agent_proof::window`]), each request given
    /// `each`.
    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &self,
        session: &str,
        method: Method,
        path: &str,
        body: Option<&str>,
        reach: Reach,
        answer: u64,
        each: Duration,
    ) -> Result<super::agent_trial::Asking, String> {
        let url = self.url(path)?;
        let token = self.token()?;
        let next = next_of(method);
        let method = match method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let (before, after) = agent_proof::window(reach, answer);
        let (before, after) = (Duration::from_secs(before), Duration::from_secs(after));
        Ok(ask_until_each(before, after, each, next, |timeout| {
            let mut request = self
                .client
                .request(method.clone(), url.clone())
                .header(AUTHORIZATION, token.clone())
                .header(self.header, session)
                .timeout(timeout);
            if let Some(body) = body {
                request = request.body(body.to_owned());
            }
            async move {
                match request.send().await {
                    Ok(answer) => {
                        let at = tokio::time::Instant::now();
                        let status = answer.status().as_u16();
                        let door = answer
                            .headers()
                            .get(REFUSAL_HEADER)
                            .and_then(|v| v.to_str().ok())
                            .map(|v| v.chars().take(40).collect::<String>());
                        let own = answer.headers().get(AGENT_ANSWER_HEADER).is_some_and(|v| {
                            !v.is_empty() && v.as_bytes().iter().all(u8::is_ascii_digit)
                        });
                        Asked::Answer {
                            status,
                            said: body_within(answer, BODY_BYTES_MAX).await,
                            door,
                            own,
                            at,
                        }
                    }
                    Err(e) if e.is_timeout() => Asked::TimedOut,
                    Err(e) => {
                        Asked::Failed(format!("asking the door: {}", chain(&e.without_url())))
                    }
                }
            }
        })
        .await)
    }

    /// Suspends `session`: the status of the answer and its words, or none
    /// when no answer came. Asked again, within
    /// [`agent_proof::SUSPEND_WITHIN_SECONDS`], while the session driver
    /// answers that another act on the session is under way
    /// ([`agent_proof::suspend_again`]).
    async fn suspend(&self, session: &str) -> (Option<u16>, String) {
        let Ok(url) = self.url("/_tenir/suspend") else {
            return (None, String::new());
        };
        let end =
            tokio::time::Instant::now() + Duration::from_secs(agent_proof::SUSPEND_WITHIN_SECONDS);
        loop {
            let Ok(token) = self.token() else {
                return (None, String::new());
            };
            let left = end.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return (None, "no answer within the suspend's time".into());
            }
            match self
                .client
                .post(url.clone())
                .header(AUTHORIZATION, token)
                .header(self.header, session)
                .timeout(left)
                .send()
                .await
            {
                Ok(answer) => {
                    let status = answer.status().as_u16();
                    let retry = answer.headers().get(reqwest::header::RETRY_AFTER).is_some();
                    let said = body_within(answer, 4096).await;
                    if agent_proof::suspend_again(status, retry) {
                        tokio::time::sleep(Duration::from_secs(2).min(left)).await;
                        continue;
                    }
                    return (Some(status), said);
                }
                Err(e) => return (None, chain(&e.without_url())),
            }
        }
    }

    /// Ends `session`, or the tenant of that name for an agent per tenant:
    /// on the candidate route the session driver ends a tenant the scenario
    /// account named, so that a proof's runs never reach the cap of its
    /// candidate sessions.
    ///
    /// The first end answered other than 204, or 404 for a session that
    /// was never opened, is kept to be said once in the proof's result: it
    /// tells nothing of the runs.
    async fn end(&self, session: &str) {
        let (Ok(url), Ok(token)) = (self.url("/_tenir/session"), self.token()) else {
            return;
        };
        let odd = match self
            .client
            .delete(url)
            .header(AUTHORIZATION, token)
            .header(self.header, session)
            .timeout(Duration::from_secs(agent_proof::END_WITHIN_SECONDS))
            .send()
            .await
        {
            Ok(answer) if matches!(answer.status().as_u16(), 204 | 404) => None,
            Ok(answer) => {
                let status = answer.status().as_u16();
                Some(format!(
                    "the end of the session {session} was answered {status}: {}",
                    body_within(answer, 4096).await.trim()
                ))
            }
            Err(e) => Some(format!(
                "the end of the session {session} got no answer: {}",
                chain(&e.without_url())
            )),
        };
        if let (Some(odd), Ok(mut first)) = (odd, self.odd_end.lock())
            && first.is_none()
        {
            *first = Some(odd);
        }
    }
}

async fn proof(args: &AgentProof) -> Seen {
    let started = tokio::time::Instant::now();
    let mut seen = Seen::default();
    let plan: Plan = match serde_json::from_str(&args.plan) {
        Ok(plan) => plan,
        Err(e) => {
            seen.error = Some(format!("--plan: not a proof's plan: {e}"));
            return seen;
        }
    };
    let door = match door(args, &plan) {
        Ok(door) => door,
        Err(e) => {
            seen.error = Some(e);
            return seen;
        }
    };
    let end_at = started + Duration::from_secs(plan.within_seconds);
    let answer = plan.answer_seconds;
    // Each request is given its answer's time.
    let each = (Duration::from_secs(answer) + Duration::from_secs(5)).max(Duration::from_secs(20));
    let open = plan.open.as_deref();
    for (index, scenario) in plan.scenarios.iter().enumerate() {
        let mut got = ScenarioSeen {
            name: scenario.name.clone(),
            ..ScenarioSeen::default()
        };
        for run in 1..=scenario.runs {
            // A run starts only when its worst fits before the Job's end.
            let worst = agent_proof::run_worst(&scenario.steps, answer, open.is_some());
            if !fits(end_at, worst) {
                got.runs.push('n');
                got.why.push(RunWhy {
                    run,
                    step: 1,
                    why: format!(
                        "not run: its worst, {worst} s, does not fit in what is left of the proof's time"
                    ),
                });
                continue;
            }
            let session = plan.session(index, run);
            let (mut letter, mut why) =
                one_run(&door, &session, open, &scenario.steps, answer, each).await;
            door.end(&session).await;
            // A session that never came up at the run's start may only have
            // waited for its worker to pull the image: the run goes once
            // more, in a new fresh session, and the second decides.
            if letter == 'u' && !fits(end_at, worst) {
                letter = 'n';
                if let Some((_, why)) = why.as_mut() {
                    *why = format!(
                        "{why}; what is left of the proof's time does not fit the run once more"
                    );
                }
            }
            if letter == 'u' {
                let first = why.as_ref().map(|(_, w)| w.clone()).unwrap_or_default();
                let again = plan.session_again(index, run);
                let second = one_run(&door, &again, open, &scenario.steps, answer, each).await;
                door.end(&again).await;
                (letter, why) = agent_proof::again_after(&first, second);
            }
            got.runs.push(letter);
            if let Some((step, why)) = why {
                got.why.push(RunWhy { run, step, why });
            }
            // Once the required share can no longer pass, the scenario's
            // other runs would only open sessions and spend the agent's
            // model: they are not run.
            if agent_proof::share_lost(&got, scenario.runs, scenario.required) {
                break;
            }
        }
        seen.scenarios.push(got);
    }
    if let Some(resume) = &plan.resume {
        seen.resume = Some(
            if !fits(end_at, agent_proof::resume_worst(plan.answer_seconds)) {
                ResumeSeen {
                    why: Some("its worst does not fit in what is left of the proof's time".into()),
                    ..ResumeSeen::default()
                }
            } else {
                let session = plan.resume_session();
                let seen = resume_check(&door, &session, &resume.ready, answer, each).await;
                door.end(&session).await;
                seen
            },
        );
    }
    seen.end = door.odd_end.lock().ok().and_then(|mut e| e.take());
    seen
}

/// Whether `worst` seconds fit before `end_at`.
fn fits(end_at: tokio::time::Instant, worst: u64) -> bool {
    tokio::time::Instant::now() + Duration::from_secs(worst) <= end_at
}

/// What follows an answer of each class to a request of `method`
/// ([`agent_proof::next_for`]), as the asking loop takes it.
fn next_of(method: Method) -> fn(Class) -> Next {
    match method {
        Method::Get => |class| agent_proof::next_for(Method::Get, class),
        _ => |class| agent_proof::next_for(Method::Post, class),
    }
}

fn door(args: &AgentProof, plan: &Plan) -> Result<Door, String> {
    let client = client_from(&args.ca_file)?;
    let base =
        Url::parse(args.url.trim_end_matches('/')).map_err(|e| format!("--url: not a URL: {e}"))?;
    if base.scheme() != "https" {
        return Err("--url: not https; the proof sends its token over TLS alone".into());
    }
    if !base.username().is_empty() || base.password().is_some() || base.host_str().is_none() {
        return Err("--url: a URL with credentials in it or no host".into());
    }
    // The token is read once here to say early when it is missing.
    token_from(&args.token_file)?;
    Ok(Door {
        client,
        base,
        token_file: args.token_file.clone(),
        header: plan.header(),
        odd_end: std::sync::Mutex::default(),
    })
}

/// One run of a scenario in `session`: its letter, and for a run that did
/// not pass, the step it stopped at and why, the opening being step 0. The
/// run opens its fresh session with the ready path, `open`, when the agent
/// has one, asked as the trial asks it: so its first step never meets a
/// session still starting. A session that does not come up at the run's
/// start reads `u`, to be run once more; one that does not come back after
/// a suspend fails the run ([`agent_proof::not_up`]).
async fn one_run(
    door: &Door,
    session: &str,
    open: Option<&str>,
    steps: &[PlanStep],
    answer: u64,
    each: Duration,
) -> (char, Option<(u32, String)>) {
    if let Some(ready) = open {
        let request = format!(
            "opening the session, {}",
            agent_proof::request_words(Method::Get, ready)
        );
        let verdict = match door
            .ask(session, Method::Get, ready, None, Reach::Open, answer, each)
            .await
        {
            Ok(asked) => {
                agent_proof::judge_step(&request, 200, None, &asked.answers, &asked.last_body)
            }
            Err(e) => StepVerdict::Nothing(format!("{request}: {e}")),
        };
        match verdict {
            StepVerdict::Pass => {}
            StepVerdict::Fail(why) => return ('f', Some((0, why))),
            StepVerdict::Nothing(why) => return ('n', Some((0, why))),
            StepVerdict::NeverCameUp(why) => {
                let (letter, why) = agent_proof::not_up(true, why);
                return (letter, Some((0, why)));
            }
        }
    }
    let reaches = agent_proof::reaches_of(steps, open.is_some());
    for (i, (step, reach)) in steps.iter().zip(reaches).enumerate() {
        let n = i as u32 + 1;
        let verdict = match (step, reach) {
            (
                PlanStep::Request {
                    method,
                    path,
                    body,
                    status,
                    pattern,
                },
                Some(reach),
            ) => {
                let request = agent_proof::request_words(*method, path);
                match door
                    .ask(session, *method, path, body.as_deref(), reach, answer, each)
                    .await
                {
                    Ok(asked) => agent_proof::judge_step(
                        &request,
                        *status,
                        pattern.as_deref(),
                        &asked.answers,
                        &asked.last_body,
                    ),
                    Err(e) => StepVerdict::Nothing(format!("{request}: {e}")),
                }
            }
            _ => {
                let (status, said) = door.suspend(session).await;
                agent_proof::judge_suspend(status, &said)
            }
        };
        match verdict {
            StepVerdict::Pass => {}
            StepVerdict::Fail(why) => return ('f', Some((n, why))),
            StepVerdict::Nothing(why) => return ('n', Some((n, why))),
            StepVerdict::NeverCameUp(why) => {
                let (letter, why) =
                    agent_proof::not_up(reach == Some(agent_proof::Reach::Fresh), why);
                return (letter, Some((n, why)));
            }
        }
    }
    ('p', None)
}

/// The resume check in `session`: the ready path asked until the agent
/// answers, a suspend, and the ready path again, timed from its sending to
/// the agent's answer, through the router's resume, on a clean line alone
/// ([`agent_proof::resume_from`]).
async fn resume_check(
    door: &Door,
    session: &str,
    ready: &str,
    answer: u64,
    each: Duration,
) -> ResumeSeen {
    let not = |why: String| ResumeSeen {
        why: Some(why),
        ..ResumeSeen::default()
    };
    let first = match door
        .ask(session, Method::Get, ready, None, Reach::Open, answer, each)
        .await
    {
        Ok(asked) => asked,
        Err(e) => return not(e),
    };
    match first.answers.last() {
        Some(a) if a.class == Class::Agent && a.status == 200 => {}
        Some(a) => {
            return not(format!(
                "the fresh session's first request did not get the agent's 200 on its ready path (last answer {})",
                a.status
            ));
        }
        None => return not("the fresh session's first request got no answer".into()),
    }
    let (status, said) = door.suspend(session).await;
    if let StepVerdict::Nothing(why) = agent_proof::judge_suspend(status, &said) {
        return not(why);
    }
    let again = match door
        .ask(
            session,
            Method::Get,
            ready,
            None,
            Reach::AfterSuspend,
            answer,
            each,
        )
        .await
    {
        Ok(asked) => asked,
        Err(e) => return not(e),
    };
    agent_proof::resume_from(&again.answers)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    /// The arguments the keeper's Job writes parse with the command's own
    /// parser, and the plan reads back whole.
    #[test]
    fn the_job_s_arguments_parse() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            command: Command,
        }
        #[derive(clap::Subcommand)]
        enum Command {
            AgentProof(super::AgentProof),
        }
        let plan = tenir_keeper::agent_proof::Plan {
            per: tenir_record::agent::Per::Session,
            tag: "6762a1b0".into(),
            answer_seconds: 60,
            within_seconds: 3480,
            scenarios: vec![tenir_keeper::agent_proof::PlanScenario {
                name: "write-and-read".into(),
                runs: 3,
                required: 3,
                steps: vec![
                    tenir_keeper::agent_proof::PlanStep::Request {
                        method: tenir_record::scenario::Method::Post,
                        path: "/notes".into(),
                        body: Some("{\"text\":\"hi --plan\"}".into()),
                        status: 201,
                        pattern: None,
                    },
                    tenir_keeper::agent_proof::PlanStep::Suspend,
                ],
            }],
            resume: None,
            open: Some("/healthz".into()),
        };
        let job = tenir_keeper::agent_proof::job_args(
            "https://agents.tenir-door.svc/growth/notes/_candidate/v1a2b3c4d",
            &plan,
        );
        let line = Line::try_parse_from(std::iter::once("tenir".to_owned()).chain(job)).unwrap();
        let Command::AgentProof(args) = line.command;
        let back: tenir_keeper::agent_proof::Plan = serde_json::from_str(&args.plan).unwrap();
        assert_eq!(back, plan);
    }

    /// Every request stays under the candidate route, on the door's address.
    #[test]
    fn the_proof_asks_under_the_candidate_route_alone() {
        let base = "https://agents.tenir-door.svc/growth/notes/_candidate/v1a2b3c4d";
        let door = super::Door {
            client: reqwest::Client::new(),
            base: reqwest::Url::parse(base).unwrap(),
            token_file: "/t".into(),
            header: "tenir-session",
            odd_end: std::sync::Mutex::default(),
        };
        assert_eq!(
            door.url("/notes").unwrap().as_str(),
            format!("{base}/notes")
        );
        assert_eq!(
            door.url("/_tenir/suspend").unwrap().as_str(),
            format!("{base}/_tenir/suspend")
        );
        for bad in [
            "notes",
            "@elsewhere.example/x",
            "/../../../growth/helper/_candidate/v1/x",
            "/%2e%2e/%2E%2E/growth/helper",
            "/./healthz",
            "/a%2f..%2fb",
        ] {
            assert!(door.url(bad).is_err(), "{bad}");
        }
    }
}
