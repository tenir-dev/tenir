// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pages, and what every page shares: the header, with the cluster's
//! name, the pages, how many decisions wait for the reader, the search box,
//! Ask, when the keeper last looked and the account; and the banner that
//! says since when the keeper has not answered.

pub mod changelog;
pub mod decisions;
pub mod facts;
pub mod home;
pub mod model;
pub mod platform;
pub mod said;
pub mod search;
pub mod signin;
pub mod tenir;
pub mod workload;

pub use facts::record_facts;

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use serde::Serialize;
use tenir_chat::{Listing, Matter, MatterKind};
use tenir_record::Snapshot;

use crate::keeper::{KeeperError, Status};
use crate::server::{Console, Reader};

/// The pages' routes.
pub fn router() -> Router<Arc<Console>> {
    Router::new()
        .route("/", get(home::page))
        .route("/workloads/{team}/{name}", get(workload::page))
        .route(
            "/workloads/{team}/{name}/runs/{run}/log",
            get(workload::log),
        )
        .route("/platform", get(platform::page))
        .route("/decisions", get(decisions::list))
        .route("/decisions/{id}", get(decisions::one))
        .route("/changelog", get(changelog::list))
        .route("/changelog/{entry}", get(changelog::entry))
        .route("/search", get(search::page))
}

/// What a page read of the keeper when it was opened: nothing more is
/// kept.
pub struct Looked {
    pub status: Result<Status, KeeperError>,
    pub listing: Result<Listing, KeeperError>,
    pub record: Result<Snapshot, KeeperError>,
}

impl Looked {
    pub async fn read(console: &Console) -> Self {
        let (status, listing, record) = tokio::join!(
            console.keeper.status(),
            console.keeper.listing(),
            console.keeper.record()
        );
        if let Ok(listing) = &listing {
            console.heard_switch(listing.act_for_people);
        }
        Self {
            status,
            listing,
            record,
        }
    }

    /// Whether the keeper did not answer.
    pub fn silent(&self) -> Option<&KeeperError> {
        [
            self.status.as_ref().err(),
            self.listing.as_ref().err(),
            self.record.as_ref().err(),
        ]
        .into_iter()
        .flatten()
        .find(|e| matches!(e, KeeperError::Silent { .. }))
    }

    /// The matters that are still open.
    pub fn open_matters(&self) -> Vec<&Matter> {
        self.listing
            .as_ref()
            .map(|l| l.matters.iter().filter(|m| m.is_open()).collect())
            .unwrap_or_default()
    }
}

/// Who the reader is in the charter: in ops, on which teams.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Crews {
    pub login: String,
    pub ops: bool,
    pub teams: Vec<String>,
}

impl Crews {
    pub fn of(record: Option<&Snapshot>, login: &str) -> Self {
        let charter = record.and_then(|r| r.charters.values().next());
        Self {
            login: login.to_owned(),
            ops: charter.is_some_and(|c| c.is_ops(login)),
            teams: charter
                .map(|c| {
                    c.people
                        .teams
                        .keys()
                        .filter(|team| c.is_member(team, login))
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Whether the reader is in the crew that the record names `owner`:
    /// `ops`, or a team's name.
    pub fn is_in(&self, owner: &str) -> bool {
        if owner == "ops" {
            self.ops
        } else {
            self.teams.iter().any(|t| t == owner)
        }
    }

    fn team_of(&self, workload: Option<&str>) -> bool {
        workload
            .and_then(|w| w.split_once('/'))
            .is_some_and(|(team, _)| self.teams.iter().any(|t| t == team))
    }

    /// Whether a matter waits for the reader: a decision the charter lets
    /// them answer, a workload of their teams that is unmet, a draft of
    /// their teams whose time runs out, or a change that waits for their
    /// approval.
    pub fn waits_for_me(&self, matter: &Matter) -> bool {
        let answers = matter
            .asked
            .as_ref()
            .is_some_and(|a| a.is_open() && self.is_in(&a.owner));
        match matter.kind {
            MatterKind::Unmet => answers || self.team_of(matter.workload.as_deref()),
            MatterKind::Decision => answers,
            MatterKind::Draft => self.team_of(matter.workload.as_deref()),
            // A run's log that addresses Tenir is its team's and ops' to see.
            MatterKind::Security => self.ops || self.team_of(matter.workload.as_deref()),
            MatterKind::Change => matter.waiting.as_ref().is_some_and(|w| {
                let said = w.waits_for.to_ascii_lowercase();
                let named = |who: &str| {
                    said.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                        .any(|word| word == who.to_ascii_lowercase())
                };
                named(&self.login)
                    || (self.ops && said.contains("from ops"))
                    || self
                        .teams
                        .iter()
                        .any(|t| said.contains(&format!("from {}", t.to_ascii_lowercase())))
            }),
        }
    }
}

/// The banner of a keeper that does not answer: for a page opened now,
/// which shows nothing from it, and for a page that stays open, which
/// shows what it read then.
#[derive(Debug, Clone, Serialize)]
pub struct Silent {
    pub fresh: String,
    pub stale: String,
}

/// What every page shares.
#[derive(Debug, Clone, Serialize)]
pub struct Shell {
    pub cluster: String,
    pub looked: String,
    pub login: String,
    pub form: String,
    pub page: &'static str,
    /// How many decisions wait for the reader.
    pub waiting: usize,
    pub query: String,
    pub ask: String,
    /// The page's own path, which a question is asked from.
    pub path: String,
    /// What a question asked from the page is about, for the ask box's
    /// first line.
    pub about: String,
    /// Whether the ask panel goes beside the page.
    pub panel: bool,
    /// Whether the reader acts in their own name here: the charter's
    /// switch, as the pack and the keeper read it, and their sign-in kept.
    pub acts: bool,
    /// Whether the reader is in ops, and their teams.
    pub ops: bool,
    pub teams: Vec<String>,
    pub silent: Option<Silent>,
}

impl Shell {
    pub fn new(console: &Console, reader: &Reader, page: &'static str, looked: &Looked) -> Self {
        let crews = Crews::of(looked.record.as_ref().ok(), reader.login());
        let acts = console.config.act_for_people
            && reader.session.token.is_some()
            && looked.listing.as_ref().is_ok_and(|l| l.act_for_people);
        let waiting = looked
            .open_matters()
            .into_iter()
            .filter(|m| {
                matches!(m.kind, MatterKind::Decision | MatterKind::Change)
                    || (m.kind == MatterKind::Unmet
                        && m.asked.as_ref().is_some_and(|a| a.is_open()))
            })
            .filter(|m| crews.waits_for_me(m))
            .count();
        let now = Timestamp::now();
        let silent = looked.silent().map(|e| {
            let since = match e {
                KeeperError::Silent { since: Some(at), .. } => format!("since {}", clock(*at, now)),
                _ => format!(
                    "since the console started at {}",
                    clock(console.keeper.started(), now)
                ),
            };
            Silent {
                fresh: format!(
                    "Tenir's keeper has not answered {since}, so this page has nothing to show. Runs do not depend on the console."
                ),
                stale: format!(
                    "Tenir's keeper has not answered {since}. What you see is from then. Runs do not depend on the console."
                ),
            }
        });
        let looked = match (&looked.status, &silent) {
            (Ok(status), None) => status
                .at
                .as_deref()
                .and_then(|at| at.parse::<Timestamp>().ok())
                .map_or("keeper has not looked yet".to_owned(), |at| {
                    format!("keeper looked {}", ago(at, now))
                }),
            _ => "keeper not answering".to_owned(),
        };
        Self {
            cluster: console.config.cluster.clone(),
            looked,
            login: reader.login().to_owned(),
            form: reader.session.form.clone(),
            page,
            waiting,
            query: String::new(),
            ask: format!("/ask?from={}", crate::signin::encoded(page_path(page))),
            path: page_path(page).to_owned(),
            about: about(page_path(page), &console.config.cluster),
            panel: page != "ask",
            acts,
            ops: crews.ops,
            teams: crews.teams.clone(),
            silent,
        }
    }
}

impl Shell {
    /// The shell of the page at `path`, which a question is asked from.
    #[must_use]
    pub fn at(mut self, path: &str) -> Self {
        if let Some(path) = crate::signin::local(path) {
            self.ask = format!("/ask?from={}", crate::signin::encoded(&path));
            self.about = about(&path, &self.cluster);
            self.path = path;
        }
        self
    }
}

/// The ask box's first line, for a question asked from the page at
/// `path`: what it is about, the workload of a workload's pages, the part
/// of the console a page shows, or the cluster, and what Tenir answers
/// from.
pub fn about(path: &str, cluster: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let subject = match parts.as_slice() {
        ["workloads", team, name, ..] => format!("{team}/{name}"),
        ["platform"] => "the platform".to_owned(),
        ["decisions"] => "the decisions".to_owned(),
        ["decisions", _] => "this decision".to_owned(),
        ["changelog"] => "the changelog".to_owned(),
        ["changelog", _] => "this change".to_owned(),
        ["changes", number] => format!("#{number}"),
        _ => format!("the cluster {cluster}"),
    };
    format!(
        "About {subject}. Tenir answers from what it keeps: runs and their logs, decisions, \
         the charter and the changelog."
    )
}

fn page_path(page: &str) -> &'static str {
    match page {
        "platform" => "/platform",
        "decisions" => "/decisions",
        "changelog" => "/changelog",
        _ => "/",
    }
}

/// How long ago, in a few words: "4 s ago", "3 min ago", "2 h ago".
pub fn ago(at: Timestamp, now: Timestamp) -> String {
    let seconds = (now.as_second() - at.as_second()).max(0);
    match seconds {
        0..60 => format!("{seconds} s ago"),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("on {}", moment(at)),
    }
}

/// A moment in UTC: `2026-11-20 07:12 UTC`.
pub fn moment(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

/// A moment in UTC, by the clock alone when it is today.
pub fn clock(at: Timestamp, now: Timestamp) -> String {
    if at.strftime("%Y-%m-%d").to_string() == now.strftime("%Y-%m-%d").to_string() {
        at.strftime("%H:%M UTC").to_string()
    } else {
        moment(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_chat::{Asked, Waiting};

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn times_read_in_a_few_words() {
        let now = at("2026-11-24T07:12:00Z");
        assert_eq!(ago(at("2026-11-24T07:11:56Z"), now), "4 s ago");
        assert_eq!(ago(at("2026-11-24T07:09:00Z"), now), "3 min ago");
        assert_eq!(ago(at("2026-11-24T05:00:00Z"), now), "2 h ago");
        assert_eq!(
            ago(at("2026-11-20T05:00:00Z"), now),
            "on 2026-11-20 05:00 UTC"
        );
        assert_eq!(clock(at("2026-11-24T07:12:04Z"), now), "07:12 UTC");
        assert_eq!(
            clock(at("2026-11-23T07:12:04Z"), now),
            "2026-11-23 07:12 UTC"
        );
    }

    fn matter(kind: MatterKind, workload: Option<&str>) -> Matter {
        Matter {
            key: "k".into(),
            kind,
            cluster: "lab".into(),
            workload: workload.map(str::to_owned),
            since: "2026-11-24T07:00:00Z".into(),
            what: "w".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: None,
            waiting: None,
            link: None,
            ended: None,
        }
    }

    #[test]
    fn a_question_is_about_the_page_it_is_asked_from() {
        let from = |path| about(path, "lab");
        assert_eq!(
            from("/workloads/growth/release-notes"),
            "About growth/release-notes. Tenir answers from what it keeps: runs and their logs, \
             decisions, the charter and the changelog."
        );
        let subject = |path| {
            from(path)
                .split(". Tenir answers")
                .next()
                .unwrap()
                .to_owned()
        };
        assert_eq!(subject("/"), "About the cluster lab");
        assert_eq!(
            subject("/workloads/growth/release-notes/runs/release-notes-29420580/log"),
            "About growth/release-notes"
        );
        assert_eq!(subject("/platform"), "About the platform");
        assert_eq!(subject("/decisions/16"), "About this decision");
        assert_eq!(
            subject("/changelog/20261120t070003-build"),
            "About this change"
        );
        assert_eq!(subject("/changes/31"), "About #31");
        assert_eq!(subject("/search?q=memory"), "About the cluster lab");
    }

    #[test]
    fn a_matter_waits_for_the_crew_that_answers_it() {
        let alice = Crews {
            login: "alice".into(),
            ops: false,
            teams: vec!["growth".into()],
        };
        let avery = Crews {
            login: "avery".into(),
            ops: true,
            teams: Vec::new(),
        };
        let unmet = matter(MatterKind::Unmet, Some("growth/notes"));
        assert!(alice.waits_for_me(&unmet));
        assert!(!avery.waits_for_me(&unmet));
        let mut asked = matter(MatterKind::Decision, None);
        asked.asked = Some(Asked {
            id: "d".into(),
            owner: "ops".into(),
            question: "q".into(),
            options: Vec::new(),
            given: None,
            withdrawn: None,
        });
        assert!(avery.waits_for_me(&asked));
        assert!(!alice.waits_for_me(&asked));
        let mut change = matter(MatterKind::Change, None);
        change.waiting = Some(Waiting {
            change: 16,
            title: "Place growth/weekly-digest on lab".into(),
            waits_for: "waits for approval from ops (avery): authority.team is ask".into(),
            kind: "a new team".into(),
        });
        assert!(avery.waits_for_me(&change));
        assert!(!alice.waits_for_me(&change));
        let draft = matter(MatterKind::Draft, Some("claims/intake"));
        assert!(!alice.waits_for_me(&draft));
    }
}
