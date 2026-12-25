// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Acting in a person's own name, where the charter lets Slack do it. A
//! person connects GitHub once, by the device flow of the team's own
//! `tenir` GitHub App, and from then on what they ask for, and what they
//! click, is done as them at the Git host: their own pull request, their
//! own approval. The charter is asked first, and a refusal is shown to that
//! person only.
//!
//! Someone who has not connected yet is asked to, and told what is done once
//! they have: what they asked for last, which replaces anything they asked
//! for before. What is said to them alone is said where they see it, beside
//! the message they clicked on rather than in its thread.
//!
//! The sign-ins live in this process's memory, by Slack's id. They are
//! renewed while they last and gone at a restart.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tenir_api::actions::Edit;
use tenir_api::leaving;
use tenir_api::said::{ACCEPT_IT, MERGE_IT_YOURSELF, Said};
use tenir_api::signin::{self, SignIn};
use tenir_chat::{Listing, Request};
use tenir_githost::NewChange;
use tenir_record::Snapshot;
use tenir_record::values::{Login, Timestamp, WorkloadRef};

use crate::api::{Post, Posted, Slack};
use crate::asks::ActsForPeople;
use crate::events::Click;
use crate::keeper::Keeper;
use crate::mention::Taken;
use crate::messages::{self, APPROVE, DECIDE, Reply};
use crate::process::Clicks;

type Done<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What is done at the Git host as a person, with their token.
pub trait Hands: Send + Sync {
    /// The record as the person reads it.
    fn record<'a>(&'a self, token: &'a str) -> Done<'a, Snapshot>;
    /// Opens a change as the person: its number and its address.
    fn open<'a>(
        &'a self,
        token: &'a str,
        login: &'a str,
        change: &'a NewChange,
    ) -> Done<'a, (u64, String)>;
    fn approve<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, bool>;
    fn merge<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, ()>;
    /// Accepts a declaration as `tenir accept` does: its number. `bot` is
    /// the charter's, whose card holds Tenir's draft.
    fn accept<'a>(
        &'a self,
        token: &'a str,
        workload: &'a WorkloadRef,
        team: &'a [String],
        bot: &'a str,
    ) -> Done<'a, u64>;
}

/// The record repository on GitHub.
pub struct GitHubHands {
    pub api: String,
    pub owner: String,
    pub repo: String,
    /// Says again over main as it is what Tenir's card says, as `tenir
    /// accept` does, when main moved since the card in the team's other
    /// workloads alone.
    pub card_check: tenir_githost::drafted::CardCheck,
}

impl Hands for GitHubHands {
    fn record<'a>(&'a self, token: &'a str) -> Done<'a, Snapshot> {
        Box::pin(async move {
            tenir_api::host::GitHub::new(&self.api, &format!("{}/{}", self.owner, self.repo), token)
                .map_err(|e| e.to_string())?
                .record()
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn open<'a>(
        &'a self,
        token: &'a str,
        login: &'a str,
        change: &'a NewChange,
    ) -> Done<'a, (u64, String)> {
        Box::pin(async move {
            tenir_api::host::GitHub::new(&self.api, &format!("{}/{}", self.owner, self.repo), token)
                .map_err(|e| e.to_string())?
                .open(login, change)
                .await
                .map(|opened| (opened.number, opened.url.unwrap_or_default()))
                .map_err(|e| e.to_string())
        })
    }

    fn approve<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, bool> {
        Box::pin(async move {
            tenir_githost::github::approve_as_person(
                &self.api,
                &self.owner,
                &self.repo,
                token,
                number,
                "Approved from Slack.",
            )
            .await
            .map_err(|e| e.to_string())
        })
    }

    fn merge<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, ()> {
        Box::pin(async move {
            tenir_githost::github::merge_as_person(
                &self.api,
                &self.owner,
                &self.repo,
                token,
                number,
            )
            .await
            .map_err(|e| e.to_string())
        })
    }

    fn accept<'a>(
        &'a self,
        token: &'a str,
        workload: &'a WorkloadRef,
        team: &'a [String],
        bot: &'a str,
    ) -> Done<'a, u64> {
        Box::pin(async move {
            let path = format!(
                "workloads/{}/{}/workload.yaml",
                workload.team, workload.name
            );
            let branch = format!("declare/{}/{}", workload.team, workload.name);
            tenir_githost::github::accept_as_person(
                &self.api,
                &self.owner,
                &self.repo,
                token,
                &tenir_githost::github::Acceptance {
                    path: &path,
                    bot,
                    branch: &branch,
                    number: None,
                    authors: team,
                    check: "tenir/verify",
                    check_app: None,
                    card_holds: &*self.card_check,
                },
            )
            .await
            .map_err(|e| e.to_string())
        })
    }
}

/// Where the team's own `tenir` GitHub App signs people in.
#[derive(Debug, Clone)]
pub struct SignInAt {
    /// `https://github.com`, or a stand-in.
    pub github: String,
    /// `https://api.github.com`, or a stand-in.
    pub api: String,
    /// The `tenir` app's client ID.
    pub client_id: String,
}

/// How acting for someone went, as far as the thread hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Acted {
    /// Done: the reply for the thread.
    Done(Reply),
    /// The person was asked to connect GitHub first, and the request's own
    /// message says so.
    Connecting,
    /// The person alone was told why not, and the request's own message
    /// says that it was not carried out.
    Told,
}

/// A request's own message in a thread, and what it says before how the
/// request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Public {
    at: Posted,
    head: Option<String>,
    expect: String,
}

/// What someone asked for while they connect GitHub, and where. Only the
/// last of it is done once they have.
#[derive(Debug, Clone)]
struct Pending {
    channel: String,
    /// The thread that hears what was done.
    thread: String,
    /// Where the person alone is told: a thread, or beside the message.
    alone: Option<String>,
    request: Request,
    /// The request's own message, for a request made in a thread.
    public: Option<Public>,
    /// When it was asked for: an end that comes late is said again as a
    /// line.
    since: jiff::Timestamp,
}

/// What the request's own message says while its person connects GitHub.
fn connecting(request: &Request) -> String {
    format!(
        "I asked you, and only you, to connect GitHub. Once you have, I {} in your name.",
        what(request)
    )
}

/// What an earlier request's own message says once a later one replaces
/// it.
const REPLACED: &str =
    "You asked for something else after this. Once you have connected GitHub, I do that instead.";

/// A request in words, as in "Then I … as you".
pub(crate) fn what(request: &Request) -> String {
    match request {
        Request::Decide { decision, option } => format!("answer {decision}: {option}"),
        Request::Approve { change } => format!("approve #{change}"),
        Request::Accept { workload } => format!("accept {workload}"),
        Request::Declare { image, team, name } => format!("declare {image} as {team}/{name}"),
        Request::NewVersion { workload, image } => {
            format!("open a new version of {workload} with {image}")
        }
        Request::Retire { workload } => format!("retire {workload}"),
        Request::Hold => "hold Tenir".into(),
        Request::Release => "release Tenir's hold".into(),
        Request::Run { workload } => format!("start a run of {workload}"),
        Request::Amend {
            part,
            team,
            workload,
        } => format!(
            "change {}",
            tenir_chat::words::charter_part(*part, team.as_deref(), workload.as_deref())
        ),
    }
}

/// The people who connected GitHub, and what is done in their names.
pub struct People {
    slack: Slack,
    keeper: Keeper,
    hands: Arc<dyn Hands>,
    at: SignInAt,
    /// How long a change opened in a person's name is waited on, to merge
    /// it in their name once the gate has passed it.
    patience: Duration,
    sign_ins: Mutex<HashMap<String, SignIn>>,
    /// Who is connecting GitHub, and what they asked for last.
    pending: Mutex<HashMap<String, Pending>>,
    me: Weak<People>,
}

impl People {
    pub fn new(
        slack: Slack,
        keeper: Keeper,
        hands: Arc<dyn Hands>,
        at: SignInAt,
        patience: Duration,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            slack,
            keeper,
            hands,
            at,
            patience,
            sign_ins: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            me: me.clone(),
        })
    }

    /// Someone's live sign-in, renewed when it needs it.
    async fn sign_in(&self, user: &str) -> Option<SignIn> {
        let held = self.lock_sign_ins().get(user).cloned()?;
        match signin::renewed(held).await {
            Ok(fresh) => {
                self.lock_sign_ins().insert(user.to_owned(), fresh.clone());
                Some(fresh)
            }
            Err(_) => {
                self.lock_sign_ins().remove(user);
                None
            }
        }
    }

    fn lock_sign_ins(&self) -> std::sync::MutexGuard<'_, HashMap<String, SignIn>> {
        self.sign_ins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn tell(&self, channel: &str, user: &str, thread: Option<&str>, text: &str) {
        self.tell_reply(channel, user, thread, &text.into()).await;
    }

    /// Tells one person alone, in a thread or beside the message, with where
    /// the reply leads.
    async fn tell_reply(&self, channel: &str, user: &str, thread: Option<&str>, reply: &Reply) {
        let message = messages::reply(reply);
        let _ = self
            .slack
            .tell_one(channel, user, thread, &message.text, Some(&message.blocks))
            .await;
    }

    /// Shows how a request goes in its own message, changed in place.
    async fn show(&self, public: &Public, outcome: &Reply) {
        let message = messages::request(public.head.as_deref(), &public.expect, outcome);
        if let Err(e) = self
            .slack
            .change(&public.at, &message.text, Some(&message.blocks))
            .await
        {
            note!(
                "the message of a request in {} was not changed: {e}",
                public.at.channel
            );
        }
    }

    async fn say(&self, channel: &str, thread: &str, reply: &Reply) {
        let message = messages::reply(reply);
        let _ = self
            .slack
            .post(&Post {
                channel,
                text: &message.text,
                blocks: Some(&message.blocks),
                thread: Some(thread),
                ..Post::default()
            })
            .await;
    }

    /// Acts for `user`, or first asks them to connect GitHub and then acts.
    /// What is said in the thread comes back; a refusal goes to the person
    /// alone, in `alone`: a thread, or beside the message when `None`.
    ///
    /// While someone connects, what they ask for last is what is done once
    /// they have: each request replaces the one before, and they are told
    /// which is kept.
    async fn act_for(
        &self,
        user: &str,
        channel: &str,
        thread: &str,
        alone: Option<&str>,
        request: &Request,
        public: Option<Public>,
    ) -> Acted {
        if let Some(sign_in) = self.sign_in(user).await {
            return match self.carry(&sign_in, request).await {
                Ok(line) => {
                    note!("acted for {}: {}", sign_in.login, what(request));
                    Acted::Done(line)
                }
                Err(why) => {
                    note!("did not act for {}: {why}", sign_in.login);
                    self.tell(channel, user, alone, &why).await;
                    if let Some(public) = &public {
                        self.show(public, &messages::NOT_CARRIED_OUT.into()).await;
                    }
                    Acted::Told
                }
            };
        }
        let asked = Pending {
            channel: channel.to_owned(),
            thread: thread.to_owned(),
            alone: alone.map(str::to_owned),
            request: request.clone(),
            public: public.clone(),
            since: jiff::Timestamp::now(),
        };
        // Its own statement, so that the lock is let go before any await.
        let before = self.lock_pending().insert(user.to_owned(), asked);
        if let Some(before) = before {
            note!(
                "{user}, still connecting GitHub, asked to {} after {}",
                what(request),
                what(&before.request)
            );
            let text = if before.request == *request {
                format!(
                    "Finish connecting GitHub first: the code I gave you is still good. Then I {} as you.",
                    what(request)
                )
            } else {
                format!(
                    "Once you have connected GitHub, I {} as you, and not {}: what you ask for last is done. The code I gave you is still good.",
                    what(request),
                    what(&before.request)
                )
            };
            self.tell(channel, user, alone, &text).await;
            // The earlier request's own message says it was replaced, and
            // this one's what is done once the person has connected.
            if let Some(earlier) = before
                .public
                .as_ref()
                .filter(|p| Some(*p) != public.as_ref())
            {
                self.show(earlier, &REPLACED.into()).await;
            }
            if let Some(public) = &public {
                self.show(public, &connecting(request).into()).await;
            }
            return Acted::Connecting;
        }
        let started = match signin::start(&self.at.github, &self.at.api, &self.at.client_id).await {
            Ok(started) => started,
            Err(e) => {
                note!("GitHub gave no code to connect {user}: {e}");
                self.lock_pending().remove(user);
                self.tell(
                    channel,
                    user,
                    alone,
                    &format!("GitHub could not be asked for a code: {e}"),
                )
                .await;
                if let Some(public) = &public {
                    self.show(public, &messages::NOT_CARRIED_OUT.into()).await;
                }
                return Acted::Told;
            }
        };
        self.tell_reply(
            channel,
            user,
            alone,
            &Reply::to(
                format!(
                    "To act in your name, connect GitHub once: open {} and enter {}. Then I {} as you. If you ask for something else before that, I do what you ask for last.",
                    started.page,
                    started.code,
                    what(request)
                ),
                "Connect GitHub",
                started.page.clone(),
            ),
        )
        .await;
        note!("asked {user} to connect GitHub, to {}", what(request));
        // Drawn before the wait for the connection starts, which may end
        // at once and draw how it went.
        if let Some(public) = &public {
            self.show(public, &connecting(request).into()).await;
        }
        let Some(me) = self.me.upgrade() else {
            self.lock_pending().remove(user);
            return Acted::Told;
        };
        let user = user.to_owned();
        tokio::spawn(async move {
            let finished = signin::finish(&started).await;
            // The sign-in is kept before the last request is taken, so that
            // a click in between is carried out at once rather than asking
            // to connect again.
            if let Ok(sign_in) = &finished {
                note!("{user} connected GitHub as {}", sign_in.login);
                me.lock_sign_ins().insert(user.clone(), sign_in.clone());
            }
            let asked = me.lock_pending().remove(&user);
            let Some(asked) = asked else {
                return;
            };
            let alone = asked.alone.as_deref();
            match finished {
                Ok(sign_in) => match me.carry(&sign_in, &asked.request).await {
                    Ok(line) => {
                        note!("acted for {}: {}", sign_in.login, what(&asked.request));
                        let late = jiff::Timestamp::now().as_second() - asked.since.as_second()
                            > crate::asks::LATE;
                        match &asked.public {
                            Some(public) => {
                                me.show(public, &line).await;
                                // Said again as a line when it comes late, so
                                // that the person who asked hears it.
                                if late {
                                    me.say(&asked.channel, &asked.thread, &line).await;
                                }
                            }
                            None => me.say(&asked.channel, &asked.thread, &line).await,
                        }
                    }
                    Err(why) => {
                        note!("did not act for {}: {why}", sign_in.login);
                        me.tell(&asked.channel, &user, alone, &why).await;
                        if let Some(public) = &asked.public {
                            me.show(public, &messages::NOT_CARRIED_OUT.into()).await;
                        }
                    }
                },
                Err(e) => {
                    note!("connecting GitHub did not finish for {user}: {e}");
                    me.tell(
                        &asked.channel,
                        &user,
                        alone,
                        &format!("Connecting GitHub did not finish: {e}"),
                    )
                    .await;
                    if let Some(public) = &asked.public {
                        me.show(
                            public,
                            &"Not carried out: connecting GitHub did not finish.".into(),
                        )
                        .await;
                    }
                }
            }
        });
        Acted::Connecting
    }

    /// The card of the retirement of a model, and none for anything else.
    async fn card(&self, record: &Snapshot, workload: &WorkloadRef) -> Vec<String> {
        if !leaving::is_model(record, workload) {
            return Vec::new();
        }
        leaving::told(record, workload, self.keeper.leaving(workload).await.ok())
    }

    /// Carries a request out as the person. The line for the thread, or why
    /// not, for the person alone.
    async fn carry(&self, sign_in: &SignIn, request: &Request) -> Result<Reply, String> {
        let login = Login::parse(&sign_in.login).map_err(|e| format!("your login: {e}"))?;
        let token = sign_in.token.as_str();
        if let Request::Approve { change } = request {
            return Ok(if self.hands.approve(token, *change).await? {
                format!(
                    "{login} approved #{change}. It counts where the charter names {login} for it."
                )
            } else {
                format!(
                    "#{change} is not approved: GitHub took no approval from {login}. It takes none from the person who opened it."
                )
            }
            .into());
        }
        let record = self.hands.record(token).await?;
        let refused = |e: anyhow::Error| format!("I did not act in your name: {e}");
        let workload = |w: &str| WorkloadRef::parse(w).map_err(|e| format!("{w}: {e}"));
        let (change, said, merge) = match request {
            Request::Decide { decision, option } => (
                tenir_api::actions::decide(&record, &login, decision, option, Timestamp::now())
                    .map_err(refused)?,
                Some(Said::decide(&record, decision, option)),
                true,
            ),
            // What is so already opens nothing, and the thread reads that.
            Request::Hold => match tenir_api::actions::hold(&record, &login).map_err(refused)? {
                Edit::Already(so) => return Ok(so.into()),
                Edit::Change(change) => (change, Some(Said::hold(&record)), true),
            },
            Request::Release => {
                match tenir_api::actions::release(&record, &login).map_err(refused)? {
                    Edit::Already(so) => return Ok(so.into()),
                    Edit::Change(change) => (change, Some(Said::release(&record)), true),
                }
            }
            Request::NewVersion { workload: w, image } => (
                tenir_api::actions::new_version(&record, &login, &workload(w)?, image)
                    .map_err(refused)?,
                Some(Said::new_version(&workload(w)?)),
                false,
            ),
            Request::Retire { workload: w } => (
                tenir_api::actions::retire(&record, &login, &workload(w)?).map_err(refused)?,
                Some(Said::retire(&record, &workload(w)?)),
                false,
            ),
            Request::Declare { image, team, name } => {
                let team =
                    tenir_record::Name::new(team.clone()).map_err(|e| format!("{team}: {e}"))?;
                let name =
                    tenir_record::Name::new(name.clone()).map_err(|e| format!("{name}: {e}"))?;
                (
                    tenir_api::actions::declare(&record, &login, image, &team, &name)
                        .map_err(refused)?,
                    None,
                    false,
                )
            }
            Request::Accept { workload: w } => {
                let w = workload(w)?;
                tenir_api::actions::accept(&record, &login, &w).map_err(refused)?;
                let charter = tenir_api::actions::charter(&record).map_err(refused)?;
                let team: Vec<String> = charter
                    .people
                    .teams
                    .get(&w.team)
                    .map(|m| m.iter().map(ToString::to_string).collect())
                    .unwrap_or_default();
                let bot = charter.bot.to_string();
                let number = self.hands.accept(token, &w, &team, &bot).await?;
                return Ok(format!("{login} accepted {w}: #{number} merged.").into());
            }
            Request::Run { .. } | Request::Approve { .. } | Request::Amend { .. } => {
                return Err("That is not done in a person's name.".into());
            }
        };
        let card = match request {
            Request::Retire { workload: w } => self.card(&record, &workload(w)?).await,
            _ => Vec::new(),
        };
        let change = leaving::on(change, &card);
        let (number, url) = self.hands.open(token, login.as_str(), &change).await?;
        // Each reply about the pull request opens it from a button.
        let about = |text: String| Reply::to(text, "Open on GitHub", url.as_str());
        // The state comes first, in words that stay true in the thread. A
        // declaration has none to say but that it is open.
        let opened = format!("{login} opened #{number}, {}.", change.title);
        let Some(said) = said else {
            return Ok(about(format!("{opened} {ACCEPT_IT}")));
        };
        let open = format!("{}\n{opened}", said.until(number));
        if !merge {
            let mut lines = vec![format!("{open} {MERGE_IT_YOURSELF}")];
            lines.extend(card);
            return Ok(about(lines.join("\n")));
        }
        // An answer, a hold and a release are the person's to merge once
        // the gate has passed them.
        let deadline = tokio::time::Instant::now() + self.patience;
        let mut unjudged = None;
        loop {
            if let Ok(standing) = self.keeper.standing(number).await {
                unjudged = standing.not_judged();
                if standing.gate == "passed" {
                    self.hands.merge(token, number).await.map_err(|e| {
                        format!("{open} The gate passed it, and it could not be merged: {e}")
                    })?;
                    return Ok(about(said.merged(number, Some(login.as_str())).join("\n")));
                }
                if standing.gate != "pending" {
                    return Ok(about(format!("{open} The gate: {}", standing.gate)));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let open = [Some(open), unjudged].into_iter().flatten();
                let open = open.collect::<Vec<_>>().join("\n");
                return Ok(about(format!("{open} {MERGE_IT_YOURSELF}")));
            }
            tokio::time::sleep(Duration::from_secs(5).min(self.patience)).await;
        }
    }
}

impl ActsForPeople for People {
    fn act<'a>(
        &'a self,
        taken: Taken<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<Reply>> + Send + 'a>> {
        Box::pin(async move {
            let public = taken.at.map(|at| Public {
                at: at.clone(),
                head: taken.head.map(str::to_owned),
                expect: taken.expect.to_owned(),
            });
            // A mention is answered in its thread, which its author reads.
            // While they connect, and when they were told why not, the
            // request's own message already says so.
            match self
                .act_for(
                    taken.user,
                    taken.channel,
                    taken.thread,
                    Some(taken.thread),
                    taken.request,
                    public,
                )
                .await
            {
                Acted::Done(reply) => Some(reply),
                Acted::Connecting | Acted::Told => None,
            }
        })
    }
}

impl Clicks for People {
    fn click<'a>(
        &'a self,
        click: &'a Click,
        listing: &'a Listing,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            // A button that should not be there does nothing.
            if !listing.act_for_people || !listing.channels.iter().any(|c| c == &click.channel) {
                return;
            }
            let request = if click.action.starts_with(DECIDE) {
                let Some((decision, option)) = click.value.split_once(' ') else {
                    return;
                };
                Request::Decide {
                    decision: decision.to_owned(),
                    option: option.to_owned(),
                }
            } else if click.action == APPROVE {
                let Ok(change) = click.value.parse() else {
                    return;
                };
                Request::Approve { change }
            } else {
                return;
            };
            let thread = click
                .thread
                .as_deref()
                .unwrap_or(&click.message_ts)
                .to_owned();
            // What the person alone is told goes beside the message they
            // clicked, where they see it: Slack shows a thread only once its
            // replies are opened. A button on a reply in a thread is answered
            // in that thread, which they are reading.
            let alone = click
                .thread
                .as_deref()
                .filter(|thread| *thread != click.message_ts);
            // Only what was done is said in the thread: the code to connect
            // went to the person who clicked.
            if let Acted::Done(line) = self
                .act_for(&click.user, &click.channel, &thread, alone, &request, None)
                .await
            {
                self.say(&click.channel, &thread, &line).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use serde_json::{Value, json};
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The Git host, as fixture records and a list of what was done.
    #[derive(Default)]
    struct Fake {
        done: Mutex<Vec<String>>,
        /// The fixture tree it holds: `lab` unless a test says another.
        tree: Option<&'static str>,
        /// Whether every pull request is the person's own, on which GitHub
        /// takes no approval.
        own: bool,
    }

    impl Hands for Fake {
        fn record<'a>(&'a self, _: &'a str) -> Done<'a, Snapshot> {
            Box::pin(async {
                let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../fixtures/records/trees")
                    .join(self.tree.unwrap_or("lab"));
                let (record, _) = Snapshot::from_dir(&root).map_err(|e| e.to_string())?;
                Ok(record)
            })
        }
        fn open<'a>(
            &'a self,
            token: &'a str,
            _: &'a str,
            change: &'a NewChange,
        ) -> Done<'a, (u64, String)> {
            Box::pin(async move {
                self.done
                    .lock()
                    .unwrap()
                    .push(format!("open {} with {token}", change.title));
                Ok((40, "https://github.com/example/record/pull/40".into()))
            })
        }
        fn approve<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, bool> {
            Box::pin(async move {
                self.done
                    .lock()
                    .unwrap()
                    .push(format!("approve #{number} with {token}"));
                Ok(!self.own)
            })
        }
        fn merge<'a>(&'a self, token: &'a str, number: u64) -> Done<'a, ()> {
            Box::pin(async move {
                self.done
                    .lock()
                    .unwrap()
                    .push(format!("merge #{number} with {token}"));
                Ok(())
            })
        }
        fn accept<'a>(
            &'a self,
            _: &'a str,
            _: &'a WorkloadRef,
            _: &'a [String],
            _: &'a str,
        ) -> Done<'a, u64> {
            Box::pin(async { Ok(41) })
        }
    }

    struct World {
        slack: MockServer,
        github: MockServer,
        keeper: MockServer,
        hands: Arc<Fake>,
        people: Arc<People>,
    }

    async fn world(login: &str) -> World {
        world_on(login, None).await
    }

    async fn world_on(login: &str, tree: Option<&'static str>) -> World {
        let slack = MockServer::start().await;
        for method in ["/chat.postMessage", "/chat.postEphemeral", "/chat.update"] {
            Mock::given(path(method))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "ok": true, "channel": "C1", "ts": "9" })),
                )
                .mount(&slack)
                .await;
        }
        let github = MockServer::start().await;
        Mock::given(path("/login/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "dev", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "interval": 0,
            })))
            .mount(&github)
            .await;
        Mock::given(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "access_token": "ghu_person" })),
            )
            .mount(&github)
            .await;
        Mock::given(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "login": login })))
            .mount(&github)
            .await;
        let keeper = MockServer::start().await;
        Mock::given(path("/change/40"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 40, "title": "x", "state": "open", "gate": "passed",
            })))
            .mount(&keeper)
            .await;
        let hands = Arc::new(Fake {
            tree,
            ..Fake::default()
        });
        let people = People::new(
            Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&slack.uri()),
            Keeper::new(reqwest::Client::new(), &keeper.uri(), None),
            hands.clone(),
            SignInAt {
                github: github.uri(),
                api: github.uri(),
                client_id: "Iv1.client".into(),
            },
            Duration::from_millis(50),
        );
        World {
            slack,
            github,
            keeper,
            hands,
            people,
        }
    }

    async fn said(slack: &MockServer) -> Vec<(String, Value)> {
        slack
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.url.path().to_owned(),
                    serde_json::from_slice(&r.body).unwrap(),
                )
            })
            .collect()
    }

    fn listing(act: bool) -> Listing {
        Listing {
            cluster: "lab".into(),
            channels: vec!["C1".into()],
            act_for_people: act,
            matters: Vec::new(),
        }
    }

    async fn settle(hands: &Fake, done: usize) {
        for _ in 0..200 {
            if hands.done.lock().unwrap().len() >= done {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn a_first_click_asks_only_that_person_to_connect_and_then_answers_in_their_name() {
        let w = world("alice").await;
        let click = Click::for_tests(
            "C1",
            "U7",
            "decide.0",
            "20261120-growth-memory raise-allocation",
            "1700000000.000100",
        );
        w.people.click(&click, &listing(true)).await;
        settle(&w.hands, 2).await;
        let done = w.hands.done.lock().unwrap().clone();
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(
            done[0].starts_with("open ") && done[0].ends_with(" with ghu_person"),
            "{done:?}"
        );
        assert_eq!(done[1], "merge #40 with ghu_person");
        let calls = said(&w.slack).await;
        let (first, code) = &calls[0];
        assert_eq!(first, "/chat.postEphemeral");
        assert_eq!(code["user"], "U7");
        assert!(
            code["text"].as_str().unwrap().contains("enter WDJB-MJHT"),
            "{code}"
        );
        // Beside the message, where the person sees it, and saying what is
        // done once they have connected.
        assert!(code.get("thread_ts").is_none(), "{code}");
        assert!(
            code["text"]
                .as_str()
                .unwrap()
                .contains("Then I answer 20261120-growth-memory: raise-allocation as you."),
            "{code}"
        );
        for _ in 0..100 {
            if said(&w.slack).await.iter().any(|(p, b)| {
                p == "/chat.postMessage"
                    && b["text"].as_str().unwrap_or_default().contains("merged")
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let calls = said(&w.slack).await;
        let (_, last) = calls
            .iter()
            .rev()
            .find(|(p, _)| p == "/chat.postMessage")
            .unwrap();
        assert!(
            last["text"].as_str().unwrap().starts_with(
                "20261120-growth-memory is answered: raise-allocation. alice's #40 is merged."
            ),
            "{last}"
        );
        // The merged pull request opens from a button beside the line.
        assert_eq!(
            last["blocks"][0]["accessory"]["url"], "https://github.com/example/record/pull/40",
            "{last}"
        );
        assert_eq!(last["thread_ts"], "1700000000.000100");
        assert!(
            calls
                .iter()
                .all(|(_, b)| !b.to_string().contains("ghu_person"))
        );
        let _ = (&w.github, &w.keeper);
    }

    #[tokio::test]
    async fn a_click_before_connecting_replaces_the_one_before_and_says_so() {
        let w = world("alice").await;
        // GitHub is first asked whether the person connected a second after
        // the code was given: both clicks are in by then.
        Mock::given(path("/login/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "dev", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "interval": 1,
            })))
            .with_priority(1)
            .mount(&w.github)
            .await;
        let mistaken = Click::for_tests(
            "C1",
            "U7",
            "decide.1",
            "20261120-growth-memory keep-limit",
            "1700000000.000100",
        );
        let meant = Click::for_tests(
            "C1",
            "U7",
            "decide.0",
            "20261120-growth-memory raise-allocation",
            "1700000000.000100",
        );
        w.people.click(&mistaken, &listing(true)).await;
        w.people.click(&meant, &listing(true)).await;
        settle(&w.hands, 2).await;
        let done = w.hands.done.lock().unwrap().clone();
        assert!(
            done[0].starts_with("open Decide 20261120-growth-memory: raise-allocation"),
            "{done:?}"
        );
        assert_eq!(done[1], "merge #40 with ghu_person");
        let told: Vec<String> = said(&w.slack)
            .await
            .into_iter()
            .filter(|(p, _)| p == "/chat.postEphemeral")
            .map(|(_, b)| b["text"].as_str().unwrap().to_owned())
            .collect();
        assert!(
            told[0].contains("Then I answer 20261120-growth-memory: keep-limit as you."),
            "{told:?}"
        );
        assert!(
            told[1].contains(
                "I answer 20261120-growth-memory: raise-allocation as you, and not answer 20261120-growth-memory: keep-limit"
            ),
            "{told:?}"
        );
    }

    /// A declaration asked for in a thread, whose own message is `at`.
    fn declared<'a>(request: &'a Request, at: &'a Posted, listing: &'a Listing) -> Taken<'a> {
        Taken {
            channel: "C1",
            thread: "1700000000.000100",
            user: "U7",
            request,
            act_for_people: true,
            at: Some(at),
            head: Some("A declaration, as asked."),
            expect: "",
            listing,
        }
    }

    #[tokio::test]
    async fn a_mention_s_request_shows_the_connect_line_in_its_message_and_follows_it() {
        let w = world("alice").await;
        // GitHub is first asked whether the person connected a second after
        // the code was given: both requests are in by then.
        Mock::given(path("/login/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "dev", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "interval": 1,
            })))
            .with_priority(1)
            .mount(&w.github)
            .await;
        let listing = listing(true);
        let first = Request::Declare {
            image: "ghcr.io/acme/probe:1".into(),
            team: "growth".into(),
            name: "probe-a".into(),
        };
        let second = Request::Declare {
            image: "ghcr.io/acme/probe:1".into(),
            team: "growth".into(),
            name: "probe-b".into(),
        };
        let first_at = Posted {
            channel: "C1".into(),
            ts: "1700000000.000500".into(),
        };
        let second_at = Posted {
            channel: "C1".into(),
            ts: "1700000000.000600".into(),
        };
        // While they connect, the request's own message says so, and the
        // mention draws nothing more.
        assert_eq!(
            w.people.act(declared(&first, &first_at, &listing)).await,
            None
        );
        assert_eq!(
            w.people.act(declared(&second, &second_at, &listing)).await,
            None
        );
        settle(&w.hands, 1).await;
        for _ in 0..100 {
            if said(&w.slack).await.iter().any(|(_, b)| {
                b["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("opened #40")
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let changes: Vec<(String, String)> = said(&w.slack)
            .await
            .into_iter()
            .filter(|(p, _)| p == "/chat.update")
            .map(|(_, b)| {
                (
                    b["ts"].as_str().unwrap().to_owned(),
                    b["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let of = |ts: &str| -> Vec<&str> {
            changes
                .iter()
                .filter(|(at, _)| at == ts)
                .map(|(_, text)| text.as_str())
                .collect()
        };
        assert_eq!(
            of("1700000000.000500"),
            [
                "A declaration, as asked.\nI asked you, and only you, to connect GitHub. Once you have, I declare ghcr.io/acme/probe:1 as growth/probe-a in your name.",
                "A declaration, as asked.\nYou asked for something else after this. Once you have connected GitHub, I do that instead.",
            ],
            "{changes:#?}"
        );
        let second_said = of("1700000000.000600");
        assert_eq!(
            second_said.first().copied(),
            Some(
                "A declaration, as asked.\nI asked you, and only you, to connect GitHub. Once you have, I declare ghcr.io/acme/probe:1 as growth/probe-b in your name."
            ),
            "{changes:#?}"
        );
        assert!(
            second_said
                .last()
                .unwrap()
                .starts_with("A declaration, as asked.\nalice opened #40, Declare growth/probe-b."),
            "{changes:#?}"
        );
        // Only the request made last was carried out, and nothing was posted
        // in the thread: its end did not come late.
        let done = w.hands.done.lock().unwrap().clone();
        assert!(
            done[0].starts_with("open Declare growth/probe-b"),
            "{done:?}"
        );
        assert!(
            said(&w.slack)
                .await
                .iter()
                .all(|(p, _)| p != "/chat.postMessage")
        );
    }

    #[tokio::test]
    async fn a_button_on_a_reply_in_a_thread_is_answered_in_that_thread() {
        let w = world("alice").await;
        let mut click = Click::for_tests(
            "C1",
            "U7",
            "decide.0",
            "20261120-growth-memory raise-allocation",
            "1700000000.000200",
        );
        click.thread = Some("1700000000.000100".into());
        w.people.click(&click, &listing(true)).await;
        let calls = said(&w.slack).await;
        let (first, code) = &calls[0];
        assert_eq!(first, "/chat.postEphemeral");
        assert_eq!(code["thread_ts"], "1700000000.000100", "{code}");
        settle(&w.hands, 2).await;
    }

    #[tokio::test]
    async fn someone_the_charter_does_not_name_is_refused_before_anything_is_opened() {
        let w = world("mallory").await;
        let click = Click::for_tests(
            "C1",
            "U9",
            "decide.0",
            "20261120-growth-memory raise-allocation",
            "1700000000.000100",
        );
        w.people.click(&click, &listing(true)).await;
        for _ in 0..100 {
            let refused = said(&w.slack)
                .await
                .iter()
                .filter(|(p, _)| p == "/chat.postEphemeral")
                .count();
            if refused >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(w.hands.done.lock().unwrap().is_empty());
        let calls = said(&w.slack).await;
        let last = &calls.last().unwrap().1;
        assert_eq!(last["user"], "U9");
        assert!(
            last["text"]
                .as_str()
                .unwrap()
                .starts_with("I did not act in your name"),
            "{last}"
        );
        assert!(
            calls.iter().all(|(p, _)| p == "/chat.postEphemeral"),
            "nothing in the thread"
        );
    }

    #[tokio::test]
    async fn with_the_switch_off_a_click_does_nothing() {
        let w = world("alice").await;
        let click = Click::for_tests("C1", "U7", "approve", "16", "1700000000.000100");
        w.people.click(&click, &listing(false)).await;
        assert!(said(&w.slack).await.is_empty());
        assert!(w.hands.done.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_approval_is_the_person_s_own_review() {
        let w = world("alice").await;
        w.people.lock_sign_ins().insert(
            "U7".into(),
            SignIn {
                login: "alice".into(),
                client_id: "Iv1.client".into(),
                github: w.github.uri(),
                token: "ghu_known".into(),
                refresh_token: None,
                expires_at: None,
            },
        );
        let click = Click::for_tests("C1", "U7", "approve", "16", "1700000000.000100");
        w.people.click(&click, &listing(true)).await;
        assert_eq!(
            w.hands.done.lock().unwrap().as_slice(),
            ["approve #16 with ghu_known"]
        );
        let calls = said(&w.slack).await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/chat.postMessage");
        assert_eq!(calls[0].1["thread_ts"], "1700000000.000100");
        assert!(!calls[0].1.to_string().contains("ghu_known"));
    }
    #[tokio::test]
    async fn a_person_acts_on_an_agent_as_on_a_task() {
        let w = world_on("alice", Some("agents")).await;
        let sign_in = SignIn {
            login: "alice".into(),
            client_id: "Iv1.client".into(),
            github: w.github.uri(),
            token: "ghu_known".into(),
            refresh_token: None,
            expires_at: None,
        };
        // release-helper is an agent of growth's, and alice is on growth.
        let new_version = Request::NewVersion {
            workload: "growth/release-helper".into(),
            image: "ghcr.io/acme/agents/release-helper:2.0".into(),
        };
        let said = w.people.carry(&sign_in, &new_version).await.unwrap();
        assert!(said.text.contains("opened #40"), "{}", said.text);
        let retire = Request::Retire {
            workload: "growth/release-helper".into(),
        };
        let said = w.people.carry(&sign_in, &retire).await.unwrap();
        assert!(
            said.text.contains("Retire growth/release-helper"),
            "{}",
            said.text
        );
        let accept = Request::Accept {
            workload: "growth/release-helper".into(),
        };
        let said = w.people.carry(&sign_in, &accept).await.unwrap();
        assert!(
            said.text.contains("accepted growth/release-helper"),
            "{}",
            said.text
        );
        // Someone on another team is refused, as for a task.
        let carol = SignIn {
            login: "carol".into(),
            ..sign_in
        };
        let refused = w.people.carry(&carol, &retire).await.unwrap_err();
        assert!(refused.contains("I did not act in your name"), "{refused}");
        assert_eq!(
            w.hands.done.lock().unwrap().len(),
            2,
            "two pull requests, no more"
        );
    }

    /// Who asks to retire a model reads what goes with it, as the keeper says
    /// it, or by the record while the keeper does not answer.
    #[tokio::test]
    async fn a_model_is_retired_with_its_card() {
        let w = world_on("alice", Some("models-serving")).await;
        let alice = signed_in(&w, "alice");
        let retire = Request::Retire {
            workload: "growth/answers".into(),
        };
        let said = w.people.carry(&alice, &retire).await.unwrap();
        let unseen = "\nWho still calls it: nobody can tell: Tenir's keeper";
        assert!(said.text.contains(unseen), "{}", said.text);
        Mock::given(path("/workloads/growth/answers/leaving"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "card": ["What goes: it."] })),
            )
            .mount(&w.keeper)
            .await;
        let said = w.people.carry(&alice, &retire).await.unwrap();
        assert!(said.text.ends_with("\nWhat goes: it."), "{}", said.text);
    }

    fn signed_in(w: &World, login: &str) -> SignIn {
        SignIn {
            login: login.into(),
            client_id: "Iv1.client".into(),
            github: w.github.uri(),
            token: "ghu_known".into(),
            refresh_token: None,
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn a_hold_says_what_is_so_before_and_after_its_merge() {
        let w = world("avery").await;
        let avery = signed_in(&w, "avery");
        let held = w.people.carry(&avery, &Request::Hold).await.unwrap();
        assert_eq!(
            held.text,
            "Tenir is held on lab. avery's #40 is merged.\nIt changes nothing from its next pass on. Scheduled runs go on."
        );
        // The gate has not passed it in the time Slack waits.
        w.keeper.reset().await;
        let waits = w.people.carry(&avery, &Request::Hold).await.unwrap();
        assert_eq!(
            waits.text,
            "Tenir is not held on lab until #40 is merged.\navery opened #40, Hold lab. Merge it on GitHub yourself once the gate has passed: Tenir merges only its own pull requests."
        );
    }

    #[tokio::test]
    async fn what_is_so_already_opens_nothing_and_the_thread_reads_it() {
        let w = world("avery").await;
        let avery = signed_in(&w, "avery");
        let said = w.people.carry(&avery, &Request::Release).await.unwrap();
        assert_eq!(
            said.text,
            "Tenir is not held on lab, so there is nothing to release."
        );
        assert!(w.hands.done.lock().unwrap().is_empty(), "nothing is opened");
    }

    #[tokio::test]
    async fn an_approval_that_github_does_not_take_is_not_called_one() {
        let mut w = world("alice").await;
        let alice = signed_in(&w, "alice");
        let own = Arc::new(Fake {
            own: true,
            ..Fake::default()
        });
        w.people = People::new(
            Slack::new(reqwest::Client::new(), Token::new("xoxb"), None).at(&w.slack.uri()),
            Keeper::new(reqwest::Client::new(), &w.keeper.uri(), None),
            own,
            SignInAt {
                github: w.github.uri(),
                api: w.github.uri(),
                client_id: "Iv1.client".into(),
            },
            Duration::from_millis(50),
        );
        let said = w
            .people
            .carry(&alice, &Request::Approve { change: 16 })
            .await
            .unwrap();
        assert_eq!(
            said.text,
            "#16 is not approved: GitHub took no approval from alice. It takes none from the person who opened it."
        );
    }
}
