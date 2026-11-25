// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a person asked Tenir to do in a thread, carried out, and reported
//! on in that thread until it ends.
//!
//! Anyone in a channel the charter names may have Tenir start a run of an
//! accepted workload, or prepare a new version or a retirement as Tenir's
//! own pull request. What needs a person's own name, such as a declaration,
//! an approval or an answer, is done in that person's name where the
//! charter lets Slack act for people, and otherwise on GitHub or with the
//! command line, which Tenir names.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tenir_chat::Request;

use crate::api::{Post, Slack};
use crate::keeper::{Keeper, KeeperError, Prepare};
use crate::ledger::{Follow, Followed, Ledger};
use crate::mention::{Asks, Taken};
use crate::messages::{self, Reply};

/// How long a run is followed, in seconds.
const RUN_FOR: i64 = 6 * 60 * 60;
/// How long a pull request is followed, in seconds.
const CHANGE_FOR: i64 = 14 * 24 * 60 * 60;

/// Carries out in a person's name what needs it. Where the charter lets
/// Slack act for people, the Slack process has one.
pub trait ActsForPeople: Send + Sync {
    /// The reply for the thread, or nothing when the person alone was told
    /// why not.
    fn act<'a>(
        &'a self,
        taken: Taken<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send + 'a>>;
}

/// What asks are carried out with.
pub struct Desk {
    pub keeper: Keeper,
    /// New follows, which the next round files in the ledger.
    pub inbox: Arc<Mutex<Vec<Follow>>>,
    pub people: Option<Arc<dyn ActsForPeople>>,
}

impl Desk {
    fn follow(&self, taken: &Taken<'_>, what: Followed, last: &str) {
        let follow = Follow {
            channel: taken.channel.to_owned(),
            thread: taken.thread.to_owned(),
            what,
            last: last.to_owned(),
            since: jiff::Timestamp::now().to_string(),
        };
        self.inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(follow);
    }

    async fn take_here(&self, taken: Taken<'_>) -> Reply {
        let in_their_name = taken.act_for_people && self.people.is_some();
        match taken.request {
            Request::Run { workload } => match self.keeper.start_run(workload).await {
                Ok(job) => {
                    note!("started the run {job} of {workload} for {}", taken.user);
                    self.follow(
                        &taken,
                        Followed::Run {
                            workload: workload.clone(),
                            job: job.clone(),
                        },
                        "started",
                    );
                    format!("I started the run {job} of {workload}. I say here how it ends.").into()
                }
                Err(KeeperError::Refused(why)) => {
                    note!("the keeper did not start a run of {workload}: {why}");
                    format!("I did not start a run: {why}").into()
                }
                Err(e) => {
                    note!("could not start a run of {workload}: {e}");
                    format!("I could not start a run: {e}").into()
                }
            },
            Request::NewVersion { .. } | Request::Retire { .. } if !in_their_name => {
                let asked = Prepare {
                    request: taken.request.clone(),
                    asked_by: taken.user.to_owned(),
                    channel: taken.channel.to_owned(),
                };
                match self.keeper.prepare(&asked).await {
                    Ok(prepared) => {
                        note!(
                            "{} #{}, {}, for {}",
                            if prepared.updated {
                                "updated"
                            } else {
                                "opened"
                            },
                            prepared.number,
                            prepared.title,
                            taken.user
                        );
                        self.follow(
                            &taken,
                            Followed::Change {
                                number: prepared.number,
                                title: prepared.title.clone(),
                            },
                            "opened",
                        );
                        let text = if prepared.updated {
                            format!(
                                "I updated #{}, {}, with the correction.",
                                prepared.number, prepared.title
                            )
                        } else {
                            format!(
                                "I opened #{}, {}. The gate judges it, and a person the charter names approves it on GitHub. I say here how it goes.",
                                prepared.number, prepared.title
                            )
                        };
                        match prepared.url {
                            Some(url) => Reply::to(text, "Open on GitHub", url),
                            None => text.into(),
                        }
                    }
                    Err(KeeperError::Refused(why)) => {
                        note!("the keeper did not prepare a change: {why}");
                        format!("I did not prepare it: {why}").into()
                    }
                    Err(e) => {
                        note!("could not prepare a change: {e}");
                        format!("I could not prepare it: {e}").into()
                    }
                }
            }
            _ if in_their_name => match &self.people {
                Some(people) => people.act(taken).await.unwrap_or_default(),
                None => unreachable_line().into(),
            },
            request => by_hand(request).into(),
        }
    }
}

fn unreachable_line() -> String {
    "I cannot act in your name here.".to_owned()
}

/// What to do instead, where Slack does not act in a person's name.
fn by_hand(request: &Request) -> String {
    let instead = match request {
        Request::Declare { image, team, name } => format!(
            "A declaration is its team's to make. A member of {team} runs: tenir declare {image} --team {team} --name {name}"
        ),
        Request::Decide { decision, option } => format!(
            "An answer is its owner's own. Answer on GitHub, or run: tenir decide {decision} {option}"
        ),
        Request::Accept { workload } => format!(
            "Accepting is its team's own. Approve its pull request on GitHub, or run: tenir accept {workload}"
        ),
        Request::Approve { change } => {
            format!("An approval is a person's own. Approve #{change} on GitHub.")
        }
        Request::Hold => "Holding Tenir is for ops, in their own name. Run: tenir hold".to_owned(),
        Request::Release => {
            "Releasing Tenir is for ops, in their own name. Run: tenir release".to_owned()
        }
        Request::Run { .. } | Request::NewVersion { .. } | Request::Retire { .. } => {
            unreachable_line()
        }
    };
    format!("{instead}\nOps have not let Slack act in a person's name on this cluster.")
}

impl Asks for Desk {
    fn take<'a>(&'a self, taken: Taken<'a>) -> Pin<Box<dyn Future<Output = Reply> + Send + 'a>> {
        Box::pin(self.take_here(taken))
    }
}

/// Files new follows, then reports in each thread what changed since the
/// last round. What ended, or has been followed long enough, is dropped.
pub async fn follow_round(
    slack: &Slack,
    keeper: &Keeper,
    inbox: &Mutex<Vec<Follow>>,
    ledger: &mut Ledger,
    now: jiff::Timestamp,
) {
    let new: Vec<Follow> = std::mem::take(
        &mut *inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    ledger.follows.extend(new);
    let mut kept = Vec::new();
    for mut follow in std::mem::take(&mut ledger.follows) {
        let age = follow
            .since
            .parse::<jiff::Timestamp>()
            .map_or(0, |since| now.as_second() - since.as_second());
        let (said, over) = match &follow.what {
            Followed::Run { workload, job } => match keeper.runs(workload).await {
                Ok(runs) => match runs.iter().find(|r| &r.job == job) {
                    Some(run) if run.state == "succeeded" || run.state == "failed" => (
                        Some((
                            run.state.clone(),
                            format!("The run {job} of {workload} {}.", run.state),
                        )),
                        true,
                    ),
                    Some(run) if run.state == "waiting" && follow.last != "waiting" => (
                        Some((
                            "waiting".into(),
                            format!("The run {job} waits for room in its team's share."),
                        )),
                        age > RUN_FOR,
                    ),
                    Some(_) => (None, age > RUN_FOR),
                    None => (None, age > RUN_FOR),
                },
                Err(_) => (None, age > RUN_FOR),
            },
            Followed::Change { number, title } => match keeper.standing(*number).await {
                Ok(standing) => match standing.state.as_str() {
                    "merged" => (
                        Some(("merged".into(), format!("#{number}, {title}, is merged."))),
                        true,
                    ),
                    "closed" => (
                        Some((
                            "closed".into(),
                            format!("#{number}, {title}, was closed without a merge."),
                        )),
                        true,
                    ),
                    _ => {
                        let stage = format!("gate {}", standing.gate);
                        if stage == follow.last || standing.gate == "pending" {
                            (None, age > CHANGE_FOR)
                        } else if standing.gate == "passed" {
                            (
                                Some((stage, format!("The gate passed #{number}."))),
                                age > CHANGE_FOR,
                            )
                        } else {
                            (
                                Some((stage, format!("The gate on #{number}: {}", standing.gate))),
                                age > CHANGE_FOR,
                            )
                        }
                    }
                },
                Err(_) => (None, age > CHANGE_FOR),
            },
        };
        if let Some((stage, line)) = said {
            let message = messages::line(&line);
            let posted = slack
                .post(&Post {
                    channel: &follow.channel,
                    text: &message.text,
                    blocks: Some(&message.blocks),
                    thread: Some(&follow.thread),
                    ..Post::default()
                })
                .await;
            if posted.is_err() {
                // Said again at the next round.
                kept.push(follow);
                continue;
            }
            note!(
                "said in {}, thread {}: {line}",
                follow.channel,
                follow.thread
            );
            follow.last = stage;
        }
        if !over {
            kept.push(follow);
        }
    }
    ledger.follows = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn taken<'a>(request: &'a Request, act: bool) -> Taken<'a> {
        Taken {
            channel: "C1",
            thread: "1700000000.000100",
            user: "U7",
            request,
            act_for_people: act,
        }
    }

    fn desk(keeper: &MockServer) -> Desk {
        Desk {
            keeper: Keeper::new(reqwest::Client::new(), &keeper.uri(), Some(Token::new("k"))),
            inbox: Arc::new(Mutex::new(Vec::new())),
            people: None,
        }
    }

    #[tokio::test]
    async fn a_run_is_started_and_followed_until_it_ends() {
        let keeper = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(
                ResponseTemplate::new(202)
                    .set_body_json(json!({ "job": "release-notes-manual-1" })),
            )
            .mount(&keeper)
            .await;
        let desk = desk(&keeper);
        let request = Request::Run {
            workload: "growth/release-notes".into(),
        };
        let said = desk.take(taken(&request, false)).await;
        assert_eq!(
            said,
            "I started the run release-notes-manual-1 of growth/release-notes. I say here how it ends."
                .into()
        );

        let slack_server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": true, "channel": "C1", "ts": "2" })),
            )
            .mount(&slack_server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&slack_server.uri());
        Mock::given(method("GET"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "job": "release-notes-manual-1", "state": "running" },
            ])))
            .up_to_n_times(1)
            .mount(&keeper)
            .await;
        Mock::given(method("GET"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "job": "release-notes-manual-1", "state": "succeeded" },
            ])))
            .mount(&keeper)
            .await;
        let mut ledger = Ledger::default();
        let now = jiff::Timestamp::now();
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut ledger, now).await;
        assert_eq!(ledger.follows.len(), 1, "still running");
        let saved: Ledger = serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
        let mut after_restart = saved;
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut after_restart, now).await;
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut after_restart, now).await;
        assert!(after_restart.follows.is_empty());
        let posts: Vec<Value> = slack_server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        assert_eq!(posts.len(), 1, "the end is said once");
        assert_eq!(
            posts[0]["text"],
            "The run release-notes-manual-1 of growth/release-notes succeeded."
        );
        assert_eq!(posts[0]["thread_ts"], "1700000000.000100");
    }

    #[tokio::test]
    async fn a_run_that_cannot_start_says_why() {
        let keeper = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "error": "growth/release-notes has a run under way, release-notes-1; its runs do not overlap",
            })))
            .mount(&keeper)
            .await;
        let desk = desk(&keeper);
        let request = Request::Run {
            workload: "growth/release-notes".into(),
        };
        assert_eq!(
            desk.take(taken(&request, false)).await,
            "I did not start a run: growth/release-notes has a run under way, release-notes-1; its runs do not overlap"
                .into()
        );
        assert!(desk.inbox.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_change_is_prepared_by_the_keeper_and_its_stages_are_said_once() {
        let keeper = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/prepare"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 31, "title": "Retire growth/triage", "url": "https://github.com/example/record/pull/31",
            })))
            .mount(&keeper)
            .await;
        for (n, (state, gate)) in [
            ("open", "pending"),
            ("open", "waits for approval from growth (alice)"),
            ("open", "waits for approval from growth (alice)"),
            ("merged", "passed"),
        ]
        .into_iter()
        .enumerate()
        {
            Mock::given(path("/change/31"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "number": 31, "title": "Retire growth/triage", "state": state, "gate": gate,
                })))
                .up_to_n_times(1)
                .with_priority(u8::try_from(n + 1).unwrap())
                .mount(&keeper)
                .await;
        }
        let desk = desk(&keeper);
        let request = Request::Retire {
            workload: "growth/triage".into(),
        };
        let said = desk.take(taken(&request, false)).await;
        assert!(
            said.text
                .starts_with("I opened #31, Retire growth/triage. The gate judges it"),
            "{said:?}"
        );
        // The pull request opens from a button beside the line.
        assert_eq!(
            said.to,
            Some(messages::Way {
                label: "Open on GitHub".into(),
                address: "https://github.com/example/record/pull/31".into(),
            })
        );
        let sent: Value =
            serde_json::from_slice(&keeper.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(
            sent,
            json!({ "request": { "kind": "retire", "workload": "growth/triage" }, "askedBy": "U7", "channel": "C1" })
        );

        let slack_server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": true, "channel": "C1", "ts": "2" })),
            )
            .mount(&slack_server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&slack_server.uri());
        let mut ledger = Ledger::default();
        for _ in 0..4 {
            follow_round(
                &slack,
                &desk.keeper,
                &desk.inbox,
                &mut ledger,
                jiff::Timestamp::now(),
            )
            .await;
        }
        let lines: Vec<String> = slack_server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                serde_json::from_slice::<Value>(&r.body).unwrap()["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            lines,
            [
                "The gate on #31: waits for approval from growth (alice)",
                "#31, Retire growth/triage, is merged."
            ]
        );
        assert!(ledger.follows.is_empty());
    }

    #[tokio::test]
    async fn what_needs_a_person_s_own_name_is_named_for_the_command_line_when_slack_may_not_act() {
        let keeper = MockServer::start().await;
        let desk = desk(&keeper);
        let decide = Request::Decide {
            decision: "20261120t070003-notes-memory".into(),
            option: "raise".into(),
        };
        let said = desk.take(taken(&decide, false)).await;
        assert_eq!(
            said,
            "An answer is its owner's own. Answer on GitHub, or run: tenir decide 20261120t070003-notes-memory raise\nOps have not let Slack act in a person's name on this cluster."
                .into()
        );
        let declare = Request::Declare {
            image: "ghcr.io/acme/x:1".into(),
            team: "growth".into(),
            name: "x".into(),
        };
        assert!(
            desk.take(taken(&declare, false))
                .await
                .text
                .contains("tenir declare ghcr.io/acme/x:1 --team growth --name x")
        );
        assert!(keeper.received_requests().await.unwrap().is_empty());
    }
}
