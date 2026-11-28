// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A mention of Tenir. Where the charter lets Tenir live, it reads the whole
//! thread, shows "Thinking…" at once, and replaces it with the answer. What
//! it looks at in between shows in that same message. When the person asked
//! for something, that message becomes the request's own: what is done, in
//! code's words, and how it goes, changed in place.
//!
//! Tenir answers only a message that mentions it. One answer at a time in a
//! thread: a second mention waits for the first answer.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tenir_chat::{Line, Listing, Question, Request};
use tokio::sync::{RwLock, mpsc};

use crate::answers::Answers;
use crate::api::{Me, Post, Posted, Refused, Slack, Thread};
use crate::events::Mention;
use crate::messages::{self, Reply};

/// How often the "Thinking…" message changes at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(1500);

/// Something a person asked Tenir to do, in a thread.
#[derive(Debug, Clone, Copy)]
pub struct Taken<'a> {
    pub channel: &'a str,
    pub thread: &'a str,
    /// The person who asked, by Slack's id.
    pub user: &'a str,
    pub request: &'a Request,
    pub act_for_people: bool,
    /// The request's own message, which says how it goes in place.
    pub at: Option<&'a Posted>,
    /// What the message says first: what is done, in code's words.
    pub head: Option<&'a str>,
    /// What Tenir expects, in a sentence of the model's.
    pub expect: &'a str,
    /// The keeper's listing, as the mention found it: where a request
    /// leads, such as a workload's open decision.
    pub listing: &'a Listing,
}

type Taking<'a> = Pin<Box<dyn Future<Output = Reply> + Send + 'a>>;

/// Carries out what a person asked for, and says how it went in a line,
/// with where it leads when it opened something. An empty line means that
/// whoever took the request drew its message already.
pub trait Asks: Send + Sync {
    fn take<'a>(&'a self, taken: Taken<'a>) -> Taking<'a>;
}

/// What the Slack process needs to answer mentions.
pub struct Mentions {
    pub slack: Slack,
    pub me: Me,
    pub answers: Arc<dyn Answers>,
    pub asks: Option<Arc<dyn Asks>>,
    /// The keeper's latest listing: where Tenir lives.
    pub listing: Arc<RwLock<Listing>>,
    busy: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Mentions {
    pub fn new(
        slack: Slack,
        me: Me,
        answers: Arc<dyn Answers>,
        asks: Option<Arc<dyn Asks>>,
        listing: Arc<RwLock<Listing>>,
    ) -> Self {
        Self {
            slack,
            me,
            answers,
            asks,
            listing,
            busy: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Answers one mention.
    pub async fn handle(&self, mention: &Mention) -> Result<(), Refused> {
        let listing = self.listing.read().await.clone();
        let (cluster, act_for_people, lives_here) = (
            listing.cluster.clone(),
            listing.act_for_people,
            listing.channels.iter().any(|c| c == &mention.channel),
        );
        if !lives_here {
            note!(
                "a mention in the channel {}, which the charter does not name",
                mention.channel
            );
            return self
                .slack
                .tell_one(
                    &mention.channel,
                    &mention.user,
                    mention.thread.as_deref(),
                    &messages::not_set_up(&mention.channel),
                    None,
                )
                .await;
        }
        let thread_ts = mention.thread_ts().to_owned();
        let turn = self.turn(&mention.channel, &thread_ts);
        let _turn = turn.lock().await;

        let thread = match mention.thread {
            Some(_) => self.slack.thread(&mention.channel, &thread_ts).await?,
            None => Thread {
                messages: vec![crate::api::Said {
                    user: Some(mention.user.clone()),
                    bot_id: None,
                    text: mention.text.clone(),
                    ts: mention.ts.clone(),
                    metadata: None,
                }],
                cut: false,
            },
        };
        let question = self.question(&cluster, &thread, &mention.ts);

        let thinking = messages::thinking(&[]);
        let at = self
            .slack
            .post(&Post {
                channel: &mention.channel,
                text: &thinking.text,
                blocks: Some(&thinking.blocks),
                thread: Some(&thread_ts),
                ..Post::default()
            })
            .await?;

        let (progress, mut seen) = mpsc::channel::<String>(32);
        let answering = self.answers.answer(&question, progress);
        tokio::pin!(answering);
        let mut lines: Vec<String> = Vec::new();
        let mut shown = 0;
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        let answered = loop {
            tokio::select! {
                answered = &mut answering => break answered,
                Some(line) = seen.recv() => lines.push(line),
                _ = tick.tick() => {
                    if lines.len() > shown {
                        shown = lines.len();
                        let message = messages::thinking(&lines);
                        // A change that fails here is no reason to stop.
                        let _ = self.slack.change(&at, &message.text, Some(&message.blocks)).await;
                    }
                }
            }
        };
        let request = match answered {
            // An answer that names a request becomes the request's own
            // message, which code writes.
            Ok(answer) if answer.request.is_some() => answer.request.map(|r| (r, answer.text)),
            Ok(answer) => {
                let message = messages::answer(&answer);
                self.slack
                    .change(&at, &message.text, Some(&message.blocks))
                    .await?;
                note!("answered in {}, thread {thread_ts}", mention.channel);
                None
            }
            Err(why) => {
                let message = messages::failed();
                self.slack
                    .change(&at, &message.text, Some(&message.blocks))
                    .await?;
                note!(
                    "could not answer in {}, thread {thread_ts}: {why}",
                    mention.channel
                );
                None
            }
        };
        if let Some((request, expect)) = request {
            note!(
                "{} asked to {} in {}, thread {thread_ts}",
                mention.user,
                crate::people::what(&request),
                mention.channel
            );
            let head = messages::asked(&request);
            // A refusal of code's stands alone, with nothing of the model's.
            let expect = if head.is_some() {
                expect
            } else {
                String::new()
            };
            if head.is_some() {
                let message = messages::request(head.as_deref(), &expect, &Reply::default());
                self.slack
                    .change(&at, &message.text, Some(&message.blocks))
                    .await?;
            }
            let said = match &self.asks {
                Some(asks) => {
                    asks.take(Taken {
                        channel: &mention.channel,
                        thread: &thread_ts,
                        user: &mention.user,
                        request: &request,
                        act_for_people,
                        at: Some(&at),
                        head: head.as_deref(),
                        expect: &expect,
                        listing: &listing,
                    })
                    .await
                }
                None => "I cannot carry that out from Slack here.".into(),
            };
            // An empty line: whoever took the request drew its message.
            if !said.is_empty() {
                let message = messages::request(head.as_deref(), &expect, &said);
                self.slack
                    .change(&at, &message.text, Some(&message.blocks))
                    .await?;
            }
        }
        Ok(())
    }

    /// The lock that keeps a thread to one answer at a time.
    fn turn(&self, channel: &str, thread: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut busy = self
            .busy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Threads nobody waits on are forgotten.
        busy.retain(|_, lock| Arc::strong_count(lock) > 1);
        busy.entry(format!("{channel} {thread}"))
            .or_default()
            .clone()
    }

    /// The thread as the agent reads it, up to the mention: people by an
    /// opaque name, Tenir as `tenir`, and the mention of Tenir as its name.
    fn question(&self, cluster: &str, thread: &Thread, upto: &str) -> Question {
        let mut people: HashMap<String, String> = HashMap::new();
        let mention = format!("<@{}>", self.me.user_id);
        let mut lines = Vec::new();
        for said in &thread.messages {
            let tenir = said.user.as_deref() == Some(self.me.user_id.as_str())
                || (said.bot_id.is_some() && said.bot_id == self.me.bot_id);
            let who = if tenir {
                "tenir".to_owned()
            } else if let Some(user) = &said.user {
                let next = people.len() + 1;
                people
                    .entry(user.clone())
                    .or_insert_with(|| format!("person-{next}"))
                    .clone()
            } else {
                "an app".to_owned()
            };
            lines.push(Line {
                who,
                text: said.text.replace(&mention, "@tenir-dev"),
            });
            if said.ts == upto {
                break;
            }
        }
        Question {
            cluster: cluster.to_owned(),
            thread: lines,
            cut: thread.cut,
            page: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use serde_json::{Value, json};
    use tenir_chat::Answer;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Answers with a fixed text, after telling what it looks at.
    struct Fixed {
        answer: Answer,
        asked: std::sync::Mutex<Vec<Question>>,
    }

    impl Answers for Fixed {
        fn answer<'a>(
            &'a self,
            question: &'a Question,
            progress: mpsc::Sender<String>,
        ) -> Pin<Box<dyn Future<Output = Result<Answer, String>> + Send + 'a>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(question.clone());
                let _ = progress.send("reading events".into()).await;
                Ok(self.answer.clone())
            })
        }
    }

    struct Refusing;

    impl Answers for Refusing {
        fn answer<'a>(
            &'a self,
            _: &'a Question,
            _: mpsc::Sender<String>,
        ) -> Pin<Box<dyn Future<Output = Result<Answer, String>> + Send + 'a>> {
            Box::pin(async {
                Err(
                    "the answer job did not finish: agent.internal: Max iterations (12) exceeded"
                        .to_owned(),
                )
            })
        }
    }

    struct Noting(std::sync::Mutex<Vec<String>>);

    impl Asks for Noting {
        fn take<'a>(&'a self, taken: Taken<'a>) -> Taking<'a> {
            Box::pin(async move {
                self.0.lock().unwrap().push(format!("{:?}", taken.request));
                "Started release-notes-1.".into()
            })
        }
    }

    async fn slack() -> (MockServer, Slack) {
        let server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "channel": "C1", "ts": "1700000099.000100",
            })))
            .mount(&server)
            .await;
        for method in ["/chat.update", "/chat.postEphemeral"] {
            Mock::given(path(method))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
                .mount(&server)
                .await;
        }
        Mock::given(path("/conversations.replies"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "messages": [
                    { "user": "U7", "text": "<@UTENIR> why did release-notes fail?", "ts": "1" },
                    { "bot_id": "BTENIR", "text": "Its run called a refused host.", "ts": "2" },
                    { "user": "U8", "text": "is that the new version?", "ts": "3" },
                    { "user": "U7", "text": "<@UTENIR> and what does adding it cost?", "ts": "4" },
                    { "user": "U8", "text": "said after the mention", "ts": "5" },
                ],
                "response_metadata": { "next_cursor": "" },
            })))
            .mount(&server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb-test"), None).at(&server.uri());
        (server, slack)
    }

    fn me() -> Me {
        Me {
            user_id: "UTENIR".into(),
            team: "T1".into(),
            bot_id: Some("BTENIR".into()),
        }
    }

    fn listing(act: bool) -> Arc<RwLock<Listing>> {
        Arc::new(RwLock::new(Listing {
            cluster: "lab".into(),
            channels: vec!["C1".into()],
            act_for_people: act,
            matters: Vec::new(),
        }))
    }

    fn mention(channel: &str, thread: Option<&str>) -> Mention {
        Mention {
            channel: channel.into(),
            user: "U7".into(),
            text: "<@UTENIR> and what does adding it cost?".into(),
            ts: "4".into(),
            thread: thread.map(str::to_owned),
        }
    }

    async fn calls(server: &MockServer) -> Vec<(String, Value)> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let body = serde_json::from_slice(&r.body)
                    .unwrap_or_else(|_| json!(String::from_utf8_lossy(&r.body)));
                (r.url.path().trim_start_matches('/').to_owned(), body)
            })
            .collect()
    }

    #[tokio::test]
    async fn a_mention_reads_the_thread_and_ends_as_one_answer_in_it() {
        let (server, slack) = slack().await;
        let fixed = Arc::new(Fixed {
            answer: Answer {
                text: "Every growth workload could then reach that host.".into(),
                sources: vec!["growth's reach in the charter".into()],
                ..Answer::default()
            },
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let mentions = Mentions::new(slack, me(), fixed.clone(), None, listing(false));
        mentions.handle(&mention("C1", Some("1"))).await.unwrap();

        let asked = fixed.asked.lock().unwrap().clone();
        let thread: Vec<(&str, &str)> = asked[0]
            .thread
            .iter()
            .map(|l| (l.who.as_str(), l.text.as_str()))
            .collect();
        assert_eq!(
            thread,
            [
                ("person-1", "@tenir-dev why did release-notes fail?"),
                ("tenir", "Its run called a refused host."),
                ("person-2", "is that the new version?"),
                ("person-1", "@tenir-dev and what does adding it cost?"),
            ]
        );
        assert_eq!(asked[0].cluster, "lab");

        let calls = calls(&server).await;
        let methods: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods.first(), Some(&"conversations.replies"));
        assert_eq!(methods[1], "chat.postMessage");
        assert_eq!(calls[1].1["text"], "Thinking…");
        assert_eq!(calls[1].1["thread_ts"], "1");
        let (_, last) = calls.last().unwrap();
        assert_eq!(last["ts"], "1700000099.000100");
        // It explains nothing, so it has no "From" line.
        assert_eq!(
            last["text"],
            "Every growth workload could then reach that host."
        );
    }

    #[tokio::test]
    async fn a_mention_at_the_top_of_a_channel_is_answered_in_its_own_thread() {
        let (server, slack) = slack().await;
        let fixed = Arc::new(Fixed {
            answer: Answer {
                text: "It waits for room.".into(),
                ..Answer::default()
            },
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let mentions = Mentions::new(slack, me(), fixed.clone(), None, listing(false));
        mentions.handle(&mention("C1", None)).await.unwrap();
        let calls = calls(&server).await;
        assert!(calls.iter().all(|(m, _)| m != "conversations.replies"));
        assert_eq!(calls[0].1["thread_ts"], "4");
        assert_eq!(fixed.asked.lock().unwrap()[0].thread.len(), 1);
    }

    #[tokio::test]
    async fn a_mention_where_the_charter_does_not_let_tenir_live_gets_one_private_answer() {
        let (server, slack) = slack().await;
        let fixed = Arc::new(Fixed {
            answer: Answer::default(),
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let mentions = Mentions::new(slack, me(), fixed.clone(), None, listing(false));
        mentions.handle(&mention("C9", None)).await.unwrap();
        let calls = calls(&server).await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "chat.postEphemeral");
        assert_eq!(calls[0].1["user"], "U7");
        assert!(
            calls[0].1["text"].as_str().unwrap().contains("its id, C9,"),
            "{}",
            calls[0].1
        );
        assert!(fixed.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_model_that_fails_ends_in_plain_words_with_a_way_forward() {
        let (server, slack) = slack().await;
        let mentions = Mentions::new(slack, me(), Arc::new(Refusing), None, listing(false));
        mentions.handle(&mention("C1", Some("1"))).await.unwrap();
        let calls = calls(&server).await;
        let (_, last) = calls.last().unwrap();
        assert_eq!(
            last["text"],
            "I stopped before I could answer. Ask me again, one thing at a time, or open the console, which shows the same workloads, runs and decisions."
        );
        // The engine's error is for the log, not for the channel.
        assert!(
            calls
                .iter()
                .all(|(_, b)| !b.to_string().contains("Max iterations")),
            "{calls:#?}"
        );
    }

    #[tokio::test]
    async fn a_request_becomes_its_own_message_which_says_how_it_goes_in_place() {
        let (server, slack) = slack().await;
        let fixed = Arc::new(Fixed {
            answer: Answer {
                text: "Its decision is open, so I expect the same failure. It calls a host its reach does not list.".into(),
                request: Some(Request::Run {
                    workload: "growth/release-notes".into(),
                }),
                ..Answer::default()
            },
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let noting = Arc::new(Noting(std::sync::Mutex::new(Vec::new())));
        let mentions = Mentions::new(slack, me(), fixed, Some(noting.clone()), listing(false));
        mentions.handle(&mention("C1", Some("1"))).await.unwrap();
        assert_eq!(
            noting.0.lock().unwrap().as_slice(),
            ["Run { workload: \"growth/release-notes\" }"]
        );
        let calls = calls(&server).await;
        let posts = calls
            .iter()
            .filter(|(m, _)| m == "chat.postMessage")
            .count();
        assert_eq!(posts, 1, "only Thinking… is posted: {calls:#?}");
        let changes: Vec<&Value> = calls
            .iter()
            .filter(|(m, _)| m == "chat.update")
            .map(|(_, b)| b)
            .collect();
        // What is done, in code's words, and the model's first sentence;
        // then the same message with how it went.
        assert_eq!(
            changes[0]["text"],
            "One run of growth/release-notes, as asked.\nIts decision is open, so I expect the same failure."
        );
        let (_, last) = calls.last().unwrap();
        assert_eq!(last["ts"], "1700000099.000100");
        assert_eq!(
            last["text"],
            "One run of growth/release-notes, as asked.\nIts decision is open, so I expect the same failure.\nStarted release-notes-1."
        );
    }

    #[tokio::test]
    async fn a_change_to_the_charter_is_refused_in_code_s_words_alone() {
        let (server, slack) = slack().await;
        let fixed = Arc::new(Fixed {
            answer: Answer {
                text: "I will add example.com to the reach.".into(),
                request: Some(Request::Amend {
                    part: tenir_chat::CharterPart::Reach,
                    team: Some("growth".into()),
                    workload: Some("growth/nosy".into()),
                }),
                ..Answer::default()
            },
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let desk = Arc::new(crate::asks::Desk {
            keeper: crate::keeper::Keeper::new(reqwest::Client::new(), "http://127.0.0.1:9", None),
            inbox: Arc::new(std::sync::Mutex::new(Vec::new())),
            people: None,
        });
        let mentions = Mentions::new(slack, me(), fixed, Some(desk), listing(true));
        mentions.handle(&mention("C1", Some("1"))).await.unwrap();
        let calls = calls(&server).await;
        let (_, last) = calls.last().unwrap();
        assert_eq!(
            last["text"],
            "I cannot change growth's reach: it is in the charter, which only ops change. Until they do, growth's reach stays as it is."
        );
        assert!(
            calls
                .iter()
                .all(|(_, b)| !b.to_string().contains("I will add")),
            "nothing of the model's is said with code's refusal: {calls:#?}"
        );
    }
}
