// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What became of the gate's run on a pull request that has no verdict yet.
//!
//! The gate is a workflow on the Git host's machines, and it says something
//! only when it ends: a pull request whose run never started looks, by its
//! checks alone, like one whose run is about to end. So the runs themselves
//! are read here, and each way they can stand is told apart, since each
//! leaves something else to do.

use serde_json::Value;
use tenir_record::values::Timestamp;

/// How long a run may be queued before the queue is worth a word: GitHub
/// gives most runs a machine within seconds.
pub const QUEUE_IS_LONG: i64 = 5 * 60;

/// How long after a pull request is first seen the host may take to start a
/// run for it, before the absence of one is worth a word.
pub const RUN_IS_LATE: i64 = 3 * 60;

/// How many seconds the host's clock and this one may differ.
const CLOCKS: i64 = 5;

/// The most characters of the host's own words that are shown.
const WORDS_MAX: usize = 300;

/// How the gate's run on a pull request stands, while there is no verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateRun {
    /// The host took the run and gave it no machine: nothing of it ran.
    NeverStarted {
        /// The host's own words for it.
        why: Option<String>,
        url: String,
    },
    /// It ran, and ended before it gave a verdict.
    Broke {
        /// The step it ended at.
        step: Option<String>,
        why: Option<String>,
        /// Whether it ran out of its time.
        out_of_time: bool,
        url: String,
    },
    /// Someone, or a newer run, cancelled it.
    Cancelled { url: String },
    /// It waits for a machine.
    Queued { since: Option<Timestamp> },
    /// It waits for a person to let its environment be used.
    AwaitsReview { url: String },
    /// It runs now.
    Running { since: Option<Timestamp> },
    /// The workflow is switched off, so no run starts.
    SwitchedOff {
        /// Whether the host did it, for a repository nobody touched for long.
        by_the_host: bool,
        /// The command that switches it on.
        turn_on: String,
    },
    /// The workflow is not on the main branch, so no run starts.
    NoWorkflow { file: String },
    /// The run skipped its job: the gate is not set up.
    Skipped,
    /// It ended well, and posted no verdict on this head.
    Silent { url: String },
    /// The host started no run for this head.
    NoRun,
}

impl GateRun {
    /// Whether a verdict is still on its way without anyone doing anything.
    /// A long queue is on its way too, and still worth a word:
    /// [`Self::is_worth_a_word`].
    pub fn is_under_way(&self) -> bool {
        matches!(self, Self::Queued { .. } | Self::Running { .. })
    }

    /// Whether a person who waits for the verdict should be told: no verdict
    /// is coming as things are, or its run has been queued for long.
    pub fn is_worth_a_word(&self, now: Timestamp) -> bool {
        match self {
            Self::Running { .. } => false,
            Self::Queued { since } => since.is_some_and(|since| {
                now.as_jiff().as_second() - since.as_jiff().as_second() >= QUEUE_IS_LONG
            }),
            _ => true,
        }
    }

    /// Whether what stopped this run stops every pull request's run alike,
    /// so that one run for all of them tells as much as one for each.
    pub fn is_everyone_s(&self) -> bool {
        matches!(
            self,
            Self::NeverStarted { .. } | Self::Skipped | Self::NoRun
        )
    }

    /// Whether another run could give the verdict, and may be asked for. One
    /// that waits needs none, and a workflow that is switched off takes none.
    pub fn may_ask_again(&self) -> bool {
        !matches!(
            self,
            Self::Queued { .. }
                | Self::Running { .. }
                | Self::AwaitsReview { .. }
                | Self::SwitchedOff { .. }
                | Self::NoWorkflow { .. }
        )
    }

    /// What is so, in words that follow "#12 is not judged yet: " and stand
    /// after an "and" alike. No full stop at the end.
    pub fn words(&self) -> String {
        match self {
            Self::NeverStarted { why: Some(why), .. } => {
                format!("the gate's run never started. GitHub says: \"{why}\"")
            }
            Self::NeverStarted { why: None, url } => {
                format!("the gate's run never started, and GitHub does not say why ({url})")
            }
            Self::Broke {
                step,
                why,
                out_of_time,
                url,
            } => {
                let at = step
                    .as_ref()
                    .map(|step| format!(" at its step \"{step}\""))
                    .unwrap_or_default();
                let how = if *out_of_time {
                    "ran out of time"
                } else {
                    "broke off"
                };
                let why = why
                    .as_ref()
                    .map(|why| format!(" GitHub says: \"{why}\"."))
                    .unwrap_or_default();
                format!(
                    "the gate's run started and {how}{at}, before it gave a verdict.{why} Its log is at {url}"
                )
            }
            Self::Cancelled { url } => {
                format!("the gate's run was cancelled before it gave a verdict ({url})")
            }
            Self::Queued { since } => format!(
                "the gate's run is still queued on GitHub{}",
                since_words(since.as_ref())
            ),
            Self::AwaitsReview { url } => format!(
                "the gate's run waits for a person to approve its use of the environment tenir-verify on GitHub ({url})"
            ),
            Self::Running { since } => format!(
                "the gate is judging it now{}",
                since_words(since.as_ref())
            ),
            Self::SwitchedOff { by_the_host, .. } => if *by_the_host {
                "GitHub switched the gate's workflow off, as it does in a repository that is quiet for long, so no run starts"
            } else {
                "the gate's workflow is switched off on GitHub, so no run starts"
            }
            .to_owned(),
            Self::NoWorkflow { file } => format!(
                "the gate's workflow, .github/workflows/{file}, is not on the main branch, so no run starts"
            ),
            Self::Skipped => "the gate's run skipped its job, as it does while the record's variable TENIR_VERIFY_CLIENT_ID is not set".to_owned(),
            Self::Silent { url } => {
                format!("the gate's run ended with no verdict on its latest commit ({url})")
            }
            Self::NoRun => "GitHub started no run of the gate for it".to_owned(),
        }
    }

    /// What a person can do about it, when there is something. No full stop
    /// at the end.
    pub fn to_do(&self) -> Option<String> {
        match self {
            Self::NeverStarted { why: Some(_), .. } => {
                Some("That is to be put right on GitHub, not in Tenir".to_owned())
            }
            Self::Queued { .. } => Some(
                "It goes on by itself once a runner is free; on runners of your own, check that one is up"
                    .to_owned(),
            ),
            Self::AwaitsReview { .. } => Some("It goes on once someone does".to_owned()),
            Self::SwitchedOff { turn_on, .. } => Some(format!("To switch it on: {turn_on}")),
            Self::NoWorkflow { .. } => Some("Put the file back on the main branch".to_owned()),
            Self::Skipped => Some("Set it, as the guide to the gate says".to_owned()),
            Self::NeverStarted { why: None, .. }
            | Self::Broke { .. }
            | Self::Cancelled { .. }
            | Self::Running { .. }
            | Self::Silent { .. }
            | Self::NoRun => None,
        }
    }

    /// What there is to do, then what the keeper does by itself: it asks for
    /// another run, at `again` when it knows the moment. No full stop at the
    /// end.
    pub fn next(&self, again: Option<Timestamp>) -> String {
        let asks = match (self, again) {
            (Self::SwitchedOff { .. } | Self::NoWorkflow { .. }, _) => {
                Some("Tenir then asks for a run by itself".to_owned())
            }
            _ if !self.may_ask_again() => None,
            (_, Some(at)) => Some(format!(
                "Tenir asks for another run by itself, next at {}",
                clock(&at)
            )),
            (_, None) => Some("Tenir asks for another run by itself".to_owned()),
        };
        [self.to_do(), asks]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(". ")
    }
}

/// A moment today or another day, by the clock of UTC: "21:40 UTC".
fn clock(at: &Timestamp) -> String {
    at.as_jiff().strftime("%H:%M UTC").to_string()
}

fn since_words(since: Option<&Timestamp>) -> String {
    since.map_or(String::new(), |since| format!(", since {}", clock(since)))
}

/// One run of the gate's workflow, as the host lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub id: u64,
    pub attempt: u64,
    event: String,
    head: String,
    /// The branch it ran from.
    branch: String,
    status: String,
    conclusion: String,
    created: Option<Timestamp>,
    /// When its latest attempt began.
    started: Option<Timestamp>,
    /// When it last changed: once it is over, when it ended.
    updated: Option<Timestamp>,
    pub url: String,
}

impl Run {
    fn read(run: &Value) -> Option<Self> {
        let text = |name: &str| run[name].as_str().unwrap_or_default().to_owned();
        let at = |name: &str| run[name].as_str().and_then(|at| Timestamp::parse(at).ok());
        Some(Self {
            id: run["id"].as_u64()?,
            attempt: run["run_attempt"].as_u64().unwrap_or(1),
            event: text("event"),
            head: text("head_sha"),
            branch: text("head_branch"),
            status: text("status"),
            conclusion: text("conclusion"),
            created: at("created_at"),
            started: at("run_started_at").or_else(|| at("created_at")),
            updated: at("updated_at"),
            url: text("html_url"),
        })
    }

    pub(crate) fn ended(&self) -> bool {
        self.status == "completed"
    }

    /// Whether it ended within the last `seconds`: its verdict may have been
    /// posted after the pull request was read.
    pub(crate) fn ended_within(&self, seconds: i64, now: Timestamp) -> bool {
        self.ended()
            && self.updated.as_ref().is_some_and(|ended| {
                now.as_jiff().as_second() - ended.as_jiff().as_second() < seconds
            })
    }

    fn started_at(&self) -> i64 {
        self.started
            .as_ref()
            .map_or(i64::MIN, |at| at.as_jiff().as_second())
    }

    /// Whether it began at `from` or later, and ended well.
    pub(crate) fn ended_well_since(&self, from: Timestamp) -> bool {
        self.conclusion == "success" && self.started_at() >= from.as_jiff().as_second() - CLOCKS
    }

    /// Whether it judges every open pull request: main moved, the schedule
    /// came round. A push elsewhere starts a run that skips its job, and says
    /// nothing. One that someone started by hand does not say here which pull
    /// request it judges, so it is told only once its verdict is there.
    pub(crate) fn is_for_all(&self) -> bool {
        self.event == "schedule" || self.event == "push" && self.branch == "main"
    }
}

/// The runs in the host's answer.
pub(crate) fn runs(answer: &Value) -> Vec<Run> {
    answer["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Run::read)
        .collect()
}

/// A run that was asked for: by its id, where the host gave one, else by
/// when it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskedRun {
    pub id: Option<u64>,
    pub at: Timestamp,
}

/// The run that `asked` started, among `runs`: a run by hand names no pull
/// request, so without its id it is the first one from that moment on.
pub(crate) fn started_by<'a>(runs: &'a [Run], asked: &AskedRun) -> Option<&'a Run> {
    match asked.id {
        Some(id) => runs.iter().find(|run| run.id == id),
        None => runs
            .iter()
            .filter(|run| run.event == "workflow_dispatch")
            .filter(|run| {
                run.created.as_ref().is_some_and(|created| {
                    created.as_jiff().as_second() >= asked.at.as_jiff().as_second() - CLOCKS
                })
            })
            .min_by_key(|run| run.created.as_ref().map(|c| c.as_jiff().as_second())),
    }
}

/// The run that says how the pull request at `head` stands: the latest of
/// its own, of the one that was asked for, and of those that judge every
/// open pull request, once one of these is under way or came to nothing.
pub(crate) fn latest<'a>(runs: &'a [Run], head: &str, asked: Option<&AskedRun>) -> Option<&'a Run> {
    let own = runs
        .iter()
        .filter(|run| run.event == "pull_request_target" && run.head == head);
    let asked = asked.and_then(|asked| started_by(runs, asked));
    let mut found = own.chain(asked).max_by_key(|run| run.started_at());
    for run in runs.iter().filter(|run| run.is_for_all()) {
        if found.is_none_or(|found| run.started_at() <= found.started_at()) {
            continue;
        }
        let failed = matches!(
            run.conclusion.as_str(),
            "failure" | "timed_out" | "startup_failure"
        );
        if !run.ended() || failed {
            found = Some(run);
        }
    }
    found
}

/// The latest run that a machine was asked for and that is over, of any pull
/// request: one that skipped its job or was cancelled says nothing of the
/// next, and neither does one that is still queued.
pub(crate) fn last_telling(runs: &[Run]) -> Option<&Run> {
    runs.iter()
        .filter(|run| run.status == "in_progress" || run.ended())
        .filter(|run| run.event != "push" || run.is_for_all())
        .filter(|run| {
            !matches!(
                run.conclusion.as_str(),
                "skipped" | "cancelled" | "stale" | "action_required"
            )
        })
        .max_by_key(|run| run.started_at())
}

/// How a run of the gate's workflow stands, from the host's line on it, its
/// jobs, and the notes on the job that did not end well, for a caller that
/// read them itself.
pub fn read(run: &Value, jobs: &Value, notes: &Value) -> Option<GateRun> {
    let run = Run::read(run)?;
    Some(stands(&run).unwrap_or_else(|| failed(&run, jobs, notes)))
}

/// The job of a run that did not end well, by its id, under which the host
/// keeps its notes.
pub fn failed_job_id(jobs: &Value) -> Option<u64> {
    failed_job(jobs)?["id"].as_u64()
}

/// How `run` stands, when its own line says it. `None` for one that failed
/// or was cancelled: its job says how, for [`failed`].
pub(crate) fn stands(run: &Run) -> Option<GateRun> {
    let url = run.url.clone();
    Some(match (run.status.as_str(), run.conclusion.as_str()) {
        ("completed", "success" | "neutral") => GateRun::Silent { url },
        ("completed", "skipped") => GateRun::Skipped,
        ("completed", "action_required") | ("waiting", _) => GateRun::AwaitsReview { url },
        ("completed", _) => return None,
        ("in_progress", _) => GateRun::Running { since: run.started },
        _ => GateRun::Queued { since: run.started },
    })
}

/// Its job that did not end well.
pub(crate) fn failed_job(jobs: &Value) -> Option<&Value> {
    jobs["jobs"]
        .as_array()?
        .iter()
        .find(|job| !matches!(job["conclusion"].as_str(), Some("success" | "skipped")))
}

/// Why `run` failed, from its job and the host's notes on that job. A job
/// that no machine took has no step: nothing of it ran. GitHub calls a job
/// that ran out of its time cancelled, and only its note tells the two apart.
pub(crate) fn failed(run: &Run, jobs: &Value, notes: &Value) -> GateRun {
    let url = run.url.clone();
    let out_of_time = run.conclusion == "timed_out"
        || notes.as_array().into_iter().flatten().any(|note| {
            note["message"]
                .as_str()
                .is_some_and(|said| said.contains("exceeded the maximum execution time"))
        });
    if matches!(run.conclusion.as_str(), "cancelled" | "stale") && !out_of_time {
        return GateRun::Cancelled { url };
    }
    let why = notes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|note| note["annotation_level"].as_str() == Some("failure"))
        .find_map(|note| note["message"].as_str())
        .and_then(host_words);
    let Some(job) = failed_job(jobs) else {
        return GateRun::NeverStarted { why, url };
    };
    let steps = job["steps"].as_array().map_or(&[][..], Vec::as_slice);
    if steps.is_empty() {
        return GateRun::NeverStarted { why, url };
    }
    GateRun::Broke {
        step: steps
            .iter()
            .find(|step| {
                matches!(
                    step["conclusion"].as_str(),
                    Some("failure" | "cancelled" | "timed_out")
                )
            })
            .and_then(|step| step["name"].as_str())
            .map(str::to_owned),
        why,
        out_of_time: out_of_time || job["conclusion"].as_str() == Some("timed_out"),
        url,
    }
}

/// The workflow's own state, when no run starts from it.
pub(crate) fn switched_off(state: &str, workflow: &str, record: &str) -> Option<GateRun> {
    match state {
        "disabled_manually" | "disabled_inactivity" | "disabled_fork" => {
            Some(GateRun::SwitchedOff {
                by_the_host: state != "disabled_manually",
                turn_on: format!("gh workflow enable {workflow} --repo {record}"),
            })
        }
        "deleted" => Some(GateRun::NoWorkflow {
            file: workflow.to_owned(),
        }),
        _ => None,
    }
}

/// The host's words as one line, without the full stop that the sentence
/// around them has, cut where they run long.
fn host_words(said: &str) -> Option<String> {
    let line = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_end_matches('.');
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= WORDS_MAX {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(WORDS_MAX - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const URL: &str = "https://github.com/acme/record/actions/runs/50459011794";

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn run(id: u64, event: &str, head: &str, ended: (&str, Option<&str>), created: &str) -> Value {
        json!({
            "id": id, "run_attempt": 1, "event": event, "head_sha": head,
            "status": ended.0, "conclusion": ended.1,
            "created_at": created, "run_started_at": created, "updated_at": created,
            "head_branch": if head == "m" { "main" } else { "declare/growth/notes" },
            "html_url": format!("https://github.com/acme/record/actions/runs/{id}"),
        })
    }

    fn listed(all: &[Value]) -> Vec<Run> {
        runs(&json!({ "workflow_runs": all }))
    }

    const FAILED: (&str, Option<&str>) = ("completed", Some("failure"));
    const GOING: (&str, Option<&str>) = ("in_progress", None);

    /// The job and the note of a run that GitHub gave no machine, as it
    /// answers, in short, for a private record whose account is at its limit.
    fn not_paid() -> (Value, Value) {
        (
            json!({ "total_count": 1, "jobs": [{
                "id": 155_694_023_805_u64, "name": "verify", "status": "completed",
                "conclusion": "failure", "steps": [], "runner_id": 0, "runner_name": "" }] }),
            json!([{
                "path": ".github", "start_line": 1, "annotation_level": "failure", "title": "",
                "message": "The job was not started because your spending limit needs to be increased.",
                "raw_details": "" }]),
        )
    }

    #[test]
    fn a_run_that_never_started_is_said_in_github_s_words() {
        let runs = listed(&[run(
            50_459_011_794,
            "pull_request_target",
            "b8a52cf",
            FAILED,
            "2026-12-19T07:18:12Z",
        )]);
        let found = latest(&runs, "b8a52cf", None).expect("its own run");
        assert_eq!(stands(found), None);
        let (jobs, notes) = not_paid();
        let never = failed(found, &jobs, &notes);
        assert_eq!(
            never.words(),
            "the gate's run never started. GitHub says: \"The job was not started because your spending limit needs to be increased\""
        );
        assert_eq!(
            never.next(Some(at("2026-12-19T07:40:30Z"))),
            "That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at 07:40 UTC"
        );
        assert!(never.is_everyone_s() && never.may_ask_again());
        // A workflow file that GitHub cannot start has no job at all.
        assert_eq!(
            failed(found, &json!({ "jobs": [] }), &json!([])),
            GateRun::NeverStarted {
                why: None,
                url: URL.into()
            }
        );
    }

    #[test]
    fn a_run_that_broke_off_names_its_step() {
        let runs = listed(&[run(
            50_459_011_794,
            "pull_request_target",
            "b8a52cf",
            FAILED,
            "2026-12-19T07:18:12Z",
        )]);
        let broke = failed(
            &runs[0],
            &json!({ "jobs": [{ "id": 1, "conclusion": "failure", "runner_name": "GitHub Actions 1000000011", "steps": [
                { "name": "Set up job", "conclusion": "success" },
                { "name": "The Tenir image", "conclusion": "failure" },
                { "name": "Complete job", "conclusion": "success" } ] }] }),
            &json!([{ "annotation_level": "failure", "message": "Process completed with exit code 1." }]),
        );
        assert_eq!(
            broke.words(),
            format!(
                "the gate's run started and broke off at its step \"The Tenir image\", before it gave a verdict. GitHub says: \"Process completed with exit code 1\". Its log is at {URL}"
            )
        );
        assert!(!broke.is_everyone_s() && broke.may_ask_again());
    }

    /// GitHub calls both cancelled: a run someone stopped, and one whose job
    /// ran out of its time.
    #[test]
    fn a_job_out_of_time_is_told_from_a_run_that_was_cancelled() {
        let runs = listed(&[run(
            50_459_011_794,
            "pull_request_target",
            "a",
            ("completed", Some("cancelled")),
            "2026-12-19T07:18:12Z",
        )]);
        assert_eq!(stands(&runs[0]), None);
        let ended = |note: &str| {
            failed(
                &runs[0],
                &json!({ "jobs": [{ "id": 1, "conclusion": "cancelled", "steps": [
                    { "name": "The gate", "conclusion": "cancelled" } ] }] }),
                &json!([{ "annotation_level": "failure", "message": note }]),
            )
            .words()
        };
        assert_eq!(
            ended("The job has exceeded the maximum execution time of 20m0s"),
            format!(
                "the gate's run started and ran out of time at its step \"The gate\", before it gave a verdict. GitHub says: \"The job has exceeded the maximum execution time of 20m0s\". Its log is at {URL}"
            )
        );
        assert_eq!(
            ended("The operation was canceled."),
            format!("the gate's run was cancelled before it gave a verdict ({URL})")
        );
    }

    /// A push to another branch starts a run that judges nothing, whatever
    /// becomes of it.
    #[test]
    fn a_push_elsewhere_says_nothing_of_the_gate() {
        let elsewhere = listed(&[run(1, "push", "a", FAILED, "2026-12-19T07:00:00Z")]);
        assert_eq!(last_telling(&elsewhere), None);
        let main = listed(&[run(2, "push", "m", FAILED, "2026-12-19T07:00:00Z")]);
        assert_eq!(last_telling(&main).map(|run| run.id), Some(2));
    }

    #[test]
    fn each_way_a_run_stands_reads_apart() {
        let mut said = std::collections::BTreeSet::new();
        let ways = [
            ("completed", Some("success")),
            ("completed", Some("skipped")),
            ("waiting", None),
            ("queued", None),
            ("in_progress", None),
        ];
        for way in ways {
            let runs = listed(&[run(
                1,
                "pull_request_target",
                "a",
                way,
                "2026-12-19T07:18:12Z",
            )]);
            let stood = stands(&runs[0]).expect("its line says it");
            assert!(said.insert(stood.words()), "{way:?}: {}", stood.words());
        }
        for state in ["disabled_manually", "disabled_inactivity", "deleted"] {
            let off = switched_off(state, "tenir-verify.yml", "acme/record").expect(state);
            assert!(!off.may_ask_again(), "{state}");
            assert!(said.insert(off.words()), "{state}");
        }
        assert_eq!(
            switched_off("active", "tenir-verify.yml", "acme/record"),
            None
        );
        assert!(said.insert(GateRun::NoRun.words()));
        let off = switched_off("disabled_manually", "tenir-verify.yml", "acme/record").unwrap();
        assert_eq!(
            off.next(None),
            "To switch it on: gh workflow enable tenir-verify.yml --repo acme/record. Tenir then asks for a run by itself"
        );
    }

    #[test]
    fn a_queue_is_worth_a_word_only_once_it_is_long() {
        let queued = GateRun::Queued {
            since: Some(at("2026-12-19T07:18:12Z")),
        };
        assert!(queued.is_under_way());
        assert!(!queued.is_worth_a_word(at("2026-12-19T07:20:00Z")));
        assert!(queued.is_worth_a_word(at("2026-12-19T07:24:00Z")));
        assert_eq!(
            queued.words(),
            "the gate's run is still queued on GitHub, since 07:18 UTC"
        );
        let running = GateRun::Running { since: None };
        assert!(!running.is_worth_a_word(at("2026-12-20T07:24:00Z")));
    }

    #[test]
    fn the_latest_run_that_could_judge_it_counts() {
        let own = run(
            1,
            "pull_request_target",
            "a",
            FAILED,
            "2026-12-19T07:00:00Z",
        );
        let other = run(2, "pull_request_target", "b", GOING, "2026-12-19T07:01:00Z");
        let elsewhere = run(
            3,
            "push",
            "a",
            ("completed", Some("skipped")),
            "2026-12-19T07:02:00Z",
        );
        let by_hand = run(4, "workflow_dispatch", "m", GOING, "2026-12-19T07:03:00Z");
        let id =
            |runs: &[Run], asked: Option<&AskedRun>| latest(runs, "a", asked).map(|run| run.id);
        let runs = listed(&[by_hand.clone(), elsewhere.clone(), other, own.clone()]);
        // Another's run, a push elsewhere, and a run by hand that may be for
        // another pull request say nothing of it.
        assert_eq!(id(&runs, None), Some(1));
        let asked = |id| AskedRun {
            id,
            at: at("2026-12-19T07:03:02Z"),
        };
        assert_eq!(id(&runs, Some(&asked(Some(4)))), Some(4));
        assert_eq!(id(&runs, Some(&asked(None))), Some(4));
        // Main moved after: that run judges every open pull request.
        for (way, counts) in [
            (GOING, 5),
            (FAILED, 5),
            (("completed", Some("cancelled")), 1),
            (("completed", Some("success")), 1),
            (("queued", None), 5),
        ] {
            let main = run(5, "push", "m", way, "2026-12-19T07:05:00Z");
            let runs = listed(&[main, elsewhere.clone(), own.clone()]);
            assert_eq!(id(&runs, None), Some(counts), "{way:?}");
        }
        assert_eq!(id(&listed(&[]), None), None);
    }

    #[test]
    fn long_words_of_the_host_are_one_line_and_cut() {
        assert_eq!(host_words(" a\n b. "), Some("a b".into()));
        assert_eq!(host_words(" . "), None);
        let long = host_words(&"word ".repeat(200)).unwrap();
        assert!(long.chars().count() <= WORDS_MAX && long.ends_with('…'));
    }
}
