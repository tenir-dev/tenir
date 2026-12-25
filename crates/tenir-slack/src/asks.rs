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

use tenir_chat::{Request, words};

use crate::api::{Post, Posted, Refused, Slack};
use crate::keeper::{Keeper, KeeperError, Prepare};
use crate::ledger::{Follow, Followed, Ledger, Shown};
use crate::mention::{Asks, Taken};
use crate::messages::{self, Reply};

/// How long a run is followed, in seconds.
const RUN_FOR: i64 = 6 * 60 * 60;
/// How long a pull request is followed, in seconds.
const CHANGE_FOR: i64 = 14 * 24 * 60 * 60;
/// How long after a request its end is late, in seconds: a late end is
/// said again as a line of its own, so that the person who asked hears it.
/// Slack tells nobody of a message that changes.
pub const LATE: i64 = 10 * 60;

/// Carries out in a person's name what needs it. Where the charter lets
/// Slack act for people, the Slack process has one.
pub trait ActsForPeople: Send + Sync {
    /// The reply for the thread, or nothing when the request's own message
    /// already says how it goes: the person connects GitHub, or was told
    /// alone why not.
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
    fn follow(&self, taken: &Taken<'_>, what: Followed, last: &str, address: Option<String>) {
        let follow = Follow {
            channel: taken.channel.to_owned(),
            thread: taken.thread.to_owned(),
            what,
            last: last.to_owned(),
            since: jiff::Timestamp::now().to_string(),
            message: taken.at.map(|at| Shown {
                ts: at.ts.clone(),
                head: taken.head.map(str::to_owned),
                expect: taken.expect.to_owned(),
                address,
            }),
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
                        None,
                    );
                    format!("I started the run {job}. I say here how it ends.").into()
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
            // Nobody's name makes a change to the charter Tenir's to make:
            // code says so, who can, and where the open decision is.
            Request::Amend {
                part,
                team,
                workload,
            } => {
                let (team, workload) = (team.as_deref(), workload.as_deref());
                let decision = workload.and_then(|w| taken.listing.open_decision(w));
                note!(
                    "refused {} a change to {}, named for the workload {}: {}",
                    taken.user,
                    words::charter_part(*part, team, workload),
                    workload.map_or_else(|| "none".to_owned(), |w| format!("{w:?}")),
                    decision
                        .and_then(|m| m.asked.as_ref())
                        .map_or_else(|| "no open decision".to_owned(), |a| a.id.clone())
                );
                let text = words::cannot_amend(*part, team, workload);
                match decision.and_then(|m| m.link.clone()) {
                    Some(link) => Reply::to(text, "Open the decision", link),
                    None => text.into(),
                }
            }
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
                            prepared.url.clone(),
                        );
                        let text = if prepared.updated {
                            format!(
                                "I updated #{}, {}, with the correction.",
                                prepared.number, prepared.title
                            )
                        } else {
                            format!(
                                "I opened #{}, {}. The gate judges it. I say here how it goes.",
                                prepared.number, prepared.title
                            )
                        };
                        let lines = std::iter::once(text).chain(prepared.card);
                        let text = lines.collect::<Vec<_>>().join("\n");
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
            request => by_hand(request, &taken.listing.cluster).into(),
        }
    }
}

fn unreachable_line() -> String {
    "I cannot act in your name here.".to_owned()
}

/// What to do instead, where Slack does not act in a person's name.
fn by_hand(request: &Request, cluster: &str) -> String {
    let several = format!("\nIf your computer knows several clusters, add --cluster {cluster}.");
    let instead = match request {
        Request::Declare { image, team, name } => format!(
            "A declaration is its team's to make. A member of {team} runs: tenir declare {image} --team {team} --name {name}{several}"
        ),
        Request::Decide { decision, option } => format!(
            "An answer is its owner's own. Answer on GitHub, or run: tenir decide {decision} {option}{several}"
        ),
        Request::Accept { workload } => format!(
            "Accepting is its team's own. Approve its pull request on GitHub, or run: tenir accept {workload}{several}"
        ),
        Request::Approve { change } => {
            format!("An approval is a person's own. Approve #{change} on GitHub.")
        }
        Request::Hold => format!(
            "Holding Tenir is for ops, in their own name. Run: tenir hold --cluster {cluster}"
        ),
        Request::Release => format!(
            "Releasing Tenir is for ops, in their own name. Run: tenir release --cluster {cluster}"
        ),
        Request::Run { .. }
        | Request::NewVersion { .. }
        | Request::Retire { .. }
        | Request::Amend { .. } => unreachable_line(),
    };
    format!("{instead}\nOps have not let Slack act in a person's name on this cluster.")
}

impl Asks for Desk {
    fn take<'a>(&'a self, taken: Taken<'a>) -> Pin<Box<dyn Future<Output = Reply> + Send + 'a>> {
        Box::pin(self.take_here(taken))
    }
}

/// Reports in each thread what changed since the last round, then files
/// the new follows, which the next round looks at: by then the request's
/// own message says it started, and a quick end cannot be drawn before it.
/// What ended, or has been followed long enough, is dropped.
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
    let mut kept = Vec::new();
    for mut follow in std::mem::take(&mut ledger.follows) {
        let age = follow
            .since
            .parse::<jiff::Timestamp>()
            .map_or(0, |since| now.as_second() - since.as_second());
        let (said, over) = match &follow.what {
            Followed::Run { workload, job } => match keeper.runs(workload).await {
                Ok(runs) => match runs.iter().find(|r| &r.job == job) {
                    Some(run) if run.state == "succeeded" || run.state == "failed" => {
                        let code = run
                            .result
                            .as_ref()
                            .and_then(|r| r.exit_code)
                            .filter(|_| run.state == "failed")
                            .map_or(String::new(), |code| format!(": exit code {code}"));
                        (
                            Some((
                                run.state.clone(),
                                format!("The run {job} of {workload} {}{code}.", run.state),
                            )),
                            true,
                        )
                    }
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
                        if let Some(said) = standing.not_judged() {
                            let stage = unjudged_stage(&said);
                            let new = stage != follow.last;
                            (new.then_some((stage, said)), age > CHANGE_FOR)
                        } else if stage == follow.last || standing.gate == "pending" {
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
            // An end that comes late is said again as a line, so that the
            // person who asked hears it.
            let late = over && age > LATE;
            if !stage_said(slack, &follow, &line, late).await {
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
    kept.extend(new);
    ledger.follows = kept;
}

/// What stays the same of why a pull request is not judged while Tenir asks
/// the gate again and again: without the runs' addresses, and without when
/// it asks next.
fn unjudged_stage(said: &str) -> String {
    let (why, _) = said.split_once(". Tenir ").unwrap_or((said, ""));
    why.split_whitespace()
        .filter(|word| !word.contains("://"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Says a stage of what is followed: in the request's own message, changed
/// in place, and also as a line in the thread when `late`; or as a line,
/// for a request without its own message. Whether it was said.
async fn stage_said(slack: &Slack, follow: &Follow, line: &str, late: bool) -> bool {
    let reply = match follow.message.as_ref().and_then(|m| m.address.as_deref()) {
        Some(address) => Reply::to(line, "Open on GitHub", address),
        None => Reply::from(line),
    };
    if let Some(shown) = &follow.message {
        let message = messages::request(shown.head.as_deref(), &shown.expect, &reply);
        let at = Posted {
            channel: follow.channel.clone(),
            ts: shown.ts.clone(),
        };
        match slack
            .change(&at, &message.text, Some(&message.blocks))
            .await
        {
            Ok(()) if !late => return true,
            Ok(()) => {}
            // Someone deleted it: the stage is said as a line instead.
            Err(Refused::MessageGone) => {}
            Err(_) => return false,
        }
    }
    let message = messages::reply(&reply);
    slack
        .post(&Post {
            channel: &follow.channel,
            text: &message.text,
            blocks: Some(&message.blocks),
            thread: Some(&follow.thread),
            ..Post::default()
        })
        .await
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use serde_json::{Value, json};
    use tenir_chat::{Asked, Choice, Listing, Matter, MatterKind};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn taken<'a>(request: &'a Request, act: bool) -> Taken<'a> {
        Taken {
            channel: "C1",
            thread: "1700000000.000100",
            user: "U7",
            request,
            act_for_people: act,
            at: None,
            head: None,
            expect: "",
            listing: &NO_LISTING,
        }
    }

    static NO_LISTING: std::sync::LazyLock<Listing> = std::sync::LazyLock::new(|| Listing {
        cluster: "lab".into(),
        ..Listing::default()
    });

    /// A request asked for in a thread, whose own message is the one at
    /// `at`.
    fn in_its_message<'a>(request: &'a Request, at: &'a Posted, listing: &'a Listing) -> Taken<'a> {
        Taken {
            at: Some(at),
            head: Some("One run of growth/release-notes, as asked."),
            expect: "The decision is still open, so I expect the same failure.",
            listing,
            ..taken(request, false)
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
            "I started the run release-notes-manual-1. I say here how it ends.".into()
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
        assert_eq!(
            ledger.follows.len(),
            1,
            "filed, and looked at from the next round"
        );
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

    /// A stand-in for Slack that takes every post and every change.
    async fn slack_standin() -> (MockServer, Slack) {
        let server = MockServer::start().await;
        for call in ["/chat.postMessage", "/chat.update"] {
            Mock::given(path(call))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "ok": true, "channel": "C1", "ts": "3" })),
                )
                .mount(&server)
                .await;
        }
        let slack = Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&server.uri());
        (server, slack)
    }

    async fn sent(server: &MockServer) -> Vec<(String, Value)> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.url.path().trim_start_matches('/').to_owned(),
                    serde_json::from_slice(&r.body).unwrap(),
                )
            })
            .collect()
    }

    async fn a_run_that_fails(keeper: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(
                ResponseTemplate::new(202)
                    .set_body_json(json!({ "job": "release-notes-manual-1" })),
            )
            .mount(keeper)
            .await;
        Mock::given(method("GET"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "job": "release-notes-manual-1", "state": "running" },
            ])))
            .up_to_n_times(1)
            .mount(keeper)
            .await;
        Mock::given(method("GET"))
            .and(path("/runs/growth/release-notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "job": "release-notes-manual-1", "state": "failed", "result": { "exitCode": 1 } },
            ])))
            .mount(keeper)
            .await;
    }

    #[tokio::test]
    async fn a_run_asked_for_in_a_thread_is_one_message_that_says_how_it_ends_in_place() {
        let keeper = MockServer::start().await;
        a_run_that_fails(&keeper).await;
        let desk = desk(&keeper);
        let request = Request::Run {
            workload: "growth/release-notes".into(),
        };
        let at = Posted {
            channel: "C1".into(),
            ts: "1700000000.000200".into(),
        };
        let listing = Listing::default();
        desk.take(in_its_message(&request, &at, &listing)).await;
        let (server, slack) = slack_standin().await;
        let mut ledger = Ledger::default();
        for _ in 0..3 {
            follow_round(
                &slack,
                &desk.keeper,
                &desk.inbox,
                &mut ledger,
                jiff::Timestamp::now(),
            )
            .await;
        }
        let sent = sent(&server).await;
        assert!(
            sent.iter().all(|(m, _)| m == "chat.update"),
            "no new line: {sent:#?}"
        );
        let [(_, change)] = sent.as_slice() else {
            panic!("its end, changed in place once: {sent:#?}");
        };
        assert_eq!(change["ts"], "1700000000.000200");
        assert_eq!(
            change["text"],
            "One run of growth/release-notes, as asked.\nThe decision is still open, so I expect the same failure.\nThe run release-notes-manual-1 of growth/release-notes failed: exit code 1."
        );
        assert!(ledger.follows.is_empty());
    }

    #[tokio::test]
    async fn an_end_that_comes_late_is_also_said_as_a_line() {
        let keeper = MockServer::start().await;
        a_run_that_fails(&keeper).await;
        let desk = desk(&keeper);
        let request = Request::Run {
            workload: "growth/release-notes".into(),
        };
        let at = Posted {
            channel: "C1".into(),
            ts: "1700000000.000200".into(),
        };
        let listing = Listing::default();
        desk.take(in_its_message(&request, &at, &listing)).await;
        let (server, slack) = slack_standin().await;
        let mut ledger = Ledger::default();
        let now = jiff::Timestamp::now();
        // The first round files the follow, the second finds it running.
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut ledger, now).await;
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut ledger, now).await;
        // Its end comes more than ten minutes after it was asked for.
        let later = now + jiff::SignedDuration::from_secs(LATE + 60);
        follow_round(&slack, &desk.keeper, &desk.inbox, &mut ledger, later).await;
        let sent = sent(&server).await;
        let methods: Vec<&str> = sent.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, ["chat.update", "chat.postMessage"], "{sent:#?}");
        assert_eq!(
            sent[1].1["text"],
            "The run release-notes-manual-1 of growth/release-notes failed: exit code 1."
        );
        assert_eq!(sent[1].1["thread_ts"], "1700000000.000100");
    }

    fn with_an_open_decision() -> Listing {
        Listing {
            cluster: "lab".into(),
            channels: vec!["C1".into()],
            act_for_people: false,
            matters: vec![Matter {
                key: "unmet/growth/nosy/first".into(),
                kind: MatterKind::Unmet,
                cluster: "lab".into(),
                workload: Some("growth/nosy".into()),
                since: "2026-11-24T11:38:00Z".into(),
                what: "Its run nosy-qhxlg: it exited with 1.".into(),
                likely_cause: None,
                doing: None,
                meanwhile: None,
                asked: Some(Asked {
                    id: "20261124t113910-growth-nosy-reach".into(),
                    owner: "ops".into(),
                    question: "nosy calls example.com, which growth's reach does not list.".into(),
                    options: vec![Choice {
                        id: "refuse".into(),
                        summary: "Keep the reach as it is.".into(),
                        cost: "Its runs keep failing if they still call example.com.".into(),
                    }],
                    given: None,
                    withdrawn: None,
                }),
                waiting: None,
                link: Some(
                    "https://github.com/acme/record/blob/main/decisions/20261124t113910-growth-nosy-reach.yaml"
                        .into(),
                ),
                ended: None,
            }],
        }
    }

    #[tokio::test]
    async fn a_change_to_the_charter_is_refused_in_code_s_words_with_the_way_to_its_decision() {
        let keeper = MockServer::start().await;
        let desk = desk(&keeper);
        let amend = Request::Amend {
            part: tenir_chat::CharterPart::Reach,
            team: Some("growth".into()),
            workload: Some("growth/nosy".into()),
        };
        let listing = with_an_open_decision();
        // Whoever asks, and with the switch on or off.
        for act in [false, true] {
            let said = desk
                .take(Taken {
                    listing: &listing,
                    ..taken(&amend, act)
                })
                .await;
            assert_eq!(
                said,
                Reply::to(
                    "I cannot change growth's reach: it is in the charter, which only ops change. Until they do, growth's reach stays as it is.",
                    "Open the decision",
                    "https://github.com/acme/record/blob/main/decisions/20261124t113910-growth-nosy-reach.yaml",
                )
            );
        }
        // Without an open decision, the words stand alone.
        let said = desk.take(taken(&amend, false)).await;
        assert_eq!(said.to, None);
        assert!(keeper.received_requests().await.unwrap().is_empty());
        assert!(desk.inbox.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_change_to_the_charter_is_named_in_code_s_words_whatever_the_model_wrote() {
        let keeper = MockServer::start().await;
        let desk = desk(&keeper);
        let listing = with_an_open_decision();
        let decision = Reply::to(
            "I cannot change growth's reach: it is in the charter, which only ops change. Until they do, growth's reach stays as it is.",
            "Open the decision",
            "https://github.com/acme/record/blob/main/decisions/20261124t113910-growth-nosy-reach.yaml",
        );
        // The model wrote what was asked as an action, and the workload as
        // it read it in the thread.
        for workload in [
            "nosy",
            "growth/nosy",
            "Growth/Nosy",
            "`growth/nosy`",
            "growth.nosy",
        ] {
            let amend: Request = serde_json::from_value(json!({
                "kind": "amend",
                "what": "add example.com to nosy's reach",
                "part": "reach",
                "team": "growth",
                "workload": workload,
            }))
            .unwrap();
            let said = desk
                .take(Taken {
                    listing: &listing,
                    ..taken(&amend, false)
                })
                .await;
            assert_eq!(said, decision, "{workload}");
        }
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

    /// While Tenir asks the gate again and again, the thread hears why no
    /// verdict comes once, not once for every time.
    #[tokio::test]
    async fn why_no_verdict_comes_is_said_once() {
        let never = |next: &str| {
            format!(
                "the gate's run never started. GitHub says: \"The spending limit is reached\". That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at {next} UTC"
            )
        };
        let again = format!(
            "{}21:20 UTC: the gate is judging it now",
            tenir_chat::words::ASKED_AGAIN
        );
        let keeper = MockServer::start().await;
        for (n, (gate, run)) in [
            ("pending", None),
            ("pending", Some(never("21:20"))),
            ("pending", Some(again)),
            ("pending", Some(never("21:30"))),
            ("passed", None),
        ]
        .into_iter()
        .enumerate()
        {
            let mut standing = json!({ "number": 31, "title": "t", "state": "open", "gate": gate });
            if let Some(run) = run {
                standing["gateRun"] = json!(run);
            }
            Mock::given(path("/change/31"))
                .respond_with(ResponseTemplate::new(200).set_body_json(standing))
                .up_to_n_times(1)
                .with_priority(u8::try_from(n + 1).unwrap())
                .mount(&keeper)
                .await;
        }
        let server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": true, "channel": "C1", "ts": "2" })),
            )
            .mount(&server)
            .await;
        let slack = Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&server.uri());
        let mut ledger = Ledger::default();
        ledger.follows.push(Follow {
            channel: "C1".into(),
            thread: "1700000000.000100".into(),
            what: Followed::Change {
                number: 31,
                title: "t".into(),
            },
            last: String::new(),
            since: jiff::Timestamp::now().to_string(),
            message: None,
        });
        let desk = desk(&keeper);
        for _ in 0..5 {
            let now = jiff::Timestamp::now();
            follow_round(&slack, &desk.keeper, &desk.inbox, &mut ledger, now).await;
        }
        let requests = server.received_requests().await.unwrap();
        let lines: Vec<String> = requests
            .iter()
            .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap()["text"].to_string())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert!(
            lines[0].contains("#31 is not judged yet: the gate's run never started. GitHub says: ")
        );
        assert!(lines[1].contains("The gate passed #31."));
    }

    #[tokio::test]
    async fn a_change_is_prepared_by_the_keeper_and_its_stages_are_said_once() {
        let keeper = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/prepare"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 31, "title": "Retire growth/triage", "url": "https://github.com/example/record/pull/31",
                "card": ["What goes: it."],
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
        assert!(said.text.ends_with("\nWhat goes: it."), "{said:?}");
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
        // The first round files the follow; the four after it read its
        // four stages.
        for _ in 0..5 {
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
            "An answer is its owner's own. Answer on GitHub, or run: tenir decide 20261120t070003-notes-memory raise\nIf your computer knows several clusters, add --cluster lab.\nOps have not let Slack act in a person's name on this cluster."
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
