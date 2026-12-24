// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Reads from GitHub how the gate's run on a pull request stands, with few
//! requests: the runs and the workflow's state are read once in a while for
//! every pull request together, and why a run failed once for that run.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use octocrab::Octocrab;
use serde_json::{Value, json};
use tenir_record::values::Timestamp;

use crate::Error;
use crate::gate_run::{
    AskedRun, GateRun, RUN_IS_LATE, Run, failed, failed_job, last_telling, latest, runs, stands,
    started_by, switched_off,
};
use crate::github::host;

/// How long one reading of the runs serves the keeper, which looks at every
/// pull request at each of its ticks.
pub(crate) const FRESH: Duration = Duration::from_secs(60);

/// How long GitHub may take to list a run that was asked for.
const LISTED_WITHIN: i64 = 2 * 60;

/// How long after a run ended its verdict may still be missing from what was
/// read of the pull request.
const POSTED_WITHIN: i64 = 2 * 60;

/// The runs that one reading lists.
const PAGE: usize = 100;

/// What was read before, and what was asked for.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    runs: Option<(Instant, Vec<Run>)>,
    /// The runs of heads that the page of the latest runs no longer holds.
    older: BTreeMap<String, Vec<Run>>,
    state: Option<(Instant, Option<GateRun>)>,
    /// Why a run failed, by its id and attempt: that no longer changes.
    failed: BTreeMap<(u64, u64), GateRun>,
    /// The run last asked for one pull request, with the head it was last
    /// looked at, and for all of them.
    asked: BTreeMap<u64, (Option<String>, AskedRun)>,
    asked_for_all: Option<AskedRun>,
    /// The head each pull request was last looked at.
    heads: BTreeMap<u64, String>,
    /// When a head was first looked at.
    first: BTreeMap<String, Timestamp>,
}

impl Seen {
    /// Keeps the run that was asked for `number`, or for every open pull
    /// request. The next look reads the runs again.
    pub(crate) fn asked(&mut self, number: Option<u64>, run: AskedRun) {
        match number {
            Some(number) => {
                let head = self.heads.get(&number).cloned();
                self.asked.insert(number, (head, run));
            }
            None => self.asked_for_all = Some(run),
        }
        self.runs = None;
    }

    /// Notes that `head` is there since `at` at the latest.
    pub(crate) fn sees(&mut self, head: &str, at: Timestamp) {
        self.first.entry(head.to_owned()).or_insert(at);
    }

    /// The runs asked for that judge `number` at `head`: its own, then the
    /// one for all. One that was asked for before the head was there judged
    /// another.
    fn asked_for(&self, number: u64, head: &str) -> [Option<&AskedRun>; 2] {
        let own = self
            .asked
            .get(&number)
            .filter(|(at, _)| at.as_ref().is_none_or(|at| at == head))
            .map(|(_, asked)| asked);
        let all = self.asked_for_all.as_ref().filter(|asked| {
            self.first
                .get(head)
                .is_some_and(|first| asked.at.as_jiff() >= first.as_jiff())
        });
        [own, all]
    }

    /// The later of them.
    fn last_asked(&self, number: u64, head: &str) -> Option<&AskedRun> {
        self.asked_for(number, head)
            .into_iter()
            .flatten()
            .max_by_key(|asked| asked.at.as_jiff())
    }

    /// Whether a run gave the verdict that `number` was asked to have again:
    /// one of those asked for, or a later one that judged them all.
    fn judged_since(&self, number: u64, head: &str) -> bool {
        let asked = self.asked_for(number, head);
        let Some(from) = asked.into_iter().flatten().next() else {
            return false;
        };
        let runs = self.runs.as_ref().map_or(&[][..], |(_, runs)| &runs[..]);
        let theirs: Vec<u64> = asked
            .into_iter()
            .flatten()
            .filter_map(|asked| started_by(runs, asked))
            .map(|run| run.id)
            .collect();
        runs.iter()
            .filter(|run| run.is_for_all() || theirs.contains(&run.id))
            .any(|run| run.ended_well_since(from.at))
    }
}

/// Where the gate's workflow is.
pub(crate) struct Look<'a> {
    pub client: &'a Octocrab,
    /// `/repos/<owner>/<repo>`.
    pub base: &'a str,
    /// Its file, `tenir-verify.yml`.
    pub workflow: &'a str,
    /// How long one reading serves.
    pub fresh: Duration,
}

impl Look<'_> {
    /// How the gate's run on pull request `number` stands at `head`, or
    /// `None` when there is nothing to say of it yet. With `judged`, the
    /// head has a verdict already and another was asked for: only that run
    /// counts.
    pub(crate) async fn at(
        &self,
        seen: &mut Seen,
        number: u64,
        head: &str,
        judged: bool,
    ) -> Result<Option<GateRun>, Error> {
        let now = Timestamp::now();
        // The run of a head that was not there at the last reading is not in
        // it either.
        if !seen.first.contains_key(head)
            && let Some((_, runs)) = &seen.runs
            && latest(runs, head, None).is_none()
        {
            seen.runs = None;
        }
        let first = *seen.first.entry(head.to_owned()).or_insert(now);
        seen.heads.insert(number, head.to_owned());
        self.read_runs(seen).await?;
        let listed = seen.runs.as_ref().map_or(&[][..], |(_, runs)| &runs[..]);
        if judged && seen.judged_since(number, head) {
            return Ok(None);
        }
        let asked = seen.last_asked(number, head);
        let own = if judged { "" } else { head };
        let mut found = latest(listed, own, asked).cloned();
        if found.is_none() && !judged && listed.len() >= PAGE {
            found = latest(&self.older(seen, head).await?, head, None).cloned();
        }
        // GitHub may list a run a little after it was asked for.
        if let Some(asked) = seen.last_asked(number, head)
            && now.as_jiff().as_second() - asked.at.as_jiff().as_second() < LISTED_WITHIN
            && seen
                .runs
                .as_ref()
                .is_none_or(|(_, runs)| started_by(runs, asked).is_none())
        {
            return Ok(Some(GateRun::Queued {
                since: Some(asked.at),
            }));
        }
        let stood = match &found {
            None => None,
            Some(run) => Some(match stands(run) {
                Some(stood) => stood,
                None => self.why(seen, run).await?,
            }),
        };
        if let Some(stood) = &stood
            && (stood.is_under_way() || matches!(stood, GateRun::AwaitsReview { .. }))
        {
            return Ok(Some(stood.clone()));
        }
        if let Some(off) = self.off(seen).await? {
            return Ok(Some(off));
        }
        if matches!(stood, Some(GateRun::Silent { .. }))
            && found.is_some_and(|run| run.ended_within(POSTED_WITHIN, now))
        {
            return Ok(None);
        }
        if judged {
            // A run that ended well left the verdict that stands.
            return Ok(stood.filter(|stood| !matches!(stood, GateRun::Silent { .. })));
        }
        if stood.is_some() {
            return Ok(stood);
        }
        let waited = now.as_jiff().as_second() - first.as_jiff().as_second();
        Ok((waited >= RUN_IS_LATE).then_some(GateRun::NoRun))
    }

    /// What keeps the gate from judging any pull request now: its workflow is
    /// off, or the latest of its runs that ended with something to say never
    /// started.
    pub(crate) async fn for_anyone(&self, seen: &mut Seen) -> Result<Option<GateRun>, Error> {
        if let Some(off) = self.off(seen).await? {
            return Ok(Some(off));
        }
        self.read_runs(seen).await?;
        let last = seen
            .runs
            .as_ref()
            .and_then(|(_, runs)| last_telling(runs))
            .cloned();
        let Some(run) = last.filter(|run| stands(run).is_none()) else {
            return Ok(None);
        };
        let why = self.why(seen, &run).await?;
        Ok(matches!(why, GateRun::NeverStarted { .. }).then_some(why))
    }

    async fn get(&self, route: String) -> Result<Value, octocrab::Error> {
        self.client
            .get(format!("{}/actions/{route}", self.base), None::<&()>)
            .await
    }

    async fn read_runs(&self, seen: &mut Seen) -> Result<(), Error> {
        if seen
            .runs
            .as_ref()
            .is_some_and(|(read, _)| read.elapsed() < self.fresh)
        {
            return Ok(());
        }
        let answer = self
            .get(format!("workflows/{}/runs?per_page={PAGE}", self.workflow))
            .await;
        let read = match answer {
            Ok(answer) => runs(&answer),
            // No such workflow: its state says so.
            Err(e) if not_there(&e) => Vec::new(),
            Err(e) => return Err(host(e)),
        };
        seen.runs = Some((Instant::now(), read));
        Ok(())
    }

    /// The runs of `head` itself, once the latest runs no longer hold them.
    async fn older(&self, seen: &mut Seen, head: &str) -> Result<Vec<Run>, Error> {
        if let Some(runs) = seen.older.get(head) {
            return Ok(runs.clone());
        }
        let found = runs(
            &self
                .get(format!(
                    "workflows/{}/runs?event=pull_request_target&head_sha={head}&per_page=10",
                    self.workflow
                ))
                .await
                .map_err(host)?,
        );
        // One that is under way, or not there yet, is read again.
        if !found.is_empty() && found.iter().all(Run::ended) {
            seen.older.insert(head.to_owned(), found.clone());
        }
        Ok(found)
    }

    /// Why a run that failed did: its job, and GitHub's notes on that job.
    async fn why(&self, seen: &mut Seen, run: &Run) -> Result<GateRun, Error> {
        let key = (run.id, run.attempt);
        if let Some(why) = seen.failed.get(&key) {
            return Ok(why.clone());
        }
        let jobs = self
            .get(format!("runs/{}/jobs?per_page=100", run.id))
            .await
            .map_err(host)?;
        // A job's id is its check run's. Without the notes the run is told
        // all the same, only without GitHub's words.
        let notes = match failed_job(&jobs).and_then(|job| job["id"].as_u64()) {
            Some(job) => self
                .client
                .get(
                    format!("{}/check-runs/{job}/annotations", self.base),
                    None::<&()>,
                )
                .await
                .ok(),
            None => Some(json!([])),
        };
        let why = failed(run, &jobs, notes.as_ref().unwrap_or(&Value::Null));
        if notes.is_some() {
            seen.failed.insert(key, why.clone());
        }
        Ok(why)
    }

    /// Why no run starts at all, when the workflow is off or gone.
    async fn off(&self, seen: &mut Seen) -> Result<Option<GateRun>, Error> {
        if let Some((read, off)) = &seen.state
            && read.elapsed() < self.fresh
        {
            return Ok(off.clone());
        }
        let record = self.base.trim_start_matches("/repos/");
        let off = match self.get(format!("workflows/{}", self.workflow)).await {
            Ok(workflow) => switched_off(
                workflow["state"].as_str().unwrap_or_default(),
                self.workflow,
                record,
            ),
            // Gone, or hidden from this token: only the list tells.
            Err(e) if not_there(&e) => match self.get("workflows?per_page=100".to_owned()).await {
                Ok(all) => {
                    let there = all["workflows"].as_array().is_none_or(|all| {
                        all.iter().any(|w| {
                            w["path"]
                                .as_str()
                                .is_some_and(|p| p.ends_with(&format!("/{}", self.workflow)))
                        })
                    });
                    (!there).then(|| GateRun::NoWorkflow {
                        file: self.workflow.to_owned(),
                    })
                }
                Err(_) => None,
            },
            Err(e) => return Err(host(e)),
        };
        seen.state = Some((Instant::now(), off.clone()));
        Ok(off)
    }
}

fn not_there(e: &octocrab::Error) -> bool {
    matches!(e, octocrab::Error::GitHub { source, .. } if source.status_code.as_u16() == 404)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wiremock::matchers::{any, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const RUNS: &str = "/repos/acme/record/actions/workflows/tenir-verify.yml/runs";

    /// A moment so many seconds ago, as GitHub writes one.
    fn ago(seconds: u64) -> Timestamp {
        let at = Timestamp::now()
            .as_jiff()
            .checked_sub(Duration::from_secs(seconds))
            .unwrap();
        Timestamp::from_jiff(at)
    }

    fn run(id: u64, event: &str, head: &str, ended: Option<&str>, at: Timestamp) -> Value {
        json!({
            "id": id, "run_attempt": 1, "event": event, "head_sha": head,
            "head_branch": if head == "main" { "main" } else { "tenir/x" },
            "status": if ended.is_some() { "completed" } else { "in_progress" },
            "conclusion": ended,
            "created_at": at.to_string(), "run_started_at": at.to_string(),
            "updated_at": at.to_string(),
            "html_url": format!("https://github.com/acme/record/actions/runs/{id}"),
        })
    }

    /// GitHub, with the runs it lists. No failed job of its has a step.
    struct Record {
        server: MockServer,
        client: Octocrab,
        runs: Arc<Mutex<Vec<Value>>>,
        seen: Seen,
    }

    impl Record {
        async fn new() -> Self {
            let server = MockServer::start().await;
            let runs: Arc<Mutex<Vec<Value>>> = Arc::default();
            let listed = runs.clone();
            Mock::given(path(RUNS))
                .respond_with(move |request: &Request| {
                    let head = request
                        .url
                        .query_pairs()
                        .find(|(name, _)| name == "head_sha")
                        .map(|(_, head)| head.into_owned());
                    let runs: Vec<Value> = listed
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|run| head.as_ref().is_none_or(|h| run["head_sha"] == **h))
                        .take(PAGE)
                        .cloned()
                        .collect();
                    ResponseTemplate::new(200).set_body_json(json!({ "workflow_runs": runs }))
                })
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "state": "active", "jobs": [{ "conclusion": "failure", "steps": [] }] })))
                .mount(&server)
                .await;
            let client = Octocrab::builder()
                .base_uri(server.uri())
                .unwrap()
                .build()
                .unwrap();
            Self {
                server,
                client,
                runs,
                seen: Seen::default(),
            }
        }

        fn lists(&self, runs: Vec<Value>) {
            *self.runs.lock().unwrap() = runs;
        }

        async fn at(&mut self, head: &str) -> Option<GateRun> {
            self.standing(head, false).await
        }

        async fn standing(&mut self, head: &str, judged: bool) -> Option<GateRun> {
            Look {
                client: &self.client,
                base: "/repos/acme/record",
                workflow: "tenir-verify.yml",
                fresh: Duration::ZERO,
            }
            .at(&mut self.seen, 12, head, judged)
            .await
            .unwrap()
        }
    }

    /// The run that was asked for while the old head waited judged the old
    /// head: it says nothing of the one that was pushed since.
    #[tokio::test]
    async fn a_run_asked_for_before_a_push_says_nothing_of_the_new_head() {
        for number in [None, Some(12)] {
            let mut record = Record::new().await;
            record.seen.sees("old", ago(3600));
            record.at("old").await;
            record.lists(vec![run(
                7,
                "workflow_dispatch",
                "main",
                Some("failure"),
                ago(1800),
            )]);
            record.seen.asked(
                number,
                AskedRun {
                    id: Some(7),
                    at: ago(1800),
                },
            );
            assert!(matches!(
                record.at("old").await,
                Some(GateRun::NeverStarted { .. })
            ));
            assert_eq!(record.at("new").await, None);
        }
    }

    /// Approved, and judged again since: it still fails, as when the approval
    /// is not the one the charter asks for. That is its verdict, whatever
    /// becomes of the next runs.
    #[tokio::test]
    async fn a_verdict_given_again_is_not_waited_for() {
        let mut record = Record::new().await;
        record.seen.sees("a", ago(3600));
        let asked = |id, at| AskedRun { id: Some(id), at };
        let own = |ended| run(7, "workflow_dispatch", "main", Some(ended), ago(1800));
        record.lists(vec![own("failure")]);
        record.seen.asked(Some(12), asked(7, ago(1800)));
        assert!(matches!(
            record.standing("a", true).await,
            Some(GateRun::NeverStarted { .. })
        ));
        let later = run(8, "schedule", "main", Some("failure"), ago(900));
        record.lists(vec![later.clone(), own("success")]);
        assert_eq!(record.standing("a", true).await, None);
        // Nor when the gate was asked for all the others since.
        record.seen.asked(None, asked(8, ago(900)));
        assert_eq!(record.standing("a", true).await, None);
        // A run for all that ended well gave it as well.
        let main = run(9, "push", "main", Some("success"), ago(600));
        record.lists(vec![main, later, own("failure")]);
        assert_eq!(record.standing("a", true).await, None);
    }

    /// The pull request was read a moment before the run posted its verdict.
    #[tokio::test]
    async fn a_run_that_has_just_ended_well_is_not_called_silent() {
        let mut record = Record::new().await;
        let ended = |at| vec![run(7, "pull_request_target", "a", Some("success"), at)];
        record.lists(ended(ago(20)));
        assert_eq!(record.at("a").await, None);
        record.lists(ended(ago(600)));
        assert!(matches!(record.at("a").await, Some(GateRun::Silent { .. })));
    }

    /// A pull request whose run is no longer on the first page: its run is
    /// read by its head, again while it goes on, and once when it is over.
    #[tokio::test]
    async fn a_run_off_the_first_page_is_read_until_it_is_over() {
        let mut record = Record::new().await;
        let with = |own: Value| {
            let mut all: Vec<Value> = (0..PAGE as u64)
                .map(|n| {
                    run(
                        100 + n,
                        "pull_request_target",
                        "b",
                        Some("success"),
                        ago(60),
                    )
                })
                .collect();
            all.push(own);
            all
        };
        let own = |ended| run(7, "pull_request_target", "a", ended, ago(900));
        record.lists(with(own(None)));
        assert!(matches!(
            record.at("a").await,
            Some(GateRun::Running { .. })
        ));
        record.lists(with(own(Some("failure"))));
        for _ in 0..3 {
            assert!(matches!(
                record.at("a").await,
                Some(GateRun::NeverStarted { .. })
            ));
        }
        let by_head = record
            .server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.query().is_some_and(|q| q.contains("head_sha=a")))
            .count();
        assert_eq!(by_head, 2);
    }
}
