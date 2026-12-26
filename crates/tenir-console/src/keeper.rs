// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper, as the console reads it inside the cluster: its state, its
//! matters, the record as its last tick read it, a workload's runs and one
//! run's log, and what someone asks it for.
//!
//! Nothing it answers is kept. What the console remembers is when the
//! keeper last answered at all, so that a page can say since when it has
//! not, and never shows an old answer as a live one.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tenir_api::leaving::Leaving;
use tenir_chat::{Listing, Matter, Request};
use tenir_record::values::WorkloadRef;

use crate::Secret;

/// How long a page waits for the keeper.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long a prepared change may take: the keeper opens it at the Git
/// host meanwhile.
const PREPARING: Duration = Duration::from_secs(90);

/// Why the keeper gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeeperError {
    /// It did not answer, or not as it should. `since` is when it last
    /// did, if ever since the console started.
    #[error("the keeper did not answer: {why}")]
    Silent {
        since: Option<Timestamp>,
        why: String,
    },
    /// It answered, and refused, in its own words.
    #[error("{why}")]
    Refused { status: u16, why: String },
}

/// The keeper's report, as far as the pages read it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub version: String,
    pub cluster: String,
    pub ticks: u64,
    /// The outcome of the last tick, with its `status`.
    pub last: Value,
    /// When the last tick ended.
    pub at: Option<String>,
    pub components: Vec<Component>,
    pub workloads: Vec<Workload>,
    pub decisions: Vec<DecisionItem>,
    pub blocked: Vec<String>,
    pub changes: Vec<Change>,
    pub changelog: Vec<ChangelogLine>,
    pub matters: Vec<Matter>,
    /// Tenir's changes that a person closed without a merge, and that it
    /// would go on with.
    pub closed: Vec<Closed>,
}

/// A change of Tenir's that a person closed without a merge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Closed {
    /// Its pull request, when the keeper knows it.
    pub number: Option<u64>,
    pub title: String,
    /// What a person does to let Tenir go on, in the keeper's words.
    pub way_back: String,
}

/// A workload, with its state and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Workload {
    pub workload: String,
    /// Its type, as its file names it. Empty where the keeper does not know.
    #[serde(rename = "type")]
    pub kind: String,
    pub state: String,
    pub because: String,
    pub card: Vec<CardLine>,
    pub change: Option<u64>,
    pub decisions: Vec<WorkloadDecision>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CardLine {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadDecision {
    pub id: String,
    pub owner: String,
    pub question: String,
    pub fallback: String,
    pub opened_at: String,
}

/// A component of the platform.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Component {
    pub name: String,
    pub version: String,
    pub reason: String,
    pub workloads: Vec<String>,
    pub pin: Option<String>,
    pub changing: Option<String>,
}

/// An open decision, in either of its forms, as the keeper writes it: the
/// form in camel case, its fields as they are named.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", tag = "form")]
pub enum DecisionItem {
    Change {
        change: u64,
        title: String,
        #[serde(alias = "waitsFor")]
        waits_for: String,
        /// Its kind in words, such as "a new team".
        #[serde(default)]
        kind: String,
    },
    Choice {
        id: String,
        owner: String,
        question: String,
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        fallback: String,
        #[serde(default, alias = "openedAt")]
        opened_at: String,
    },
}

/// An open pull request on the record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Change {
    pub number: u64,
    pub title: String,
    pub author: String,
    /// `passed`, `pending` or why it failed.
    pub gate: String,
    /// While no verdict is coming: how the gate's run stands, and what
    /// follows, in the keeper's words.
    #[serde(rename = "gateRun")]
    pub gate_run: Option<String>,
}

impl Change {
    /// That no verdict is coming for it as things are, with why.
    pub fn not_judged(&self) -> Option<String> {
        self.gate_run
            .as_deref()
            .map(|why| tenir_chat::words::not_judged(&[self.number], self.gate != "pending", why))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChangelogLine {
    pub id: String,
    pub summary: String,
    pub opened_at: String,
    pub outcome: Option<String>,
}

/// A run, as the keeper lists it. The end of its log is not read here: it
/// is read only when someone opens it, through the keeper's filter.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Run {
    pub job: String,
    pub started: Option<String>,
    /// `waiting`, `running`, `succeeded` or `failed`.
    pub state: String,
    pub result: Option<RunResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunResult {
    pub outcome: String,
    pub exit_code: Option<i32>,
    pub ran_for_seconds: Option<f64>,
    pub peak_memory_bytes: u64,
    pub memory_limit: Option<String>,
    pub scenario: Option<String>,
}

/// The end of one run's log.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RunLog {
    pub run: String,
    pub state: String,
    pub log: Option<String>,
}

/// The pull request the keeper opened or updated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Prepared {
    pub number: u64,
    pub title: String,
    pub url: Option<String>,
    pub updated: bool,
}

/// Where a pull request stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Standing {
    pub number: u64,
    pub title: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    /// `passed`, `pending`, or what the gate said.
    pub gate: String,
    /// While no verdict is coming: how the gate's run stands, and what
    /// follows, in the keeper's words.
    #[serde(rename = "gateRun")]
    pub gate_run: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Asked<'a> {
    request: &'a Request,
    asked_by: &'a str,
}

#[derive(Debug, Deserialize)]
struct Started {
    job: String,
}

#[derive(Debug, Deserialize)]
struct Files {
    files: BTreeMap<String, String>,
}

/// The keeper's address, the token it knows the console by, and when it
/// last answered.
pub struct Keeper {
    http: reqwest::Client,
    base: String,
    token: Option<Secret>,
    patience: Duration,
    started: Timestamp,
    answered: Mutex<Option<Timestamp>>,
}

impl Keeper {
    pub fn new(http: reqwest::Client, base: &str, token: Option<Secret>) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
            patience: PATIENCE,
            started: Timestamp::now(),
            answered: Mutex::new(None),
        }
    }

    /// How long a page waits for the keeper, instead of ten seconds.
    #[must_use]
    pub fn patient(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// When the console started, for a keeper that never answered it.
    pub fn started(&self) -> Timestamp {
        self.started
    }

    /// When the keeper last answered, if it has since the console started.
    pub fn answered(&self) -> Option<Timestamp> {
        *self
            .answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn heard(&self) {
        *self
            .answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Timestamp::now());
    }

    fn silent(&self, why: String) -> KeeperError {
        KeeperError::Silent {
            since: self.answered(),
            why,
        }
    }

    /// The keeper's report of its last tick.
    pub async fn status(&self) -> Result<Status, KeeperError> {
        self.get("/status").await
    }

    /// The matters, and whether people act in the console in their own
    /// name, as the charter on the record's main branch says.
    pub async fn listing(&self) -> Result<Listing, KeeperError> {
        self.get("/matters").await
    }

    /// The record as the keeper's last tick read it: the files the pages
    /// show.
    pub async fn record(&self) -> Result<tenir_record::Snapshot, KeeperError> {
        let files: Files = self.get("/record").await?;
        let (record, _) = tenir_record::Snapshot::from_files(
            files
                .files
                .into_iter()
                .map(|(path, text)| (path, text.into_bytes()))
                .collect(),
        );
        Ok(record)
    }

    /// A workload's runs, the latest first.
    pub async fn runs(&self, workload: &str) -> Result<Vec<Run>, KeeperError> {
        let (team, name) = split(workload)?;
        self.get(&format!("/runs/{team}/{name}")).await
    }

    /// The end of one run's log, read from the cluster now.
    pub async fn log(&self, workload: &str, run: &str) -> Result<RunLog, KeeperError> {
        let (team, name) = split(workload)?;
        if run.is_empty()
            || !run
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(KeeperError::Refused {
                status: 400,
                why: format!("{run:?} is not a run's name"),
            });
        }
        self.get(&format!("/runs/{team}/{name}/{run}/log")).await
    }

    /// Starts a run that `login` asked for, and names its Job.
    pub async fn start_run(&self, workload: &str, login: &str) -> Result<String, KeeperError> {
        let (team, name) = split(workload)?;
        let request = self
            .request(reqwest::Method::POST, &format!("/runs/{team}/{name}"))
            .timeout(self.patience)
            .json(&serde_json::json!({ "askedBy": login }));
        let started: Started = self.send(request).await?;
        Ok(started.job)
    }

    /// Has the keeper prepare a change in Tenir's own name, for `login`.
    pub async fn prepare(&self, request: &Request, login: &str) -> Result<Prepared, KeeperError> {
        let request = self
            .request(reqwest::Method::POST, "/prepare")
            .timeout(PREPARING)
            .json(&Asked {
                request,
                asked_by: login,
            });
        self.send(request).await
    }

    /// The card of a model's retirement, with who still calls it. None for
    /// another workload.
    pub async fn leaving(&self, workload: &WorkloadRef) -> Result<Vec<String>, KeeperError> {
        let leaving: Leaving = self.get(&format!("/workloads/{workload}/leaving")).await?;
        Ok(leaving.card)
    }

    /// Where a pull request stands.
    pub async fn standing(&self, number: u64) -> Result<Standing, KeeperError> {
        self.get(&format!("/change/{number}")).await
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        match &self.token {
            Some(token) => request.bearer_auth(token.expose()),
            None => request,
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, KeeperError> {
        let request = self
            .request(reqwest::Method::GET, path)
            .timeout(self.patience);
        self.send(request).await
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, KeeperError> {
        let answer = request.send().await.map_err(|e| {
            self.silent(if e.is_timeout() {
                "it did not answer in time".to_owned()
            } else {
                "it could not be reached".to_owned()
            })
        })?;
        let status = answer.status();
        let body = answer
            .bytes()
            .await
            .map_err(|_| self.silent("its answer was cut".to_owned()))?;
        if status.is_success() {
            let read: T = serde_json::from_slice(&body)
                .map_err(|_| self.silent("its answer was not one the console reads".to_owned()))?;
            self.heard();
            return Ok(read);
        }
        let why = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned));
        match why {
            Some(why) => {
                self.heard();
                Err(KeeperError::Refused {
                    status: status.as_u16(),
                    why,
                })
            }
            None if status == reqwest::StatusCode::UNAUTHORIZED => {
                self.heard();
                Err(KeeperError::Refused {
                    status: 401,
                    why: "the keeper does not know the console's token: the Secret tenir-console-keeper is missing or differs".into(),
                })
            }
            None => Err(self.silent(format!("it answered {status}"))),
        }
    }
}

/// `<team>` and `<name>` of a workload, as the keeper's paths take them.
fn split(workload: &str) -> Result<(&str, &str), KeeperError> {
    workload
        .split_once('/')
        .filter(|(team, name)| {
            let fine = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            };
            fine(team) && fine(name)
        })
        .ok_or_else(|| KeeperError::Refused {
            status: 400,
            why: format!("{workload:?} is not a workload such as growth/release-notes"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn keeper(at: &str) -> Keeper {
        Keeper::new(
            reqwest::Client::new(),
            at,
            Some(Secret::new("console-to-keeper")),
        )
    }

    #[tokio::test]
    async fn each_endpoint_is_read_with_the_console_s_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/matters"))
            .and(header("authorization", "Bearer console-to-keeper"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "cluster": "lab", "channels": [], "actForPeople": true, "matters": [],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "version": "0.5.0", "cluster": "lab", "ticks": 3,
                "last": { "status": "idle", "revision": "3f9c2e1" },
                "at": "2026-11-24T07:00:31Z",
                "workloads": [{ "workload": "growth/notes", "state": "kept", "because": "its scenarios passed" }],
                "decisions": [
                    { "form": "change", "change": 16, "title": "Place growth/x on lab", "waits_for": "approval from ops (avery)" },
                    { "form": "choice", "id": "d1", "owner": "ops", "question": "Raise it?", "options": [], "fallback": "Runs continue.", "opened_at": "2026-11-20T07:00:03Z" },
                ],
                "somethingNew": true,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/record"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "files": { "charter/lab.yaml": "not a charter" },
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/runs/growth/notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "job": "notes-1", "started": "2026-11-24T07:00:00Z", "state": "succeeded",
                  "result": { "outcome": "exited", "exitCode": 0, "ranForSeconds": 4.2, "peakMemoryBytes": 1024, "logTail": "never read here" } },
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/runs/growth/notes/notes-1/log"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({ "run": "notes-1", "state": "succeeded", "log": "done" }),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/runs/growth/notes"))
            .and(body_json(json!({ "askedBy": "alice" })))
            .respond_with(ResponseTemplate::new(202).set_body_json(json!({ "job": "notes-2" })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/prepare"))
            .and(body_json(json!({ "request": { "kind": "retire", "workload": "growth/notes" }, "askedBy": "alice" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 31, "title": "Retire growth/notes", "url": "https://github.com/acme/record/pull/31", "updated": false,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/change/31"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 31, "title": "Retire growth/notes", "state": "open", "gate": "pending",
            })))
            .mount(&server)
            .await;

        let keeper = keeper(&server.uri());
        assert!(keeper.answered().is_none());
        assert!(keeper.listing().await.unwrap().act_for_people);
        let status = keeper.status().await.unwrap();
        assert_eq!(status.last["status"], "idle");
        assert_eq!(status.workloads[0].state, "kept");
        assert_eq!(status.decisions.len(), 2);
        assert!(keeper.record().await.unwrap().charters.is_empty());
        let runs = keeper.runs("growth/notes").await.unwrap();
        assert_eq!(runs[0].result.as_ref().unwrap().exit_code, Some(0));
        assert_eq!(
            keeper
                .log("growth/notes", "notes-1")
                .await
                .unwrap()
                .log
                .as_deref(),
            Some("done")
        );
        assert_eq!(
            keeper.start_run("growth/notes", "alice").await.unwrap(),
            "notes-2"
        );
        let prepared = keeper
            .prepare(
                &Request::Retire {
                    workload: "growth/notes".into(),
                },
                "alice",
            )
            .await
            .unwrap();
        assert_eq!(prepared.number, 31);
        assert_eq!(keeper.standing(31).await.unwrap().gate, "pending");
        assert!(keeper.answered().is_some());
        for request in server.received_requests().await.unwrap() {
            assert_eq!(
                request.headers.get("authorization").unwrap(),
                "Bearer console-to-keeper"
            );
        }
    }

    #[tokio::test]
    async fn a_keeper_that_is_down_slow_or_wrong_says_since_when() {
        // Down: nothing listens.
        let down = keeper("http://127.0.0.1:1");
        match down.status().await {
            Err(KeeperError::Silent { since: None, why }) => {
                assert_eq!(why, "it could not be reached");
            }
            other => panic!("{other:?}"),
        }
        // Wrong, after a good answer: it said something else than its
        // report, and the console names the last time it did answer.
        let server = MockServer::start().await;
        Mock::given(path("/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "cluster": "lab" })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/status"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>a proxy's page</html>"))
            .mount(&server)
            .await;
        let wrong = keeper(&server.uri());
        wrong.status().await.unwrap();
        let heard = wrong.answered().unwrap();
        match wrong.status().await {
            Err(KeeperError::Silent { since, why }) => {
                assert_eq!(since, Some(heard));
                assert_eq!(why, "its answer was not one the console reads");
            }
            other => panic!("{other:?}"),
        }
        // Slow: it answers after the console stopped waiting.
        let slow = MockServer::start().await;
        Mock::given(path("/status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({}))
                    .set_delay(Duration::from_secs(3)),
            )
            .mount(&slow)
            .await;
        match keeper(&slow.uri())
            .patient(Duration::from_millis(300))
            .status()
            .await
        {
            Err(KeeperError::Silent { why, .. }) => assert_eq!(why, "it did not answer in time"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_refusal_comes_back_in_the_keeper_s_words() {
        let server = MockServer::start().await;
        Mock::given(path("/runs/growth/notes"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "error": "growth/notes has a run under way, notes-1; its runs do not overlap",
            })))
            .mount(&server)
            .await;
        Mock::given(path("/matters"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let keeper = keeper(&server.uri());
        assert_eq!(
            keeper.start_run("growth/notes", "alice").await,
            Err(KeeperError::Refused {
                status: 409,
                why: "growth/notes has a run under way, notes-1; its runs do not overlap".into()
            })
        );
        match keeper.listing().await {
            Err(KeeperError::Refused { status: 401, why }) => {
                assert!(why.contains("tenir-console-keeper"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            keeper.runs("../etc").await,
            Err(KeeperError::Refused { status: 400, .. })
        ));
        assert!(matches!(
            keeper.log("growth/notes", "../../record").await,
            Err(KeeperError::Refused { status: 400, .. })
        ));
    }
}
