// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper is refused, or cannot read, while it looks after models.
//!
//! Most of it reaches no status: the keeper asks again by itself, says it
//! once in its log, and tells the team that the model is on its way. A
//! scenario would then wait until its time is over, and say only that. So the
//! keeper asks the cluster through [`Through`], which passes each question on
//! and listens to the answers. A right that the keeper lacks ends the
//! scenario at once. A question that found no answer does not, since the
//! keeper asks again: only the third time in a row.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use k8s_openapi::api::batch::v1::Job;
use tenir_cluster::for_models::{Seen, Served};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
use tenir_record::Name;

/// How many times in a row something may go wrong that can pass by itself,
/// the last of them counted.
pub const IN_A_ROW: u32 = 3;

/// Whether a sentence, of Kubernetes or of the keeper, says that the keeper
/// may not do something.
pub fn is_forbidden(sentence: &str) -> bool {
    let sentence = sentence.to_lowercase();
    ["forbidden", "the cluster refuses"]
        .iter()
        .any(|words| sentence.contains(words))
}

#[derive(Debug, Default)]
struct Kept {
    /// What ends the scenario.
    fatal: Option<String>,
    /// How many times in a row each question found no answer.
    in_a_row: BTreeMap<&'static str, u32>,
    /// What found no answer since somebody asked last.
    missed: Vec<String>,
    /// Argo CD applied the keeper's right to read what models run on.
    may_read: bool,
    /// The cluster let the keeper start a fetch.
    started: bool,
}

/// What was refused or not answered, whichever keeper asked.
#[derive(Debug, Clone, Default)]
pub struct Refusals(Arc<Mutex<Kept>>);

impl Refusals {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why the scenario ends: the first right that the keeper lacks, but for
    /// one that is on its way, or what found no answer [`IN_A_ROW`] times.
    pub fn fatal(&self) -> Option<String> {
        self.kept().fatal.clone()
    }

    /// What found no answer since this was asked last. The keeper asks again.
    pub fn missed(&self) -> Vec<String> {
        std::mem::take(&mut self.kept().missed)
    }

    /// From now on the keeper has to be able to read the models that KServe
    /// serves: the kinds are there before Argo CD has applied the right.
    pub fn may_read(&self) {
        self.kept().may_read = true;
    }

    fn heard(&self, what: &'static str, why: Option<&str>) {
        let mut kept = self.kept();
        let Some(why) = why else {
            kept.in_a_row.remove(what);
            return;
        };
        let times = kept.in_a_row.entry(what).or_default();
        *times += 1;
        let times = *times;
        let said = format!("{what}: {why}");
        if is_forbidden(why) {
            kept.fatal.get_or_insert(said);
        } else if times >= IN_A_ROW {
            kept.fatal
                .get_or_insert(format!("{said} ({times} times in a row)"));
        } else {
            kept.missed.push(said);
        }
    }

    fn read<T>(&self, what: &'static str, answer: &Result<T, String>) {
        self.heard(what, answer.as_ref().err().map(String::as_str));
    }

    /// The right to start a fetch comes with the team's namespace, a moment
    /// after the model is placed. Until the first start that works, the
    /// cluster may refuse it.
    fn start(&self, answer: &Result<(), String>) {
        match answer {
            Err(why) if is_forbidden(why) && !self.kept().started => return,
            Err(_) => {}
            Ok(()) => self.kept().started = true,
        }
        self.read("starting the fetch of a model's files", answer);
    }

    /// A pod that only just started may have no log yet. A right that is
    /// missing is another matter.
    fn log(&self, answer: &Result<String, String>) {
        if !answer.as_ref().is_err_and(|why| !is_forbidden(why)) {
            self.read("the log of a fetch", answer);
        }
    }

    /// A server that the keeper may not see is an answer of its own.
    fn server(&self, answer: &Result<Server, String>) {
        let why = match answer {
            Ok(Server::Refused(why)) | Err(why) => Some(why.as_str()),
            Ok(Server::Ready | Server::Starting(_)) => None,
        };
        self.heard("the server of a model", why);
    }

    fn for_models(&self, answer: &Result<Seen, String>) {
        self.read("what the cluster has of what models run on", answer);
        let may_read = self.kept().may_read;
        if let Some(seen) = answer.as_ref().ok().filter(|_| may_read) {
            let why = match &seen.served {
                Served::Read(_) => None,
                Served::Unread(why) => Some(why.as_str()),
            };
            self.heard("the models that KServe serves", why);
        }
    }
}

/// What the keeper asks with, heard.
pub struct Through<T> {
    pub asks: T,
    pub refusals: Refusals,
}

impl<T: ReadForModels> ReadForModels for Through<T> {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(async {
            let answer = self.asks.read().await;
            self.refusals.for_models(&answer);
            answer
        })
    }
}

impl<T: OnCluster> OnCluster for Through<T> {
    fn fetches<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async move {
            let answer = self.asks.fetches(team).await;
            self.refusals.read("the fetches of models' files", &answer);
            answer
        })
    }

    fn log<'a>(&'a self, team: &'a Name, pod: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let answer = self.asks.log(team, pod).await;
            self.refusals.log(&answer);
            answer
        })
    }

    fn start<'a>(&'a self, team: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        Box::pin(async move {
            let answer = self.asks.start(team, job).await;
            self.refusals.start(&answer);
            answer
        })
    }

    fn delete<'a>(&'a self, team: &'a Name, job: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let answer = self.asks.delete(team, job).await;
            self.refusals.read("stopping a fetch", &answer);
            answer
        })
    }

    fn node_answers<'a>(&'a self, node: &'a str) -> Answer<'a, Option<bool>> {
        Box::pin(async move {
            let answer = self.asks.node_answers(node).await;
            self.refusals.read("a node", &answer);
            answer
        })
    }

    fn server<'a>(&'a self, team: &'a Name, name: &'a str, copies: u32) -> Answer<'a, Server> {
        Box::pin(async move {
            let answer = self.asks.server(team, name, copies).await;
            self.refusals.server(&answer);
            answer
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_RIGHT: &str = "ApiError: jobs.batch is forbidden: User \"keeper\" cannot create resource \"jobs\": Forbidden";

    fn no<T>(why: &str) -> Result<T, String> {
        Err(why.to_owned())
    }

    #[test]
    fn a_right_that_is_missing_is_known_by_its_words() {
        for sentence in [
            NO_RIGHT,
            "placed on lab: the cluster refuses the fetch of its files. Ops look at what Argo CD applied",
        ] {
            assert!(is_forbidden(sentence), "{sentence}");
        }
        for sentence in [
            "the server of support/qwen3 could not be read: timed out",
            "placed on lab: the fetch of its files starts once Argo CD has applied Tenir's right to start it. If that takes longer than 5 minutes, something is wrong, and what ops look at is said here",
        ] {
            assert!(!is_forbidden(sentence), "{sentence}");
        }
    }

    #[test]
    fn a_fetch_may_be_refused_until_its_right_is_there() {
        let refusals = Refusals::default();
        refusals.start(&no(NO_RIGHT));
        assert_eq!(refusals.fatal(), None);
        refusals.start(&Ok(()));
        refusals.start(&no(NO_RIGHT));
        let why = refusals.fatal().expect("a refusal");
        assert!(why.ends_with(NO_RIGHT), "{why}");
    }

    #[test]
    fn the_models_are_read_once_the_right_is_there() {
        let refusals = Refusals::default();
        let seen = |served| {
            Ok(Seen {
                cert_manager: tenir_cluster::for_models::There::Nothing,
                kserve: tenir_cluster::for_models::There::Nothing,
                router_kinds: Vec::new(),
                default_storage_class: None,
                no_application: Vec::new(),
                unpinned: Vec::new(),
                namespaces: Vec::new(),
                served,
            })
        };
        refusals.for_models(&seen(Served::Unread(NO_RIGHT.into())));
        assert_eq!(refusals.fatal(), None);
        refusals.may_read();
        refusals.for_models(&seen(Served::Read(Vec::new())));
        assert_eq!(refusals.fatal(), None);
        refusals.for_models(&seen(Served::Unread(NO_RIGHT.into())));
        assert!(refusals.fatal().is_some());
    }

    #[test]
    fn what_finds_no_answer_ends_it_the_third_time_in_a_row() {
        let refusals = Refusals::default();
        let fails = || refusals.server(&no("timed out"));
        fails();
        fails();
        assert_eq!(refusals.missed().len(), 2);
        assert!(refusals.missed().is_empty());
        refusals.server(&Ok(Server::Ready));
        fails();
        // Another question does not count for this one.
        refusals.read::<()>("a node", &no("timed out"));
        fails();
        assert_eq!(refusals.fatal(), None);
        fails();
        assert_eq!(
            refusals.fatal().as_deref(),
            Some("the server of a model: timed out (3 times in a row)")
        );
    }

    #[test]
    fn a_server_that_the_keeper_may_not_see_ends_it_at_once() {
        let refusals = Refusals::default();
        refusals.server(&Ok(Server::Starting(Box::default())));
        assert_eq!(refusals.fatal(), None);
        refusals.server(&Ok(Server::Refused(NO_RIGHT.into())));
        assert!(refusals.fatal().is_some());
    }

    #[test]
    fn a_log_that_is_not_there_yet_is_no_failure() {
        let refusals = Refusals::default();
        for _ in 0..IN_A_ROW {
            refusals.log(&no("the container is waiting to start"));
        }
        assert_eq!(refusals.fatal(), None);
        refusals.log(&no(NO_RIGHT));
        assert!(refusals.fatal().is_some());
    }
}
