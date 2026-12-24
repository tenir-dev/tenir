// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper is refused, or cannot read, while it looks after models.
//!
//! Most of it reaches no status: the keeper asks again by itself, says it
//! once in its log, and tells the team that the model is on its way. A
//! scenario would then wait until its time is over, and say only that. So the
//! keeper asks the cluster through [`Through`], which passes each question on
//! and keeps the first answer that says no.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use k8s_openapi::api::batch::v1::Job;
use tenir_cluster::for_models::{Seen, Served};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
use tenir_record::Name;

/// Words of the keeper, and of Kubernetes, for what it may not do or could
/// not read on the cluster.
const REFUSED: [&str; 5] = [
    "forbidden",
    "could not be read",
    "cannot be read",
    "the cluster does not say",
    "the cluster refuses",
];

/// Whether a sentence says that the keeper may not do something, or could not
/// read it.
pub fn is_refused(sentence: &str) -> bool {
    let sentence = sentence.to_lowercase();
    REFUSED.iter().any(|words| sentence.contains(words))
}

#[derive(Debug, Default)]
struct Kept {
    first: Option<String>,
    /// Argo CD applied the keeper's right to read what models run on.
    may_read: bool,
    /// The cluster let the keeper start a fetch.
    started: bool,
}

/// What was refused, whichever keeper asked.
#[derive(Debug, Clone, Default)]
pub struct Refusals(Arc<Mutex<Kept>>);

impl Refusals {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The first refusal, but for those that a right on its way explains.
    pub fn first(&self) -> Option<String> {
        self.kept().first.clone()
    }

    /// From now on the keeper has to be able to read the models that KServe
    /// serves: the kinds are there before Argo CD has applied the right.
    pub fn may_read(&self) {
        self.kept().may_read = true;
    }

    fn keep(&self, what: &str, why: &str) {
        let first = &mut self.kept().first;
        first.get_or_insert_with(|| format!("{what}: {why}"));
    }

    fn read<T>(&self, what: &str, answer: &Result<T, String>) {
        if let Err(why) = answer {
            self.keep(what, why);
        }
    }

    /// The right to start a fetch comes with the team's namespace, a moment
    /// after the model is placed. Until the first start that works, the
    /// cluster may refuse it.
    fn start(&self, answer: &Result<(), String>) {
        match answer {
            Ok(()) => self.kept().started = true,
            Err(why) if !is_refused(why) || self.kept().started => {
                self.keep("starting the fetch of a model's files", why);
            }
            Err(_) => {}
        }
    }

    /// A pod that only just started may have no log yet. A right that is
    /// missing is another matter.
    fn log(&self, answer: &Result<String, String>) {
        if let Err(why) = answer
            && is_refused(why)
        {
            self.keep("the log of a fetch", why);
        }
    }

    fn for_models(&self, answer: &Result<Seen, String>) {
        const WHAT: &str = "what the cluster has of what models run on";
        self.read(WHAT, answer);
        if let Ok(seen) = answer
            && let Served::Unread(why) = &seen.served
            && self.kept().may_read
        {
            self.keep("the models that KServe serves", why);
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

    fn server<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Server> {
        Box::pin(async move {
            let answer = self.asks.server(team, name).await;
            self.refusals.read("the server of a model", &answer);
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
    fn the_words_of_a_refusal_are_known() {
        for sentence in [
            NO_RIGHT,
            "the server of support/qwen3 could not be read: timed out",
            "placed on lab: its files are being fetched. The cluster does not say now how far that is, and Tenir asks again by itself",
            "placed on lab: the cluster refuses the fetch of its files. Ops look at what Argo CD applied",
        ] {
            assert!(is_refused(sentence), "{sentence}");
        }
        assert!(!is_refused(
            "placed on lab: the fetch of its files starts once Argo CD has applied Tenir's right to start it. If that takes longer than 5 minutes, something is wrong, and what ops look at is said here"
        ));
    }

    #[test]
    fn a_fetch_may_be_refused_until_its_right_is_there() {
        let refusals = Refusals::default();
        refusals.start(&no(NO_RIGHT));
        assert_eq!(refusals.first(), None);
        refusals.start(&Ok(()));
        refusals.start(&no(NO_RIGHT));
        let first = refusals.first().expect("a refusal");
        assert!(first.ends_with(NO_RIGHT), "{first}");

        let broken = Refusals::default();
        broken.start(&no("the Job is invalid"));
        assert!(broken.first().is_some());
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
        assert_eq!(refusals.first(), None);
        refusals.may_read();
        refusals.for_models(&seen(Served::Read(Vec::new())));
        assert_eq!(refusals.first(), None);
        refusals.for_models(&seen(Served::Unread(NO_RIGHT.into())));
        assert!(refusals.first().is_some());
    }

    #[test]
    fn a_server_that_cannot_be_read_is_kept_and_a_log_that_is_not_there_is_not() {
        let refusals = Refusals::default();
        refusals.log(&no("the container is waiting to start"));
        assert_eq!(refusals.first(), None);
        refusals.read::<Server>("the server of a model", &no("timed out"));
        refusals.log(&no(NO_RIGHT));
        assert_eq!(
            refusals.first().as_deref(),
            Some("the server of a model: timed out")
        );
    }
}
