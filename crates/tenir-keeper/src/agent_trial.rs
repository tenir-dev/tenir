// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The trial of a declared agent (design 4, "How it is declared", steps 3
//! and 4): its image runs once, as one fresh session of a draft version that
//! serves no caller, before Tenir proposes it.
//!
//! The draft version is a trial's entry in the platform file
//! ([`tenir_record::platform::PlacedAgent::trial`]): it renders as a placed
//! agent does, its file in the team's runs namespace, its routes in the door
//! and its team's session driver, and its one caller is the team's scenario
//! account, which the driver refuses on the serving route. So nothing reaches
//! it but the door's candidate route (design 19.10), which a Job of the
//! keeper's calls under that account (design 5, "Who holds what", and 6.7).
//! The entry holds the workload's own CPU and memory limits, one session at
//! most and one at once, the hosts the owner named, and no model: as a
//! task's trial, it runs without the team's credential, which comes with the
//! accepted workload.
//!
//! The Job sends `GET` of the ready path on the candidate route with a new
//! session's name, and again while Agent Substrate's router answers that the
//! session is still resuming, until another answer comes or
//! [`START_WITHIN_SECONDS`] pass; then it ends the session with `DELETE` on
//! its `_tenir/session` path, and prints what it saw as one line
//! ([`RESULT_PREFIX`]). The keeper reads that line, and only that, from the
//! Job's log: everything in it that came from the agent or the platform is
//! bounded and shown escaped.
//!
//! What it measures, and from where:
//!
//! - **The cold start** at the workload's CPU limit: from the first
//!   request's sending to the first answer that is not the router's "still
//!   resuming", through the door, the driver's creation of the actor and the
//!   router's resume (a new session's first request is a resume, cluster
//!   check C11). A resume of a suspended session restarts the image the same
//!   way at `VOLUMES` fidelity (C1), so this is the time `resumeWithin`
//!   promises.
//! - **Port 80 and the ready path.** The router sends a request only once
//!   Agent Substrate's wakeup probe, `GET` of the ready path on port 80 with
//!   `PORT=80` set, has answered (design 5's template). The trial then reads
//!   the ready path's own answer through the door, and it must be 200. An
//!   agent that never answers the probe ends crashed after the probe's 30
//!   seconds (C1), and the driver answers that its session has crashed.
//! - **CPU time and peak memory: not measured.** Agent Substrate's API holds
//!   no usage records at Tenir's pin, and no cluster check read a worker's
//!   usage records for an agent's actor.
//! - **Refused hosts: not measured.** No check saw the egress gateway report
//!   a refused host where Tenir can read it.
//!
//! The rules ([`judge`]):
//!
//! - an agent whose session crashed before it answered, or that did not
//!   answer within [`START_WITHIN_SECONDS`], is not proposed: it does not
//!   listen on port 80, its ready path does not answer, or it starts in more
//!   than the probe's 30 seconds;
//! - an agent whose ready path answers anything but 200 is not proposed;
//! - an agent whose cold start takes longer than
//!   [`tenir_record::agent::RESUME_LIMIT_SECONDS`] is not proposed, and the
//!   owner reads the CPU limit at which the trial expects it to hold
//!   ([`cpu_for_limit`]);
//! - a trial the door or the driver refused, one whose Job failed or ran
//!   out of time, and one whose line cannot be read, tell nothing of the
//!   image: the draft is held with the reason, and Tenir tries again.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tenir_record::Name;
use tenir_record::agent::RESUME_LIMIT_SECONDS;
use tenir_record::platform::PlacedAgent;
use tenir_record::values::{Duration, Quantity, WorkloadRef};
use tenir_record::workload::{Sessions, Workload};

use crate::draft::{shown, shown_within};

/// The start of the one line the trial's Job prints with what it saw.
pub const RESULT_PREFIX: &str = "tenir-agent-trial: ";

/// The session the trial opens, under the team's scenario account. A
/// candidate session's actor hashes the version in its name (design 19.10),
/// so one name serves every trial of every agent.
pub const SESSION: &str = "tenir-trial";

/// How long the trial's requests go on before it ends without a start: the
/// wakeup probe's 30 seconds after which Agent Substrate gives up on an
/// actor (C1), one wait of the router's 9 seconds, and room for the Job's
/// own start.
pub const START_WITHIN_SECONDS: u64 = 45;

/// How long a trial's Job may run in all: its requests, the end of its
/// session, and the pull of Tenir's image.
pub const JOB_DEADLINE_SECONDS: u64 = 180;

/// The most answers the Job keeps: a start of 45 seconds is five of the
/// router's 9-second waits, and a full pool answers every 5.
pub const ANSWERS_MAX: usize = 20;

/// The most characters the Job keeps of each answer's body.
pub const SAID_CHARS_MAX: usize = 300;

/// The most bytes of the Job's log the keeper reads.
pub const LOG_BYTES_MAX: i64 = 256 << 10;

/// The longest the trial's line may be, in characters: what does not fit is
/// no line of the Job's.
pub const LINE_CHARS_MAX: usize = 32 << 10;

/// One answer the Job got for the ready path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub status: u16,
    /// Milliseconds from the first request's sending to this answer.
    pub after_ms: u64,
    /// The start of its body, at most [`SAID_CHARS_MAX`] characters.
    #[serde(default)]
    pub said: String,
    /// The door's own refusal, when the answer carries the door's refusal
    /// header (`tenir-door-refusal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<String>,
}

/// What the trial's Job saw, as it prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    /// The answers, in order.
    #[serde(default)]
    pub answers: Vec<Answer>,
    /// The status of the `DELETE` that ended the session, when it was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<u16>,
    /// What stopped the Job before it could ask, when something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The line the Job prints.
pub fn line(seen: &Seen) -> String {
    format!(
        "{RESULT_PREFIX}{}",
        serde_json::to_string(seen).unwrap_or_else(|e| unreachable!("a result is JSON: {e}"))
    )
}

/// The Job's last line that reads as its result, from its log.
pub fn read(log: &str) -> Option<Seen> {
    log.lines()
        .rev()
        .filter(|l| l.chars().count() <= LINE_CHARS_MAX)
        .find_map(|l| serde_json::from_str(l.trim().strip_prefix(RESULT_PREFIX)?).ok())
        .map(|mut seen: Seen| {
            seen.answers.truncate(ANSWERS_MAX);
            for answer in &mut seen.answers {
                answer.said = answer.said.chars().take(SAID_CHARS_MAX).collect();
            }
            seen
        })
}

/// What the Job does with an answer: waits on, or stops.
pub fn goes_on(status: u16, said: &str, door: Option<&str>) -> bool {
    door.is_none() && status == 503 && (resuming(said) || no_room(said))
}

/// Agent Substrate's router answers this while the session's start goes on
/// past its wait of 9 seconds (C1).
fn resuming(said: &str) -> bool {
    said.contains("still resuming")
}

/// The router answers this when no worker has room for the session after 5
/// seconds (C10).
fn no_room(said: &str) -> bool {
    said.contains("no worker has room")
}

/// The session crashed before it answered: the driver's words for a
/// crashed session, or the router's when Agent Substrate reads it crashed
/// (C4).
fn crashed(said: &str) -> bool {
    said.contains("has crashed") || said.contains("ACTOR_STATE_CRASHED")
}

/// What the trial found.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The agent can be proposed: it started in `start_ms` at its CPU limit
    /// and its ready path answered 200.
    Holds { start_ms: u64 },
    /// The agent is not proposed as it stands: why, with the measurement.
    Refused(String),
    /// The trial tells nothing of the image: why, for the owner or ops.
    Failed(String),
}

/// The CPU limit, in millicores, at which a start measured at `start_ms`
/// under `cpu` is expected to take [`RESUME_LIMIT_SECONDS`]: the start's
/// CPU-seconds, its time times the limit it ran under, over that many
/// seconds, rounded up to a tenth of a CPU. A start is the image's own work
/// throttled by the limit (C1: 8.4 s at 250m, 4.2 s at 500m, 2.1 s at one
/// CPU). The sandbox's restore of 0.15 to 0.3 seconds does not shrink with
/// more CPU and is counted as if it did, so the rule asks a little more than
/// it needs, never less.
pub fn cpu_for_limit(start_ms: u64, cpu: &Quantity) -> u64 {
    let work = u128::from(start_ms) * cpu.millis();
    let limit = u128::from(RESUME_LIMIT_SECONDS) * 1000;
    let needed = work.div_ceil(limit);
    let tenth = needed.div_ceil(100) * 100;
    u64::try_from(tenth.max(100)).unwrap_or(u64::MAX)
}

/// The `resumeWithin` a draft proposes from a measured start: half as long
/// again as the start, in whole seconds, at least one and at most
/// [`RESUME_LIMIT_SECONDS`]. The half is for a start that runs slower than
/// the trial's: the same image moved by up to a factor of two between runs
/// on the same runner (C1).
pub fn proposed_resume(start_ms: u64) -> u64 {
    (start_ms.saturating_mul(3) / 2)
        .div_ceil(1000)
        .clamp(1, RESUME_LIMIT_SECONDS)
}

/// Seconds, as the card says them: one decimal.
pub fn seconds(ms: u64) -> String {
    format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
}

/// A quantity of millicores as the record writes a CPU: `300m`, or `2` for
/// whole CPUs.
pub fn cpu_words(millis: u64) -> String {
    if millis.is_multiple_of(1000) {
        format!("{}", millis / 1000)
    } else {
        format!("{millis}m")
    }
}

/// What an answer said, as a card shows it.
fn said(answer: &Answer) -> String {
    let text = answer.said.trim();
    if text.is_empty() {
        format!("{}", answer.status)
    } else {
        format!(
            "{} {}",
            answer.status,
            shown_within(text, crate::draft::SHOWN_CHARS_MAX)
        )
    }
}

/// What the trial found, from what the Job saw. `ready` is the ready path,
/// `cpu` the CPU limit the session ran under, and `exposed` the ports the
/// image declares, which a refusal names.
pub fn judge(seen: &Seen, ready: &str, cpu: &Quantity, exposed: &[String]) -> Verdict {
    if let Some(error) = &seen.error {
        return Verdict::Failed(format!(
            "The trial's Job could not ask the door: {}.",
            shown_within(error, SAID_CHARS_MAX)
        ));
    }
    let Some(first) = seen.answers.first() else {
        return Verdict::Failed("The trial's Job got no answer from the door.".into());
    };
    let ready = shown(ready);
    let started = seen
        .answers
        .iter()
        .find(|a| !goes_on(a.status, &a.said, a.door.as_deref()));
    let Some(answer) = started else {
        let last = seen.answers.last().unwrap_or(first);
        if seen.answers.iter().all(|a| no_room(&a.said)) {
            return Verdict::Failed(format!(
                "No worker of the pool had room for the trial's session for {}: Agent Substrate answered {}. Ops can give the worker pool more room, or end sessions that run.",
                seconds(last.after_ms),
                said(last)
            ));
        }
        return Verdict::Refused(format!(
            "The agent did not answer within {}: after {} the router still answered {}. Agent Substrate sends a request only once its wakeup probe, `GET` {ready} on port 80 with `PORT=80` set, has answered, and gives up on an agent after 30 seconds.{}",
            seconds(START_WITHIN_SECONDS * 1000),
            seconds(last.after_ms),
            said(last),
            exposed_words(exposed)
        ));
    };
    if let Some(door) = &answer.door {
        return Verdict::Failed(format!(
            "The door refused the trial's request ({}): {}. The trial tells nothing of the image; Tenir tries again.",
            shown_within(door, 40),
            said(answer)
        ));
    }
    if crashed(&answer.said) {
        return Verdict::Refused(format!(
            "The agent's session crashed before it answered, {} after the first request: {}. Agent Substrate's wakeup probe, `GET` {ready} on port 80 with `PORT=80` set, got no answer within its 30 seconds: the agent does not listen on port 80, its ready path does not answer, or it takes longer than that to start.{}",
            seconds(answer.after_ms),
            said(answer),
            exposed_words(exposed)
        ));
    }
    if matches!(answer.status, 400 | 401 | 403 | 404 | 429) || answer.status >= 500 {
        // The agent's answer passed the probe; a refusal of the driver's
        // reads the same through the door and is told apart by its words.
        if driver_refused(&answer.said) {
            return Verdict::Failed(format!(
                "The session driver refused the trial's session: {}. The trial tells nothing of the image; Tenir tries again.",
                said(answer)
            ));
        }
    }
    if answer.status != 200 {
        return Verdict::Refused(format!(
            "Its ready path {ready} answered {} through the door, where 200 says the agent can take requests: Agent Substrate's wakeup probe and every caller read it the same way.",
            said(answer)
        ));
    }
    let start = answer.after_ms;
    if start > RESUME_LIMIT_SECONDS * 1000 {
        let needed = cpu_for_limit(start, cpu);
        return Verdict::Refused(format!(
            "Its cold start took {} at its CPU limit of {cpu}, and an agent must answer within {RESUME_LIMIT_SECONDS} s of a cold start: Agent Substrate's router gives up on a resume at 9 s, and every resume of a session is a cold start. At {} CPU the trial expects it to start within {RESUME_LIMIT_SECONDS} s (its start's CPU-seconds, {} at {cpu}, over {RESUME_LIMIT_SECONDS} s, rounded up to a tenth of a CPU).",
            seconds(start),
            cpu_words(needed),
            seconds(start)
        ));
    }
    Verdict::Holds { start_ms: start }
}

/// What the session driver says when it refuses a request, as against an
/// agent's answer to its ready path: the driver's words name the caller,
/// the route, the session or the agent's limits.
fn driver_refused(said: &str) -> bool {
    [
        "scenario account",
        "candidate route",
        "session driver",
        "is not a caller",
        "sessions at most",
        "atOnce",
        "does not hold",
        "Tenir-Session",
    ]
    .iter()
    .any(|w| said.contains(w))
}

fn exposed_words(exposed: &[String]) -> String {
    if exposed.is_empty() || exposed.iter().any(|p| p.starts_with("80/") || p == "80") {
        return String::new();
    }
    let ports: Vec<String> = exposed.iter().map(|p| shown(p)).collect();
    format!(
        " The image exposes {}, not port 80.",
        crate::build::and_list(&ports)
    )
}

/// What an owner does with a refused draft, said under the reason.
pub const WHAT_NEXT: &str = "Change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, answers 200 on its ready path once it can take requests, and starts within 8 seconds at its CPU limit; or raise `allocation.cpu` in the declaration. Then push the change to this pull request: Tenir stages the image again, runs it once more, and drafts it when it holds. Nothing of this trial is left on the platform.";

/// The entry of a trial for the draft of `workload` on the declaration
/// `number`: the draft's image, ready path, kept directories, limits and
/// times, the hosts its owner named and no model, no caller, one session at
/// most and one at once. `declared` is the owner's own file, whose reach
/// alone the trial gets.
pub fn entry(
    workload: &WorkloadRef,
    draft: &Workload,
    declared: &Workload,
    number: u64,
) -> Result<PlacedAgent, String> {
    let mut form = draft.clone();
    form.reach = declared.reach.clone();
    form.reach.model = None;
    if let Some(serve) = form.serve.as_mut() {
        serve.callers = Vec::new();
        serve.tenants_from = Vec::new();
        serve.move_everyone = false;
        let expire = serve.sessions.as_ref().and_then(|s| s.expire_after.clone());
        serve.sessions = Some(Sessions {
            max: Some(1),
            expire_after: expire,
        });
    }
    if let Some(allocation) = form.allocation.as_mut() {
        allocation.at_once = 1;
    }
    // The gate takes a resume time of at most 8 s; the trial measures it.
    if let Some(serve) = form.serve.as_mut()
        && serve.resume_within.is_none()
    {
        serve.resume_within = Duration::parse(&format!("{RESUME_LIMIT_SECONDS}s")).ok();
    }
    let mut entry = PlacedAgent::of(workload, &form, None)?;
    entry.trial = Some(number);
    Ok(entry)
}

/// The path of the draft version's candidate route on the door, without
/// its host: `/<team>/<agent>/_candidate/<version>`.
pub fn candidate_path(workload: &WorkloadRef, version: &Name) -> String {
    format!(
        "/{}/{}/{}/{version}",
        workload.team,
        workload.name,
        tenir_packs::render::door::CANDIDATE
    )
}

/// What the card says the trial measured, one line for each.
pub fn measured_lines(start_ms: u64, cpu: &Quantity, memory: &Quantity, ready: &str) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "one session of the draft version, through the door's candidate route, at {cpu} CPU and {memory}: cold start {} (measured: the first request, sent to answered) · {} answered 200 on port 80 with PORT=80 set (measured) · CPU time and peak memory: not measured, Agent Substrate reports none Tenir reads · hosts refused: not measured",
        seconds(start_ms),
        ready
    );
    out
}

/// The label of an agent's trial Job: the declaration's pull request.
pub const JOB_LABEL: &str = crate::trial::DECLARATION_LABEL;

/// The arguments of `tenir agent-trial` that the trial's Job runs.
pub fn job_args(url: &str, ready: &str) -> Vec<String> {
    vec![
        "agent-trial".into(),
        "--url".into(),
        url.into(),
        "--ready".into(),
        ready.into(),
        "--within-seconds".into(),
        START_WITHIN_SECONDS.to_string(),
    ]
}

/// Where the trial's pod mounts its token for the door and the trust bundle
/// of the door's certificate: the command's defaults.
const DOOR_DIR: &str = "/var/run/secrets/tenir-door";
const CA_DIR: &str = "/run/tenir-door-ca";
/// The signer of the door's serving certificate (as the session driver's).
const SERVICEDNS_SIGNER: &str = "servicedns.podcert.ate.dev/identity";

/// What a trial's Job is made from.
pub struct TrialJob<'a> {
    pub workload: &'a WorkloadRef,
    /// The declaration's pull request.
    pub number: u64,
    /// Tenir's own image, which the Job runs.
    pub tenir_image: &'a str,
    /// The draft version's name, which its candidate route names.
    pub version: &'a Name,
    pub ready: &'a str,
}

/// The trial's Job: in the team's runs namespace, under the team's scenario
/// account, which holds no right in Kubernetes and calls the door as a
/// caller (design 5, "Who holds what"). Its pod mounts nothing but a token
/// for the door's audience, with the default life the door takes, and the
/// trust bundle of the door's certificate. It is never tried again: a
/// failed trial is the keeper's to say.
pub fn job(spec: &TrialJob<'_>) -> k8s_openapi::api::batch::v1::Job {
    use serde_json::json;
    let namespace = tenir_record::agent::runs_namespace(&spec.workload.team);
    let labels = json!({
        "app.kubernetes.io/managed-by": "tenir",
        JOB_LABEL: spec.number.to_string(),
        "tenir.dev/job": "agent-trial",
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
            "generateName": format!("tenir-trial-{}-", spec.number),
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
                        "name": "agent-trial",
                        "image": spec.tenir_image,
                        "args": job_args(&url, spec.ready),
                        "resources": {
                            "requests": { "cpu": format!("{TRIAL_CPU_M}m"), "memory": format!("{TRIAL_MEMORY_MI}Mi") },
                            "limits": { "memory": format!("{TRIAL_MEMORY_MI}Mi") },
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
                                "expirationSeconds": 3600,
                                "path": "token",
                            } },
                        ] } },
                        { "name": "door-ca", "projected": { "sources": [
                            { "clusterTrustBundle": {
                                "signerName": SERVICEDNS_SIGNER,
                                "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                                "path": "ca.crt",
                            } },
                        ] } },
                    ],
                },
            },
        },
    }))
    .unwrap_or_else(|e| unreachable!("the trial Job's template is a Job: {e}"))
}

/// What a trial's pod asks for, and may use: the team's quota counts it
/// beside its session driver's pods.
pub const TRIAL_CPU_M: u64 = tenir_packs::render::session_driver::TRIAL_CPU_M;
pub const TRIAL_MEMORY_MI: u64 = tenir_packs::render::session_driver::TRIAL_MEMORY_MI;

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, after_ms: u64, said: &str) -> Answer {
        Answer {
            status,
            after_ms,
            said: said.into(),
            door: None,
        }
    }

    fn cpu(text: &str) -> Quantity {
        Quantity::parse(text).unwrap()
    }

    #[test]
    fn the_cpu_for_eight_seconds_is_the_start_s_cpu_seconds_over_eight_rounded_up() {
        // C1's sample: 8.4 s at 250m is 2.1 CPU-seconds, 263m for 8 s.
        assert_eq!(cpu_for_limit(8_430, &cpu("250m")), 300);
        // 12 s at one CPU: 1.5 CPU.
        assert_eq!(cpu_for_limit(12_000, &cpu("1")), 1500);
        // Never below a tenth.
        assert_eq!(cpu_for_limit(10, &cpu("100m")), 100);
        assert_eq!(cpu_words(1500), "1500m");
        assert_eq!(cpu_words(2000), "2");
    }

    #[test]
    fn resume_within_is_proposed_half_again_as_the_start_within_one_and_eight_seconds() {
        assert_eq!(proposed_resume(2_140), 4);
        assert_eq!(proposed_resume(400), 1);
        assert_eq!(proposed_resume(7_900), 8);
    }

    #[test]
    fn a_start_through_still_resuming_answers_is_timed_to_the_first_other_answer() {
        let seen = Seen {
            answers: vec![
                answer(
                    503,
                    9_010,
                    "actor growth/notes--p1 is still resuming, retry",
                ),
                answer(200, 11_200, "ok"),
            ],
            ended: Some(204),
            error: None,
        };
        let verdict = judge(&seen, "/healthz", &cpu("250m"), &["80/tcp".into()]);
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.contains("11.2 s"), "{why}");
        assert!(why.contains("At 400m CPU"), "{why}");
        let quick = Seen {
            answers: vec![answer(200, 2_100, "ok")],
            ..seen
        };
        assert_eq!(
            judge(&quick, "/healthz", &cpu("1"), &[]),
            Verdict::Holds { start_ms: 2_100 }
        );
    }

    #[test]
    fn an_agent_that_never_answers_on_port_80_is_refused_with_its_exposed_port() {
        let seen = Seen {
            answers: vec![
                answer(503, 9_000, "still resuming"),
                answer(503, 18_000, "still resuming"),
                answer(503, 27_000, "still resuming"),
                answer(
                    503,
                    31_000,
                    "this session has crashed, and growth's session driver does not restore a crashed session yet",
                ),
            ],
            ended: Some(204),
            error: None,
        };
        let Verdict::Refused(why) = judge(&seen, "/healthz", &cpu("1"), &["8080/tcp".into()])
        else {
            panic!()
        };
        assert!(why.contains("crashed"), "{why}");
        assert!(why.contains("`8080/tcp`, not port 80"), "{why}");
    }

    #[test]
    fn a_ready_path_that_answers_other_than_200_is_refused() {
        let seen = Seen {
            answers: vec![answer(404, 1_000, "<a href=x>not found</a> <!-- x -->")],
            ended: Some(204),
            error: None,
        };
        let Verdict::Refused(why) = judge(&seen, "/healthz", &cpu("1"), &[]) else {
            panic!()
        };
        assert!(why.contains("answered 404"), "{why}");
        // What the agent said is shown in a code span, with no mark of Tenir's.
        assert!(!why.contains("<!--"), "{why}");
    }

    #[test]
    fn a_trial_the_door_or_the_driver_refused_or_that_saw_nothing_tells_nothing_of_the_image() {
        let door = Seen {
            answers: vec![Answer {
                door: Some("no-driver".into()),
                ..answer(503, 50, "no driver")
            }],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&door, "/r", &cpu("1"), &[]),
            Verdict::Failed(_)
        ));
        let driver = Seen {
            answers: vec![answer(
                403,
                40,
                "the candidate route of notes is the team's scenario account's",
            )],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&driver, "/r", &cpu("1"), &[]),
            Verdict::Failed(_)
        ));
        assert!(matches!(
            judge(&Seen::default(), "/r", &cpu("1"), &[]),
            Verdict::Failed(_)
        ));
        let full = Seen {
            answers: vec![answer(503, 5_000, "no worker has room for the actor")],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&full, "/r", &cpu("1"), &[]),
            Verdict::Failed(_)
        ));
    }

    #[test]
    fn the_line_reads_back_bounded_and_nothing_else_reads_as_one() {
        let seen = Seen {
            answers: vec![answer(200, 10, &"x".repeat(SAID_CHARS_MAX + 50))],
            ended: Some(204),
            error: None,
        };
        let log = format!("noise\n{}\n{RESULT_PREFIX}not json\n", line(&seen));
        let read = read(&log).unwrap();
        assert_eq!(read.answers[0].said.chars().count(), SAID_CHARS_MAX);
        assert_eq!(super::read("tenir-agent-trial: {"), None);
    }
}
