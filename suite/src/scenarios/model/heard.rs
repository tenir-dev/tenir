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
//!
//! Prometheus is asked on another way than the keeper's own: its numbers come
//! through a port-forward ([`FromOutside`]), since the suite's
//! keeper runs outside the cluster, where the name of a Service leads nowhere.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use tenir_cluster::for_models::{Seen, Served};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::live::{Prometheus, Why};
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
use tenir_packs::render::model_proof::PROOF_JOB_LABEL;
use tenir_record::Name;
use tenir_record::values::Timestamp;

use super::prometheus::FromOutside;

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
    /// What the cluster let the keeper start: a fetch or a proof, and which
    /// Jobs by name.
    started: BTreeSet<String>,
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

    /// The rights to start a fetch and a proof come with the team's namespace,
    /// a moment after the model is placed. Until the first start of each that
    /// works, the cluster may refuse it. The guard on a right names the
    /// versions that the record places, so it is behind for a moment after each
    /// new one: it may refuse a Job until it let that Job through once. A guard
    /// that stays behind is in the status, which says that the cluster refuses.
    fn start(&self, what: &'static str, job: &str, answer: &Result<(), String>) {
        match answer {
            Err(why) if is_forbidden(why) => {
                let of = if why.contains(GUARD) { job } else { what };
                if !self.kept().started.contains(of) {
                    return;
                }
            }
            Err(_) => {}
            Ok(()) => {
                let started = [what.to_owned(), job.to_owned()];
                self.kept().started.extend(started);
            }
        }
        self.read(what, answer);
    }

    /// A pod that only just started may have no log yet. A right that is
    /// missing is another matter.
    fn log(&self, answer: &Result<String, String>) {
        if !answer.as_ref().is_err_and(|why| !is_forbidden(why)) {
            self.read("the log of a fetch or a proof", answer);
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

/// What Kubernetes calls a guard, when one refuses something.
const GUARD: &str = "ValidatingAdmissionPolicy";

const STARTS_A_FETCH: &str = "starting the fetch of a model's files";
const STARTS_A_PROOF: &str = "starting a part of a model's proof";

/// What the start of `job` is called.
fn starts(job: &Job) -> &'static str {
    let labels = job.metadata.labels.as_ref();
    let kind = labels.and_then(|labels| labels.get(PROOF_JOB_LABEL.0));
    if kind.is_some_and(|kind| kind == PROOF_JOB_LABEL.1) {
        STARTS_A_PROOF
    } else {
        STARTS_A_FETCH
    }
}

/// What the keeper asks with, heard.
pub struct Through<T> {
    pub asks: T,
    pub refusals: Refusals,
    /// The way to the cluster's Prometheus.
    pub prometheus: FromOutside,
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
            let name = job.metadata.name.as_deref().unwrap_or_default();
            self.refusals.start(starts(job), name, &answer);
            answer
        })
    }

    fn delete<'a>(&'a self, team: &'a Name, job: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let answer = self.asks.delete(team, job).await;
            self.refusals
                .read("deleting the Job of a fetch or a proof", &answer);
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

    fn pods_of<'a>(&'a self, team: &'a Name, name: &'a str) -> Answer<'a, Vec<Pod>> {
        Box::pin(async move {
            let answer = self.asks.pods_of(team, name).await;
            self.refusals.read("the pods of a model's server", &answer);
            answer
        })
    }

    fn kept<'a>(&'a self, team: &'a Name) -> Answer<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let answer = self.asks.kept(team).await;
            self.refusals.read("what the proofs came to", &answer);
            answer
        })
    }

    fn keep<'a>(&'a self, team: &'a Name, all: &'a BTreeMap<String, String>) -> Answer<'a, ()> {
        Box::pin(async move {
            let answer = self.asks.keep(team, all).await;
            self.refusals
                .read("writing down what the proofs came to", &answer);
            answer
        })
    }

    fn proofs<'a>(&'a self, team: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async move {
            let answer = self.asks.proofs(team).await;
            self.refusals.read("the proofs of models", &answer);
            answer
        })
    }

    fn door_ca(&self) -> Answer<'_, Option<String>> {
        Box::pin(async move {
            let answer = self.asks.door_ca().await;
            self.refusals
                .read("the certificate of the door's authority", &answer);
            answer
        })
    }

    fn number<'a>(
        &'a self,
        address: &'a str,
        query: &'a str,
        at: Timestamp,
    ) -> Answer<'a, Option<f64>> {
        Box::pin(async move {
            let answer = match self.prometheus.address(address) {
                Ok(here) => self.asks.number(&here, query, at).await,
                Err(why) => Err(format!("{why:#}")),
            };
            self.refusals.read("a number of Prometheus", &answer);
            answer
        })
    }

    /// A Prometheus that does not answer is no refusal: the status says so
    /// itself, and the scenario takes it away for a while.
    fn prometheus(&self, address: &str) -> Option<Result<Prometheus, Why>> {
        match self.prometheus.address(address) {
            Ok(here) => self.asks.prometheus(&here),
            Err(why) => Some(Err(Why::NoAnswer {
                address: address.to_owned(),
                detail: String::new(),
                why: format!("{why:#}"),
            })),
        }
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
    fn a_job_may_be_refused_until_its_right_is_there() {
        let refusals = Refusals::default();
        let fetch = |job, answer| refusals.start(STARTS_A_FETCH, job, &answer);
        fetch("fetch-1", no(NO_RIGHT));
        assert_eq!(refusals.fatal(), None);
        fetch("fetch-1", Ok(()));
        // The right to start a proof is another one.
        refusals.start(STARTS_A_PROOF, "proof-1", &no(NO_RIGHT));
        assert_eq!(refusals.fatal(), None);
        // The right is there for every fetch.
        fetch("fetch-2", no(NO_RIGHT));
        let why = refusals.fatal().expect("a refusal");
        assert!(why.ends_with(NO_RIGHT), "{why}");
    }

    #[test]
    fn a_guard_may_refuse_a_job_until_it_knows_its_version() {
        const BEHIND: &str = "ApiError: jobs.batch is forbidden: ValidatingAdmissionPolicy 'tenir-keeper-fetch-support' denied request";
        let refusals = Refusals::default();
        let fetch = |job, answer| refusals.start(STARTS_A_FETCH, job, &answer);
        fetch("fetch-1", Ok(()));
        fetch("fetch-2", no(BEHIND));
        fetch("fetch-2", Ok(()));
        assert_eq!(refusals.fatal(), None);
        fetch("fetch-1", no(BEHIND));
        assert!(refusals.fatal().is_some());
    }

    #[test]
    fn the_models_are_read_once_the_right_is_there() {
        let refusals = Refusals::default();
        let seen = |served| {
            Ok(Seen {
                cert_manager: tenir_cluster::for_models::There::Nothing,
                kserve: tenir_cluster::for_models::There::Nothing,
                keda: tenir_cluster::for_models::There::Nothing,
                router_kinds: Vec::new(),
                default_storage_class: None,
                no_application: Vec::new(),
                unpinned: Vec::new(),
                namespaces: Vec::new(),
                served,
                scaled: Served::default(),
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
