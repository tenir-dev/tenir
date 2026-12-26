// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What people ask for in the console, carried out.
//!
//! Anyone signed in may ask for a run of an accepted workload, which the
//! keeper starts, and for a change that Tenir prepares in its own name, as
//! a pull request that the gate judges and a person the charter names
//! approves. The page follows the pull request: opened, what the gate said,
//! merged.
//!
//! Where the charter lets people act in their own name, and the person's
//! GitHub sign-in is kept for it, the console opens what they ask for in
//! their name, as the CLI would: their own pull request, their own review.
//! The charter is asked first, so that an action it does not allow opens
//! nothing. Answering a decision, holding Tenir and retiring a workload ask
//! once more, because they are hard to take back.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tenir_api::actions::Edit;
use tenir_api::leaving;
use tenir_api::said::{ACCEPT_IT, MERGE_IT_YOURSELF, Said};
use tenir_chat::{Request, words};
use tenir_githost::NewChange;
use tenir_record::Snapshot;
use tenir_record::values::{Login, Timestamp, WorkloadRef};

use crate::keeper::KeeperError;
use crate::pages::{Looked, Shell};
use crate::server::{Console, Reader, form_is_ours, no_session};

type Done<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What is done at GitHub as a person, with their token.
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
    /// Whether GitHub took the approval: it takes none on a person's own
    /// pull request.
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
                "Approved in Tenir's console.",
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

/// What a form asks for, as `/act` takes it.
#[derive(Debug, Default, Deserialize)]
pub struct Asked {
    #[serde(default)]
    pub form: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub confirmed: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub workload: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub decision: String,
    #[serde(default)]
    pub option: String,
    #[serde(default)]
    pub change: String,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub until: String,
    #[serde(default)]
    pub reason: String,
}

/// An action, read from a form: a request as Slack's are, or a pin.
#[derive(Debug, Clone)]
pub enum Action {
    Request(Request),
    Pin(tenir_api::actions::PinTo),
}

fn plain(text: &str, what: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("the form names no {what}"));
    }
    if text.len() > 512 || text.chars().any(char::is_control) {
        return Err(format!("the {what} the form names is not one"));
    }
    Ok(text.to_owned())
}

/// The action a form asks for, checked for its shape. Whether the person
/// may take it is the charter's to say, later.
pub fn action(asked: &Asked) -> Result<Action, String> {
    let workload = || {
        let w = plain(&asked.workload, "workload")?;
        WorkloadRef::parse(&w)
            .map(|r| r.to_string())
            .map_err(|e| e.to_string())
    };
    let request = match asked.kind.as_str() {
        "run" => Request::Run {
            workload: workload()?,
        },
        "new-version" => Request::NewVersion {
            workload: workload()?,
            image: plain(&asked.image, "image")?,
        },
        "retire" => Request::Retire {
            workload: workload()?,
        },
        "declare" => Request::Declare {
            image: plain(&asked.image, "image")?,
            team: plain(&asked.team, "team")?,
            name: plain(&asked.name, "name")?,
        },
        "decide" => Request::Decide {
            decision: plain(&asked.decision, "decision")?,
            option: plain(&asked.option, "option")?,
        },
        "accept" => Request::Accept {
            workload: workload()?,
        },
        "approve" => Request::Approve {
            change: asked
                .change
                .trim()
                .parse()
                .map_err(|_| "the form names no pull request".to_owned())?,
        },
        "hold" => Request::Hold,
        "release" => Request::Release,
        "pin" => {
            return Ok(Action::Pin(tenir_api::actions::PinTo {
                component: plain(&asked.component, "component")?,
                version: plain(&asked.version, "version")?,
                until: Some(asked.until.trim().to_owned()).filter(|u| !u.is_empty()),
                reason: Some(asked.reason.trim().to_owned()).filter(|r| !r.is_empty()),
            }));
        }
        other => return Err(format!("{other:?} is not something the console does")),
    };
    Ok(Action::Request(request))
}

impl Action {
    /// Whether it is done only in the person's own name.
    pub fn in_own_name(&self) -> bool {
        match self {
            Action::Pin(_) => true,
            Action::Request(r) => r.needs_a_person() || matches!(r, Request::Declare { .. }),
        }
    }

    /// Whether it is hard to take back, so that the console asks once more.
    pub fn asks_once_more(&self) -> bool {
        matches!(
            self,
            Action::Request(Request::Decide { .. } | Request::Hold | Request::Retire { .. })
        )
    }

    /// The heading of the question asked once more: what it confirms.
    pub fn heading(&self) -> String {
        match self {
            Action::Request(Request::Decide { .. }) => "Answer this decision?".to_owned(),
            Action::Request(Request::Hold) => "Hold Tenir?".to_owned(),
            Action::Request(Request::Retire { workload }) => format!("Retire {workload}?"),
            Action::Pin(pin) => format!("Pin {} at {}?", pin.component, pin.version),
            Action::Request(_) => "Go ahead?".to_owned(),
        }
    }

    /// What it will change, in a sentence, for the question asked once more.
    pub fn what(&self, record: Option<&Snapshot>) -> String {
        match self {
            Action::Request(Request::Decide { decision, option }) => {
                let found = record.and_then(|r| {
                    r.decisions
                        .iter()
                        .find(|(id, _)| id.as_str() == decision)
                        .map(|(_, d)| d)
                });
                match found {
                    Some(d) => {
                        let chosen = d
                            .options
                            .iter()
                            .find(|o| o.id.as_str() == option)
                            .map_or_else(
                                || option.clone(),
                                |o| format!("{} {}", o.summary, o.cost),
                            );
                        format!(
                            "You answer \u{201c}{}\u{201d}: {chosen} An answer is hard to take \
                             back: once it merges, Tenir acts on it.",
                            d.question
                        )
                    }
                    None => format!(
                        "You answer {decision} with {option}. An answer is hard to take back: \
                         once it merges, Tenir acts on it."
                    ),
                }
            }
            Action::Request(Request::Hold) => {
                "Tenir is held once the pull request merges, and not before: from then on it \
                 makes no change to this cluster until someone in ops releases it. Scheduled runs \
                 go on. A run that someone asks for does not start."
                    .to_owned()
            }
            Action::Request(Request::Retire { workload }) => {
                let parsed = WorkloadRef::parse(workload).ok();
                let serves = |r: &Snapshot| {
                    parsed
                        .as_ref()
                        .is_some_and(|w| tenir_api::actions::serves_placed(r, w))
                };
                let nowhere = |r: &Snapshot| {
                    parsed
                        .as_ref()
                        .is_some_and(|w| leaving::is_model(r, w) && leaving::placed(r, w).is_none())
                };
                let model = |r: &Snapshot| parsed.as_ref().is_some_and(|w| leaving::is_model(r, w));
                let agent = |r: &Snapshot| {
                    parsed
                        .as_ref()
                        .is_some_and(|w| tenir_api::actions::is_agent(r, w))
                };
                match record {
                    Some(r) if serves(r) => format!(
                        "{workload} is an agent that serves its callers. Tenir cannot yet take a \
                         placed agent off the platform: once the pull request merges, it stays \
                         placed and keeps serving, and its status says its removal waits."
                    ),
                    Some(r) if nowhere(r) => {
                        format!("{workload} is retired once the pull request merges.")
                    }
                    Some(r) if agent(r) || model(r) => format!(
                        "{workload} is retired once the pull request merges: Tenir takes it off the \
                         platform."
                    ),
                    Some(_) => format!(
                        "{workload} is retired once the pull request merges: Tenir takes it off the \
                         platform, with its runs and its schedule."
                    ),
                    None => format!(
                        "{workload} is retired once the pull request merges. A task comes off the \
                         platform; a placed agent that serves its callers does not yet: it stays \
                         placed and keeps serving, and its status says its removal waits."
                    ),
                }
            }
            Action::Request(r) => format!("{r:?}"),
            Action::Pin(pin) => format!("{} stays at {}.", pin.component, pin.version),
        }
    }
}

/// A way onward from a page that says what was done.
#[derive(Debug, Clone, Serialize)]
pub struct Onward {
    pub label: String,
    pub href: String,
}

/// An address of Tenir's own that may stand under a link: `https`, and
/// nothing in it that could end it early, as Slack's button checks it.
pub fn address(url: &str) -> Option<String> {
    let safe = url.starts_with("https://")
        && !url.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '|' | '&' | '"' | '\'')
        });
    safe.then(|| url.to_owned())
}

#[derive(Serialize)]
struct Page {
    title: String,
    shell: Shell,
    said: Vec<String>,
    onward: Vec<Onward>,
    /// The pull request the page follows, when it follows one.
    follow: Option<u64>,
    standing: Option<String>,
}

#[derive(Serialize)]
struct Confirm {
    title: String,
    shell: Shell,
    what: String,
    /// What goes with a model that is retired, and who still calls it.
    card: Vec<String>,
    fields: Vec<(String, String)>,
    back: String,
}

/// Whether the console acts in the person's own name now: the pack's and
/// the keeper's readings of the charter, and a sign-in kept for it.
pub async fn acts_for(console: &Console, reader: &Reader) -> bool {
    console.config.act_for_people
        && reader.session.token.is_some()
        && console
            .keeper
            .listing()
            .await
            .is_ok_and(|l| l.act_for_people)
}

async fn said(
    console: &Console,
    reader: &Reader,
    status: StatusCode,
    title: &str,
    said: Vec<String>,
    onward: Vec<Onward>,
    follow: Option<u64>,
) -> Response {
    let looked = Looked::read(console).await;
    let standing = match follow {
        Some(number) => standing(console, number).await.map(|(_, said)| said),
        None => None,
    };
    console.views.page(
        status,
        "acted.html",
        &Page {
            title: title.to_owned(),
            shell: Shell::new(console, reader, "act", &looked),
            said,
            onward,
            follow,
            standing,
        },
    )
}

/// A pull request's title, and where it stands, in words.
pub async fn standing(console: &Console, number: u64) -> Option<(String, String)> {
    let standing = console.keeper.standing(number).await.ok()?;
    let said = match (standing.state.as_str(), standing.gate.as_str()) {
        ("merged", _) => format!("#{number} is merged."),
        ("closed", _) => format!("#{number} was closed without a merge."),
        (_, gate) if let Some(why) = &standing.gate_run => {
            words::not_judged(&[number], gate != "pending", why)
        }
        (_, "pending") => format!("#{number} is open and waits for the gate's checks."),
        (_, "passed") => {
            format!("#{number} is open, and the gate passed it. It is not merged yet.")
        }
        (_, gate) => format!(
            "#{number} is open. The gate: {}.",
            gate.trim_end_matches('.')
        ),
    };
    Some((standing.title, said))
}

/// What the action's pull request leaves as it is until it is merged. A
/// declaration has none: it is accepted, not merged as it is.
fn state_of(action: &Action, record: &Snapshot) -> Option<Said> {
    match action {
        Action::Pin(pin) => Some(Said::pin(record, pin)),
        Action::Request(request) => match request {
            Request::Decide { decision, option } => Some(Said::decide(record, decision, option)),
            Request::Hold => Some(Said::hold(record)),
            Request::Release => Some(Said::release(record)),
            Request::Retire { workload } => WorkloadRef::parse(workload)
                .ok()
                .map(|w| Said::retire(record, &w)),
            Request::NewVersion { workload, .. } => WorkloadRef::parse(workload)
                .ok()
                .map(|w| Said::new_version(&w)),
            _ => None,
        },
    }
}

fn back_to(action: &Action) -> String {
    match action {
        Action::Request(
            Request::Run { workload }
            | Request::NewVersion { workload, .. }
            | Request::Retire { workload }
            | Request::Accept { workload },
        ) => {
            format!("/workloads/{workload}")
        }
        Action::Request(Request::Decide { decision, .. }) => format!("/decisions/{decision}"),
        Action::Request(Request::Approve { change }) => format!("/decisions/{change}"),
        Action::Request(Request::Hold | Request::Release) | Action::Pin(_) => {
            "/platform".to_owned()
        }
        Action::Request(Request::Declare { .. } | Request::Amend { .. }) => "/".to_owned(),
    }
}

fn onward_to(href: String) -> Onward {
    Onward {
        label: "Back to the page".to_owned(),
        href,
    }
}

/// `POST /act`.
pub async fn act(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    Form(asked): Form<Asked>,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return crate::server::see_other("/sign-in");
    };
    if !form_is_ours(&console, &headers, &reader, &asked.form) {
        return (
            StatusCode::FORBIDDEN,
            "This form did not come from the console's own page.\n",
        )
            .into_response();
    }
    let action = match action(&asked) {
        Ok(action) => action,
        Err(why) => {
            return said(
                &console,
                &reader,
                StatusCode::UNPROCESSABLE_ENTITY,
                "Nothing was sent",
                vec![format!("Nothing was sent: {why}.")],
                vec![onward_to("/".into())],
                None,
            )
            .await;
        }
    };
    let back = back_to(&action);
    let own_name = acts_for(&console, &reader).await;
    if action.in_own_name() && !own_name {
        let why = match &action {
            Action::Request(r) => crate::ask::instead(r, &console.config.cluster),
            Action::Pin(pin) => format!(
                "That is done in your own name, which is off in this console: tenir pin {} {} \
                 --cluster {}, or ask ops to let people act in their own name here.",
                pin.component, pin.version, console.config.cluster
            ),
        };
        return said(
            &console,
            &reader,
            StatusCode::FORBIDDEN,
            "Not done here",
            vec![why],
            vec![onward_to(back)],
            None,
        )
        .await;
    }
    if action.asks_once_more() && asked.confirmed != "yes" {
        let record = console.keeper.record().await.ok();
        let looked = Looked::read(&console).await;
        let mut fields: Vec<(String, String)> = [
            ("kind", &asked.kind),
            ("workload", &asked.workload),
            ("image", &asked.image),
            ("team", &asked.team),
            ("name", &asked.name),
            ("decision", &asked.decision),
            ("option", &asked.option),
            ("change", &asked.change),
        ]
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect();
        fields.push(("nonce".into(), crate::sessions::random()));
        let card = match &record {
            Some(record) => card(&console, &action, record).await,
            None => Vec::new(),
        };
        fields.push(("confirmed".into(), "yes".into()));
        return console.views.ok(
            "confirm.html",
            &Confirm {
                title: action.heading(),
                shell: Shell::new(&console, &reader, "act", &looked),
                what: action.what(record.as_ref()),
                card,
                fields,
                back,
            },
        );
    }
    if asked.nonce.is_empty() || !console.sessions.first_time(&reader.cookie, &asked.nonce) {
        return said(
            &console,
            &reader,
            StatusCode::CONFLICT,
            "Sent already",
            vec!["This was sent already, once. Nothing was sent again.".to_owned()],
            vec![onward_to(back)],
            None,
        )
        .await;
    }
    let login = reader.login().to_owned();
    match &action {
        Action::Request(Request::Run { workload }) => {
            match console.keeper.start_run(workload, &login).await {
                Ok(job) => {
                    let line = format!(
                        "Sent. The run {job} of {workload} started. Its page shows it while it \
                         runs, and how it ended."
                    );
                    let onward = vec![Onward {
                        label: workload.clone(),
                        href: back,
                    }];
                    said(
                        &console,
                        &reader,
                        StatusCode::OK,
                        "Run started",
                        vec![line],
                        onward,
                        None,
                    )
                    .await
                }
                Err(e) => refused(&console, &reader, &e, back).await,
            }
        }
        Action::Request(request @ (Request::NewVersion { .. } | Request::Retire { .. }))
            if !own_name =>
        {
            match console.keeper.prepare(request, &login).await {
                Ok(prepared) => {
                    let mut onward = Vec::new();
                    if let Some(url) = prepared.url.as_deref().and_then(address) {
                        onward.push(Onward {
                            label: "Open on GitHub".into(),
                            href: url,
                        });
                    }
                    onward.push(onward_to(back));
                    let opened = if prepared.updated {
                        "updated"
                    } else {
                        "opened"
                    };
                    let line = format!(
                        "Sent. Tenir {opened} #{}, {}, in its own name. The gate judges it, and a \
                         person the charter names approves it on GitHub.",
                        prepared.number, prepared.title
                    );
                    // The page is read again while it follows the pull
                    // request, so its words hold until the merge.
                    let record = console.keeper.record().await.ok();
                    let state = record.and_then(|r| state_of(&action, &r));
                    let mut lines: Vec<String> = state
                        .map(|s| s.until(prepared.number))
                        .into_iter()
                        .collect();
                    lines.push(line);
                    let follow = Some(prepared.number);
                    said(
                        &console,
                        &reader,
                        StatusCode::OK,
                        "Tenir prepares it",
                        lines,
                        onward,
                        follow,
                    )
                    .await
                }
                Err(e) => refused(&console, &reader, &e, back).await,
            }
        }
        _ => in_own_name(&console, &reader, &action, back).await,
    }
}

/// The card of the retirement of a model, and none for anything else.
async fn card(console: &Console, action: &Action, record: &Snapshot) -> Vec<String> {
    let Action::Request(Request::Retire { workload }) = action else {
        return Vec::new();
    };
    match WorkloadRef::parse(workload) {
        Ok(w) if leaving::is_model(record, &w) => {
            leaving::told(record, &w, console.keeper.leaving(&w).await.ok())
        }
        _ => Vec::new(),
    }
}

async fn refused(console: &Console, reader: &Reader, e: &KeeperError, back: String) -> Response {
    let (status, line) = match e {
        KeeperError::Refused { why, .. } => (
            StatusCode::CONFLICT,
            format!("Nothing was done: {}.", why.trim_end_matches('.')),
        ),
        KeeperError::Silent { .. } => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Nothing was done: Tenir's keeper does not answer now. Runs do not depend on the \
             console. Try again when it does."
                .to_owned(),
        ),
    };
    said(
        console,
        reader,
        status,
        "Not done",
        vec![line],
        vec![onward_to(back)],
        None,
    )
    .await
}

/// How long the console waits for the gate to pass what it opened in a
/// person's name, to merge it in their name: an answer, a hold, a release.
pub const PATIENCE: Duration = Duration::from_secs(180);

async fn in_own_name(
    console: &Arc<Console>,
    reader: &Reader,
    action: &Action,
    back: String,
) -> Response {
    let Some(token) = reader.session.token.clone() else {
        return said(
            console,
            reader,
            StatusCode::FORBIDDEN,
            "Not done here",
            vec!["Sign in again to act in your own name.".into()],
            vec![onward_to(back)],
            None,
        )
        .await;
    };
    let Ok(login) = Login::parse(reader.login()) else {
        return said(
            console,
            reader,
            StatusCode::FORBIDDEN,
            "Not done here",
            vec!["Your login is not one the charter names.".into()],
            vec![onward_to(back)],
            None,
        )
        .await;
    };
    let hands = console.hands.clone();
    let not = |why: String| format!("Nothing was opened: {why}");
    if let Action::Request(Request::Approve { change }) = action {
        return match hands.approve(token.expose(), *change).await {
            Ok(false) => {
                let line = format!(
                    "#{change} is not approved: GitHub took no approval from {login}. It takes \
                     none from the person who opened it."
                );
                let onward = vec![onward_to(back)];
                said(
                    console,
                    reader,
                    StatusCode::OK,
                    "Not approved",
                    vec![line],
                    onward,
                    Some(*change),
                )
                .await
            }
            Ok(true) => {
                let line = format!(
                    "{login} approved #{change} on GitHub, as a review of their own. It counts \
                     where the charter names {login} for it."
                );
                let onward = vec![onward_to(back)];
                said(
                    console,
                    reader,
                    StatusCode::OK,
                    "Approved",
                    vec![line],
                    onward,
                    Some(*change),
                )
                .await
            }
            Err(e) => {
                let onward = vec![onward_to(back)];
                said(
                    console,
                    reader,
                    StatusCode::BAD_GATEWAY,
                    "Not done",
                    vec![not(e)],
                    onward,
                    None,
                )
                .await
            }
        };
    }
    let record = match hands.record(token.expose()).await {
        Ok(record) => record,
        Err(e) => {
            return said(
                console,
                reader,
                StatusCode::BAD_GATEWAY,
                "Not done",
                vec![not(format!(
                    "the record could not be read with your sign-in: {e}"
                ))],
                vec![onward_to(back)],
                None,
            )
            .await;
        }
    };
    let workload = |w: &str| WorkloadRef::parse(w).map_err(|e| format!("{w}: {e}"));
    // Whether the console merges it once the gate has passed it.
    let built: Result<(Edit, bool), String> = match action {
        Action::Request(Request::Decide { decision, option }) => {
            tenir_api::actions::decide(&record, &login, decision, option, Timestamp::now())
                .map(|c| (Edit::Change(c), true))
                .map_err(|e| e.to_string())
        }
        Action::Request(Request::Hold) => tenir_api::actions::hold(&record, &login)
            .map(|asked| (asked, true))
            .map_err(|e| e.to_string()),
        Action::Request(Request::Release) => tenir_api::actions::release(&record, &login)
            .map(|asked| (asked, true))
            .map_err(|e| e.to_string()),
        Action::Pin(pin) => tenir_api::actions::pin(&record, &login, pin)
            .map(|asked| (asked, true))
            .map_err(|e| e.to_string()),
        Action::Request(Request::NewVersion { workload: w, image }) => workload(w).and_then(|w| {
            tenir_api::actions::new_version(&record, &login, &w, image)
                .map(|c| (Edit::Change(c), false))
                .map_err(|e| e.to_string())
        }),
        Action::Request(Request::Retire { workload: w }) => workload(w).and_then(|w| {
            tenir_api::actions::retire(&record, &login, &w)
                .map(|c| (Edit::Change(c), false))
                .map_err(|e| e.to_string())
        }),
        Action::Request(Request::Declare { image, team, name }) => {
            match (
                tenir_record::Name::new(team.clone()),
                tenir_record::Name::new(name.clone()),
            ) {
                (Ok(team), Ok(name)) => {
                    tenir_api::actions::declare(&record, &login, image, &team, &name)
                        .map(|c| (Edit::Change(c), false))
                        .map_err(|e| e.to_string())
                }
                _ => Err(format!("{team}/{name} is not a workload's name")),
            }
        }
        Action::Request(Request::Accept { workload: w }) => {
            let w = match workload(w) {
                Ok(w) => w,
                Err(why) => {
                    return said(
                        console,
                        reader,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Not done",
                        vec![not(why)],
                        vec![onward_to(back)],
                        None,
                    )
                    .await;
                }
            };
            if let Err(e) = tenir_api::actions::accept(&record, &login, &w) {
                return said(
                    console,
                    reader,
                    StatusCode::FORBIDDEN,
                    "Not done",
                    vec![not(e.to_string())],
                    vec![onward_to(back)],
                    None,
                )
                .await;
            }
            let (team, bot): (Vec<String>, String) = tenir_api::actions::charter(&record)
                .map(|c| {
                    (
                        c.people
                            .teams
                            .get(&w.team)
                            .map(|m| m.iter().map(ToString::to_string).collect())
                            .unwrap_or_default(),
                        c.bot.to_string(),
                    )
                })
                .unwrap_or_default();
            return match hands.accept(token.expose(), &w, &team, &bot).await {
                Ok(number) => {
                    said(
                        console,
                        reader,
                        StatusCode::OK,
                        "Accepted",
                        vec![format!(
                            "{login} accepted {w}: #{number} merged in their name."
                        )],
                        vec![onward_to(back)],
                        Some(number),
                    )
                    .await
                }
                Err(e) => {
                    said(
                        console,
                        reader,
                        StatusCode::BAD_GATEWAY,
                        "Not done",
                        vec![not(e)],
                        vec![onward_to(back)],
                        None,
                    )
                    .await
                }
            };
        }
        Action::Request(Request::Run { .. } | Request::Approve { .. }) => {
            Err("that is not done in a person's name".into())
        }
        Action::Request(amend @ Request::Amend { .. }) => {
            Err(crate::ask::cannot_amend(amend).unwrap_or_default())
        }
    };
    let (change, merge) = match built {
        Ok((Edit::Change(change), merge)) => (change, merge),
        // Nothing is opened: the page says what is so.
        Ok((Edit::Already(so), _)) => {
            return said(
                console,
                reader,
                StatusCode::OK,
                "Nothing to do",
                vec![so],
                vec![onward_to(back)],
                None,
            )
            .await;
        }
        Err(why) => {
            return said(
                console,
                reader,
                StatusCode::FORBIDDEN,
                "Not done",
                vec![not(why)],
                vec![onward_to(back)],
                None,
            )
            .await;
        }
    };
    let change = leaving::on(change, &card(console, action, &record).await);
    let (number, url) = match hands.open(token.expose(), login.as_str(), &change).await {
        Ok(opened) => opened,
        Err(e) => {
            return said(
                console,
                reader,
                StatusCode::BAD_GATEWAY,
                "Not done",
                not(e).lines().map(str::to_owned).collect(),
                vec![onward_to(back)],
                None,
            )
            .await;
        }
    };
    let mut onward = Vec::new();
    if let Some(url) = address(&url) {
        onward.push(Onward {
            label: "Open on GitHub".into(),
            href: url,
        });
    }
    onward.push(onward_to(back));
    // The state first, in words that hold until the merge: the page stays
    // open while the line below them follows the pull request.
    let state = state_of(action, &record);
    let mut lines: Vec<String> = state.iter().map(|s| s.until(number)).collect();
    lines.push(format!(
        "{login} opened #{number}, {}, in their own name.",
        change.title
    ));
    if merge {
        lines.push(format!(
            "If the gate passes it within {} minutes, the console merges it in your name. If #{number} \
             is still open after that, merge it on GitHub yourself. This page follows it.",
            PATIENCE.as_secs() / 60
        ));
        let console = console.clone();
        let cookie = reader.cookie.clone();
        tokio::spawn(async move { merge_once_passed(&console, &cookie, number).await });
    } else {
        let next = if state.is_some() {
            MERGE_IT_YOURSELF
        } else {
            ACCEPT_IT
        };
        lines.push(format!("{next} This page follows it."));
    }
    said(
        console,
        reader,
        StatusCode::OK,
        "Opened in your name",
        lines,
        onward,
        Some(number),
    )
    .await
}

/// Merges, in the person's name, a change they opened once the gate has
/// passed it, while their session and its sign-in last.
async fn merge_once_passed(console: &Console, cookie: &str, number: u64) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Some(token) = console.sessions.find(cookie).and_then(|s| s.token) else {
            return;
        };
        match console.keeper.standing(number).await {
            Ok(s) if s.state != "open" => return,
            Ok(s) if s.gate == "passed" => {
                if let Err(e) = console.hands.merge(token.expose(), number).await {
                    eprintln!("tenir console: #{number} could not be merged: {e}");
                }
                return;
            }
            Ok(s) if s.gate != "pending" => return,
            _ => {}
        }
    }
}

#[derive(Serialize)]
struct Following {
    title: String,
    shell: Shell,
    said: Vec<String>,
    onward: Vec<Onward>,
    follow: Option<u64>,
    standing: Option<String>,
}

/// `GET /changes/<number>`: where a pull request stands, as the page that
/// follows it refreshes it.
pub async fn following(
    State(console): State<Arc<Console>>,
    Path(number): Path<u64>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    let (title, standing) = match standing(&console, number).await {
        Some((title, said)) => (format!("#{number}, {title}"), said),
        None => (
            format!("#{number}"),
            "The keeper does not say where it stands now.".to_owned(),
        ),
    };
    let url = format!("{}/pull/{number}", console.config.repository.url());
    console.views.ok(
        "acted.html",
        &Following {
            title,
            shell: Shell::new(&console, &reader, "act", &looked),
            said: Vec::new(),
            onward: vec![Onward {
                label: "Open on GitHub".into(),
                href: url,
            }],
            follow: Some(number),
            standing: Some(standing),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_asked_once_more_names_what_it_confirms() {
        let decide = Action::Request(Request::Decide {
            decision: "20261120t070003-release-notes-memory".into(),
            option: "raise".into(),
        });
        assert_eq!(decide.heading(), "Answer this decision?");
        assert_eq!(Action::Request(Request::Hold).heading(), "Hold Tenir?");
        let retire = Action::Request(Request::Retire {
            workload: "growth/release-notes".into(),
        });
        assert_eq!(retire.heading(), "Retire growth/release-notes?");
        assert!(decide.asks_once_more() && retire.asks_once_more());
    }

    fn tree(name: &str) -> Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(name);
        let mut files = std::collections::BTreeMap::new();
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let name = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        Snapshot::from_files(files).0
    }

    fn retire_of(workload: &str) -> Action {
        Action::Request(Request::Retire {
            workload: workload.into(),
        })
    }

    #[test]
    fn the_question_of_a_retirement_is_true_of_a_task_an_agent_that_serves_and_no_record() {
        let placed = tree("agents-placed");
        let said = retire_of("growth/release-helper").what(Some(&placed));
        assert!(
            said.contains("cannot yet take a placed agent off the platform"),
            "{said}"
        );
        assert!(said.contains("keeps serving"), "{said}");
        let said = retire_of("growth/release-notes").what(Some(&tree("lab")));
        assert!(
            said.contains("Tenir takes it off the platform, with its runs and its schedule"),
            "{said}"
        );
        let said = retire_of("growth/release-helper").what(None);
        assert!(
            said.contains("a placed agent that serves its callers does not yet"),
            "{said}"
        );
    }

    #[test]
    fn the_question_of_an_agent_that_never_served_has_no_runs_or_schedule() {
        let mut tried = tree("agents-placed");
        for platform in tried.platforms.values_mut() {
            for agent in &mut platform.agents {
                agent.trying = true;
            }
        }
        let said = retire_of("growth/release-helper").what(Some(&tried));
        assert!(said.contains("Tenir takes it off the platform."), "{said}");
        assert!(
            !said.contains("schedule") && !said.contains("keeps serving"),
            "{said}"
        );
        let accepted = retire_of("growth/release-helper").what(Some(&tree("agents-accepted")));
        assert!(
            !accepted.contains("schedule") && !accepted.contains("keeps serving"),
            "{accepted}"
        );
    }
}
