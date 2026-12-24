// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The open declarations of models, on every tick of the keeper.
//!
//! Each gets one answer: Tenir's card, the question for what only its team
//! knows, or why the model cannot be served. The answer is worked out from
//! the file at the pull request's head and the record on main, and nothing is
//! posted when it is the one that is there already. So a restart repeats
//! nothing, and a change of the file, of the charter or of what Hugging Face
//! says brings the next answer by itself.
//!
//! Hugging Face that does not answer changes nothing: what was read last
//! holds until it is read again.
//!
//! Reading a checkpoint runs beside the tick, which waits for it only a
//! moment: a slow answer holds up nothing else that the keeper does.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tenir_api::card::{model_needs, needs, over_main};
use tenir_charter::models::{NOT_READY, refusals};
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::drafted::{self, Answers, Draft, File, Newest};
use tenir_githost::{COMMENT_CHARS_MAX, ChangeStatus, Comment, GitHost, Revision};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::model::PlacedModel;
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{Completeness, ModelWorkload};
use tenir_record::{RecordError, RecordPath, Snapshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::blanks::blanks;
use super::card::{
    Cannot, Card, Longest, Unsaid, WAITS, asks, asks_for_it, is_question, is_refusal, reads_now,
    without_what_it_rests_on,
};
use super::complete::complete;
use super::reads::{CannotRead, Cure, Found, Reads, Wanted};
use super::size::{Choice, choose};
use crate::execute::Checker;
use crate::{
    DRAFT_AGAIN_AT_MOST, Error, HOLD_COMMENTS_MAX, Keeper, RecordSource, declare, draft, with_main,
};

/// How long one tick waits for the checkpoints it reads, all together.
pub(super) const WAIT: Duration = Duration::from_secs(5);
/// How long what was read of a model is used, before it is read again.
pub(super) const FRESH_FOR: Duration = Duration::from_secs(3600);

/// Ends the last comment on one head, before its mark.
const LAST: &str =
    "Tenir says no more until the file changes or its card is ready: see `tenir status`.";

/// Whether the gate takes models. It says so itself, of a record that holds
/// one: what it refuses, no command declares and the keeper does not answer.
pub fn served() -> bool {
    static SERVED: LazyLock<bool> = LazyLock::new(|| {
        let file = "kind: Workload\nversion: v1alpha1\ntype: model\nteam: a\nmodel: { source: \"hf://a/b\" }\n";
        let files = [("workloads/a/b/workload.yaml".to_owned(), file.into())];
        let (record, _) = Snapshot::from_files(files.into());
        !record.workloads.is_empty() && refusals(&record).is_empty()
    });
    *SERVED
}

/// The keeper's part for the models that teams declare.
#[derive(Default)]
pub struct Declared {
    /// The tests run as it will be once the gate takes models.
    #[cfg(test)]
    pub(super) as_if_served: bool,
    /// What reads a checkpoint, when the keeper runs in a cluster.
    pub reads: Option<Arc<dyn Reads>>,
    /// The record at the head of each open pull request that holds a workload,
    /// which nothing changes.
    heads: Mutex<BTreeMap<String, Arc<Record>>>,
    memory: Mutex<BTreeMap<u64, Memory>>,
}

type Read = Result<Found, CannotRead>;
/// A record, and what of it does not read.
type Record = (Snapshot, Vec<RecordError>);

/// What the keeper knows of one open declaration.
#[derive(Default)]
pub(super) struct Memory {
    /// What its status says beside its card, and the head that it is said of.
    said: Option<(Revision, Option<String>)>,
    /// How many comments it got on this head since its last card, but for
    /// that card and the question.
    comments: Option<(Revision, u32)>,
    /// How many times it was answered again on this head since somebody edited
    /// the answer.
    edited: Option<(Revision, u32)>,
    wanted: Option<Wanted>,
    reading: Option<JoinHandle<Read>>,
    /// The last answer of a read. One that got none leaves it as it is.
    read: Option<Read>,
    /// The head that the last read was for, and when it began.
    began: Option<(Revision, Instant)>,
    /// When it is read again.
    again: Option<Instant>,
    /// How many times in a row it was not read.
    tries: u32,
}

impl Memory {
    /// Whether it is time to read. A new head after a refusal is read at
    /// once, since the refusal may have asked for what changed, but no
    /// sooner than `at_least` after the read before.
    fn is_due(&self, head: &Revision, at_least: Duration) -> bool {
        let now = Instant::now();
        let refused = matches!(&self.read, Some(Err(why)) if why.cure() != Cure::Time);
        self.again.is_none_or(|again| now >= again)
            || refused
                && self
                    .began
                    .as_ref()
                    .is_none_or(|(on, at)| on != head && now >= *at + at_least)
    }

    /// Keeps what a read gave, `None` when it broke off, and says when the
    /// next one is.
    fn take(&mut self, read: Option<Read>, again_after: Duration) {
        let cure = match &read {
            Some(Ok(_)) => None,
            Some(Err(why)) => Some(why.cure()),
            None => Some(Cure::Time),
        };
        let wait = match cure {
            None | Some(Cure::TheFile | Cure::AnotherName) => {
                self.tries = 0;
                FRESH_FOR
            }
            Some(Cure::Elsewhere | Cure::Either | Cure::Time) => {
                self.tries = self.tries.saturating_add(1);
                again_after
                    .saturating_mul(1 << (self.tries - 1).min(10))
                    .min(DRAFT_AGAIN_AT_MOST)
            }
        };
        self.again = Some(Instant::now() + wait);
        let answered = matches!(&self.read, Some(Ok(_)))
            || matches!(&self.read, Some(Err(why)) if why.cure() != Cure::Time);
        if cure != Some(Cure::Time) || !answered {
            self.read = read.or(self.read.take());
        }
    }
}

impl Declared {
    /// Forgets the record at each head that no pull request of `open` is at.
    pub(crate) fn keep_heads(&self, open: &[ChangeStatus]) {
        let mut heads = self.heads.lock().unwrap_or_else(PoisonError::into_inner);
        heads.retain(|head, _| open.iter().any(|status| status.head.0 == *head));
    }

    pub(super) fn memory(&self) -> MutexGuard<'_, BTreeMap<u64, Memory>> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn serves(&self) -> bool {
        #[cfg(test)]
        if self.as_if_served {
            return true;
        }
        served()
    }

    /// How many comments the pull request `number` got on `head`.
    fn commented(&self, number: u64, head: &Revision) -> u32 {
        self.memory()
            .get(&number)
            .and_then(|m| m.comments.as_ref())
            .filter(|(on, _)| on == head)
            .map_or(0, |(_, n)| *n)
    }

    fn comments(&self, status: &ChangeStatus, now: u32) {
        self.memory()
            .entry(status.change.number)
            .or_default()
            .comments = Some((status.head.clone(), now));
    }

    /// How many times `status` was answered on its head in place of an answer
    /// that somebody edited.
    fn answered_again(&self, status: &ChangeStatus) -> u32 {
        self.memory()
            .get(&status.change.number)
            .and_then(|m| m.edited.as_ref())
            .filter(|(on, _)| *on == status.head)
            .map_or(0, |(_, n)| *n)
    }

    fn answers_again(&self, status: &ChangeStatus, now: u32) {
        self.memory()
            .entry(status.change.number)
            .or_default()
            .edited = Some((status.head.clone(), now));
    }

    /// What the status says of the pull request `number` at `head`, once
    /// Tenir has answered for that head: nothing where its card is of it.
    pub fn said(&self, number: u64, head: &Revision) -> Option<Option<String>> {
        let memory = self.memory();
        let (at, said) = memory.get(&number)?.said.as_ref()?;
        (at == head).then(|| said.clone())
    }

    fn say(&self, status: &ChangeStatus, said: Option<String>) {
        self.memory().entry(status.change.number).or_default().said =
            Some((status.head.clone(), said));
    }

    /// The checkpoint that the pull request of `status` wants. `None` while it
    /// is being read. It waits at most `left` for it, and takes what it
    /// waited from it.
    async fn checkpoint(
        &self,
        reads: &Arc<dyn Reads>,
        status: &ChangeStatus,
        wanted: Wanted,
        again_after: Duration,
        left: &mut Duration,
    ) -> Option<Read> {
        let number = status.change.number;
        let mut memory = self.memory().remove(&number).unwrap_or_default();
        if memory.wanted.as_ref() != Some(&wanted) {
            if let Some(reading) = memory.reading.take() {
                reading.abort();
            }
            memory = Memory {
                said: memory.said,
                comments: memory.comments,
                edited: memory.edited,
                wanted: Some(wanted.clone()),
                ..Memory::default()
            };
        }
        if memory.reading.is_none() && memory.is_due(&status.head, again_after) {
            if memory
                .began
                .as_ref()
                .is_some_and(|(on, _)| *on != status.head)
            {
                memory.tries = 0;
            }
            memory.began = Some((status.head.clone(), Instant::now()));
            let reads = reads.clone();
            memory.reading = Some(tokio::spawn(async move { reads.read(&wanted).await }));
        }
        if let Some(reading) = &mut memory.reading {
            let since = Instant::now();
            let ended = tokio::time::timeout(*left, reading).await;
            *left = left.saturating_sub(since.elapsed());
            if let Ok(ended) = ended {
                memory.reading = None;
                // A reading that broke off is one more try.
                memory.take(ended.ok(), again_after);
            }
        }
        let read = memory.read.clone();
        self.memory().insert(number, memory);
        read
    }
}

/// How a comment counts among the few that Tenir writes on one head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Counts {
    /// What stops a model.
    Yes,
    /// The question, and that it is still open: they come once.
    No,
    /// The card, which is always posted, and what ends it too.
    Anew,
}

/// What Tenir has to say of a declaration.
enum Answer {
    /// Its files are being read.
    Reading,
    /// With what a refusal would rest on now, where that is read.
    Cannot(Cannot, String),
    Asks {
        unsaid: Unsaid,
        model: String,
        choice: Choice,
    },
    Card(String),
}

impl Answer {
    /// What stops a model, whatever Hugging Face says of it.
    fn cannot(cannot: Cannot) -> Self {
        Self::Cannot(cannot, String::new())
    }

    /// What stops a model by what was read of it: it rests on `on`.
    fn cannot_by(on: &str, cannot: Cannot) -> Self {
        Self::Cannot(cannot.resting_on(on), on.to_owned())
    }
}

/// A model that a pull request declares.
struct Subject<'a> {
    workload: &'a WorkloadRef,
    /// Its file, as it is at the head.
    text: String,
    /// Its folder, when the file reads.
    dir: Option<&'a WorkloadDir>,
    /// Whether it is known to be one: a file that names no type may be of any.
    is_model: bool,
}

/// The workload of a pull request that its head holds, the first by its path:
/// one that the pull request takes out, or gives another name, is there no
/// longer.
pub(crate) fn first_held(status: &ChangeStatus, head: &Snapshot) -> Option<WorkloadRef> {
    let held = status.paths.iter().filter(|p| head.files.contains_key(*p));
    held.filter_map(|p| workload_in(p)).next()
}

/// The workload whose file `path` is.
fn workload_in(path: &str) -> Option<WorkloadRef> {
    match RecordPath::parse(path) {
        Ok(RecordPath::Workload { team, name }) => Some(WorkloadRef { team, name }),
        _ => None,
    }
}

/// The workload of a folder.
fn workload_of(folder: &str) -> Option<WorkloadRef> {
    workload_in(&format!("{folder}/workload.yaml"))
}

/// What a refusal rests on that was made of what Hugging Face said, in a few
/// letters: the source, how it is read, and all that the choice of the GPUs
/// is made by. `closed` says that the charter can name no place for files now.
fn rests_on(wanted: &Wanted, model: &ModelWorkload, charter: &Charter, closed: bool) -> String {
    in_a_few_letters(&format!(
        "{wanted:?} {:?} {:?} {:?} {:?}{}",
        model.gpus,
        Longest::of(&model.traffic),
        charter.gpus,
        charter.checkpoints,
        if closed { " closed" } else { "" },
    ))
}

/// What the question rests on, but for what it asks for: the model that it
/// names, and all that its GPUs are chosen by.
fn asked_by(model: &ModelWorkload, charter: &Charter) -> String {
    in_a_few_letters(&format!(
        "{:?} {:?} {:?} {:?}",
        model.source, model.gpus, charter.gpus, charter.checkpoints,
    ))
}

fn in_a_few_letters(on: &str) -> String {
    let sum = Sha256::digest(on.as_bytes());
    sum.iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_accepted(dir: &WorkloadDir) -> bool {
    dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// What stops a pull request that changes other workloads beside a model.
fn together(touched: &drafted::Touched, answers: Answers<'_>) -> Option<Cannot> {
    drafted::together_words("This pull request", touched, answers)
        .map(|words| Cannot::together(&words))
}

/// Whether a comment is `body`, as the Git host gives it back, whether or
/// not it was the last one on its head.
fn same(comment: &str, body: &str) -> bool {
    let comment = comment.replace("\r\n", "\n");
    let comment = comment.replacen(&format!("{LAST}\n\n"), "", 1);
    without_what_it_rests_on(comment.trim()) == without_what_it_rests_on(body.trim())
}

/// `body` as the last comment on its head.
fn as_last(body: &str) -> String {
    match body.rfind("<!-- ") {
        Some(mark) => format!("{}{LAST}\n\n{}", &body[..mark], &body[mark..]),
        None => body.to_owned(),
    }
}

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// The same keeper, reading the checkpoints of declared models.
    #[must_use]
    pub fn with_checkpoints(mut self, reads: Arc<dyn Reads>) -> Self {
        self.declared.reads = Some(reads);
        self
    }
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// The record at the head of an open pull request, read once.
    pub(crate) async fn at_head(&self, head: &Revision) -> Result<Arc<Record>, Error> {
        let heads = || {
            let heads = &self.declared.heads;
            heads.lock().unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(record) = heads().get(&head.0) {
            return Ok(record.clone());
        }
        let record = Arc::new(self.source.record(head).await?);
        heads().insert(head.0.clone(), record.clone());
        Ok(record)
    }

    /// The pull requests of `open` that hold no model beside other
    /// workloads: each of those waits until it is one of its own.
    pub(crate) async fn each_by_itself(
        &self,
        open: Vec<ChangeStatus>,
        main: &Snapshot,
        charter: &Charter,
    ) -> Result<Vec<ChangeStatus>, Error> {
        let bot = charter.bot.to_string();
        let mut kept = Vec::with_capacity(open.len());
        for status in open {
            let folders = status.folders();
            if self.declared.serves() && folders.len() > 1 {
                let record = self.at_head(&status.head).await?;
                let comments = self.host.comments(&status.change).await?;
                let touched = drafted::touched(folders, &record.0.files, &main.files);
                let answers = Answers {
                    comments: &comments,
                    bot: &bot,
                };
                if together(&touched, answers).is_some() {
                    continue;
                }
            }
            kept.push(status);
        }
        Ok(kept)
    }

    /// The workloads of an open pull request that the status shows, and what
    /// it says of them where that is not that Tenir drafts them or has:
    /// `None` too where the newest answer is a card of the files as they are.
    pub(crate) async fn said_of(
        &self,
        status: &ChangeStatus,
        main: &Snapshot,
        charter: Option<&Charter>,
        comments: &[Comment],
    ) -> (Vec<WorkloadRef>, Option<String>) {
        let number = status.change.number;
        let first = || status.paths.iter().find_map(|p| workload_in(p));
        let Ok(record) = self.at_head(&status.head).await else {
            return (first().into_iter().collect(), None);
        };
        let (head, errors) = &*record;
        let first: Vec<_> = first_held(status, head)
            .or_else(first)
            .into_iter()
            .collect();
        let touched = drafted::touched(status.folders(), &head.files, &main.files);
        let bot = charter.map(|charter| charter.bot.to_string());
        let answers = Answers {
            comments,
            bot: bot.as_deref().unwrap_or_default(),
        };
        // Tenir answers none of its own.
        let own = charter.is_some_and(|charter| charter.bot.matches(&status.author));
        let serves = self.declared.serves() && !own;
        if serves && let Some(cannot) = together(&touched, answers) {
            let all = touched.keys().filter_map(|folder| workload_of(folder));
            return (all.collect(), Some(cannot.status(number)));
        }
        let Some(workload) = first.first() else {
            return (first, None);
        };
        if let Some(said) = self.declared.said(number, &status.head) {
            return (first, said);
        }
        let folder = format!("workloads/{workload}");
        let model = !own && drafted::models(&touched, answers).contains(&folder.as_str());
        let refusal = |charter| declare::refusal(charter, workload, &status.author);
        if model
            && serves
            && let Some(reason) = charter.and_then(refusal)
        {
            return (first, Some(reason));
        }
        let file = touched.get(&folder).and_then(File::now);
        if let Some(why) = drafted::why_unread(errors, &folder) {
            let blanks = blanks(&String::from_utf8_lossy(file.unwrap_or_default()));
            let cannot = Cannot::blank(workload, &blanks)
                .filter(|_| model && serves)
                .unwrap_or_else(|| Cannot::unread(&why, model));
            let said = cannot.status(number);
            return (first, Some(said));
        }
        let said = if !model {
            None
        } else if !serves {
            Some(NOT_READY.to_owned())
        } else {
            let card = answers.newest(&folder, file).said().and_then(Draft::read);
            let of_it = match &card {
                Some(card) => self.unchanged_since(card, head, workload).await,
                None => Ok(false),
            };
            let reading = || format!("Tenir is reading the model's files in #{number}");
            (!of_it.unwrap_or(false)).then(reading)
        };
        (first, said)
    }

    /// Answers each open declaration of a model. What goes wrong with one
    /// is in the log, and holds up no other.
    pub(crate) async fn draft_models(
        &self,
        main: &Snapshot,
        main_at: &Revision,
        charter: &Charter,
    ) -> Result<(), Error> {
        let Some(reads) = self
            .declared
            .reads
            .as_ref()
            .filter(|_| self.declared.serves())
        else {
            return Ok(());
        };
        let open = self.open_now().await?;
        let numbers: BTreeSet<u64> = open.iter().map(|s| s.change.number).collect();
        self.declared
            .memory()
            .retain(|number, _| numbers.contains(number));
        let mut left = WAIT;
        for status in &open {
            let done = self
                .answer_model(status, main, main_at, charter, reads, &mut left)
                .await;
            if let Err(e) = done {
                self.say_once(format!(
                    "#{}: Tenir could not answer the declared model: {e}",
                    status.change.number
                ));
            }
        }
        Ok(())
    }

    async fn answer_model(
        &self,
        status: &ChangeStatus,
        main: &Snapshot,
        main_at: &Revision,
        charter: &Charter,
        reads: &Arc<dyn Reads>,
        left: &mut Duration,
    ) -> Result<(), Error> {
        if charter.bot.matches(&status.author) {
            return Ok(());
        }
        let folders = status.folders();
        if folders.is_empty() {
            return Ok(());
        }
        let record = self.at_head(&status.head).await?;
        let (head, errors) = &*record;
        let comments = self.host.comments(&status.change).await?;
        let bot = charter.bot.to_string();
        let answers = Answers {
            comments: &comments,
            bot: &bot,
        };
        let touched = drafted::touched(folders, &head.files, &main.files);
        if let Some(cannot) = together(&touched, answers) {
            let number = status.change.number;
            self.declared.say(status, Some(cannot.status(number)));
            let newest = answers.newest_of_any();
            return self
                .post(status, newest, cannot.comment(), Counts::Yes)
                .await;
        }
        // A file that names no type is answered too: nobody else does.
        let model = drafted::models(&touched, answers).first().copied();
        let untyped = || {
            let mut heads = touched.iter().filter_map(|(folder, file)| {
                let file = file.head.as_deref()?;
                drafted::type_of(file).is_none().then_some(folder.as_str())
            });
            heads.next()
        };
        let folder = model.or_else(untyped);
        let workload = folder.and_then(workload_of);
        let subject = workload.as_ref().and_then(|workload| {
            let path = format!("workloads/{workload}/workload.yaml");
            let text = head
                .files
                .get(&path)
                .filter(|_| status.paths.contains(&path))?;
            Some(Subject {
                workload,
                text: String::from_utf8_lossy(text).into_owned(),
                dir: head.workloads.get(workload),
                is_model: model.is_some(),
            })
        });
        let Some(subject) = subject else {
            self.declared.memory().remove(&status.change.number);
            return Ok(());
        };
        let newest = answers.newest(folder.unwrap_or_default(), Some(subject.text.as_bytes()));
        let last = newest.said();
        let workload = subject.workload;
        let refused = declare::marked(&comments, charter, declare::REFUSED);
        if let Some(reason) = declare::refusal(charter, workload, &status.author) {
            // Said again when somebody edited it, and no more often than
            // anything else that Tenir says again.
            let again = self.declared.answered_again(status);
            if !refused && again <= HOLD_COMMENTS_MAX {
                let body = format!("{reason}\n\n{}", declare::REFUSED);
                self.host.comment(&status.change, &body).await?;
                self.declared.answers_again(status, again + 1);
            }
            self.declared.say(status, Some(reason));
            return Ok(());
        }
        let names_its_type = drafted::type_of(subject.text.as_bytes()).is_some();
        let accepted = names_its_type && main.workloads.get(workload).is_some_and(is_accepted);
        if let Some(card) = last.filter(|_| !accepted)
            && let Some(drafted) = Draft::read(card)
            && self.unchanged_since(&drafted, head, workload).await?
            && self.card_moved(status, card, main, main_at).await.is_none()
        {
            self.declared.say(status, None);
            return Ok(());
        }

        let blanks = blanks(&subject.text);
        let answer = if accepted {
            Answer::cannot(Cannot::accepted(workload))
        } else if let Some(blank) = Cannot::blank(workload, &blanks).filter(|_| subject.is_model) {
            Answer::cannot(blank)
        } else if let (Some(dir), None) = (subject.dir, errors.first()) {
            self.answer_for(status, &subject, dir, head, main, charter, reads, left)
                .await?
        } else {
            let folder = format!("workloads/{workload}");
            let why = drafted::why_unread(errors, &folder).unwrap_or_default();
            Answer::cannot(Cannot::unread(&why, subject.is_model))
        };
        let number = status.change.number;
        let unsaid = subject
            .dir
            .and_then(|dir| Unsaid::of(dir.workload.model.as_ref()?));
        // The question that is still open, when Tenir asks one: the newest one,
        // while it is of this model.
        let asked_by = subject
            .dir
            .and_then(|dir| Some(asked_by(dir.workload.model.as_ref()?, charter)))
            .unwrap_or_default();
        let question = comments
            .iter()
            .rev()
            .filter(|c| charter.bot.matches(&c.author))
            .find(|c| c.body.contains(draft::DRAFTED) || asks_for_it(&c.body));
        let is_asked = |unsaid: Unsaid| {
            question.is_some_and(|c| unsaid.asked_in(&c.body, workload, &asked_by))
        };
        let asked = unsaid.filter(|u| last.is_some_and(is_question) && is_asked(*u));
        let (said, body, counts) = match answer {
            Answer::Reading => (
                Some(format!("Tenir is reading the model's files in #{number}")),
                None,
                Counts::No,
            ),
            // What Tenir said last stands while Hugging Face does not answer,
            // as long as it is about what is there now.
            Answer::Cannot(cannot, on)
                if cannot.passes()
                    && (asked.is_some() || last.is_some_and(|last| is_refusal(last, &on))) =>
            {
                let said = asked.map_or_else(|| Cannot::stands(number), |u| u.status(number));
                (Some(said), None, Counts::No)
            }
            Answer::Cannot(cannot, _) => {
                let status = cannot.status(number);
                (Some(status), Some(cannot.comment()), Counts::Yes)
            }
            Answer::Asks {
                unsaid,
                model,
                choice,
            } => {
                let asked = is_asked(unsaid);
                let body = match last {
                    Some(body) if asked && is_question(body) => None,
                    Some(body) if asked && !body.contains(WAITS) => {
                        Some(reads_now(workload, unsaid, &model, &choice, charter))
                    }
                    _ => Some(asks(workload, &asked_by, unsaid, &model, &choice, charter)),
                };
                (Some(unsaid.status(number)), body, Counts::No)
            }
            Answer::Card(body) => {
                let body = with_main(&body, main_at);
                if body.chars().count() > COMMENT_CHARS_MAX {
                    let cannot = Cannot::too_long(&body, &subject.text);
                    let status = cannot.status(number);
                    (Some(status), Some(cannot.comment()), Counts::Yes)
                } else {
                    (None, Some(body), Counts::Anew)
                }
            }
        };
        self.declared.say(status, said);
        match body {
            Some(body) => self.post(status, newest, body, counts).await,
            None => Ok(()),
        }
    }

    /// Posts `body` on a pull request, unless it is what Tenir said there
    /// last, or Tenir has said enough on this head. Where somebody edited what
    /// it said last, it says it again, but not without end.
    async fn post(
        &self,
        status: &ChangeStatus,
        newest: Newest<'_>,
        mut body: String,
        counts: Counts,
    ) -> Result<(), Error> {
        if newest.said().is_some_and(|last| same(last, &body)) {
            return Ok(());
        }
        let number = status.change.number;
        let edited = newest == Newest::Edited;
        let again = self.declared.answered_again(status);
        if edited && again >= HOLD_COMMENTS_MAX {
            self.say_once(format!(
                "#{number}: what Tenir said was edited again and again, and it says it no more on this head"
            ));
            return Ok(());
        }
        let commented = self.declared.commented(number, &status.head);
        if counts == Counts::Yes {
            if commented >= HOLD_COMMENTS_MAX && !edited {
                self.say_once(format!(
                    "#{number} still waits, and Tenir says nothing more on this head"
                ));
                return Ok(());
            }
            if commented + 1 >= HOLD_COMMENTS_MAX {
                body = as_last(&body);
            }
        }
        self.host.comment(&status.change, &body).await?;
        if edited {
            self.declared.answers_again(status, again + 1);
        }
        match counts {
            Counts::Yes => self.declared.comments(status, commented + 1),
            Counts::Anew => self.declared.comments(status, 0),
            Counts::No => {}
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn answer_for(
        &self,
        status: &ChangeStatus,
        subject: &Subject<'_>,
        dir: &WorkloadDir,
        head: &Snapshot,
        main: &Snapshot,
        charter: &Charter,
        reads: &Arc<dyn Reads>,
        left: &mut Duration,
    ) -> Result<Answer, Error> {
        let workload = subject.workload;
        let Some(model) = &dir.workload.model else {
            return Err(Error::Change(format!("{workload} is not a model")));
        };
        let kind = WorkloadType::Model;
        if !charter.allows(kind, kind.sandbox()) {
            return Ok(Answer::cannot(Cannot::not_allowed(charter)));
        }
        if !tenir_api::actions::is_readable(&model.source) {
            return Ok(Answer::cannot(Cannot::elsewhere()));
        }
        let source = model.source.as_str().trim_start_matches("hf://");
        let checkpoints = charter.checkpoints.as_ref();
        let wanted = Wanted {
            model: source.split(':').next().unwrap_or(source).to_owned(),
            revision: model.source.revision().unwrap_or("main").to_owned(),
            secret: checkpoints
                .and_then(|c| c.read_secret.as_ref())
                .map(ToString::to_string),
        };
        let number = status.change.number;
        // The gate lets no class come under models whose copies downloaded
        // their own files.
        let keeps = charter.checkpoint_class().is_some();
        let placed = main.platforms.get(&self.cluster).map(|p| &p.models);
        let others = placed.is_some_and(|m| m.iter().any(PlacedModel::has_files_to_keep));
        let on = rests_on(
            &wanted,
            model,
            charter,
            !keeps && wanted.secret.is_some() && others,
        );
        let read = self
            .declared
            .checkpoint(reads, status, wanted, self.draft_again_after, left)
            .await;
        let found = match read {
            None => return Ok(Answer::Reading),
            Some(Err(why)) => {
                if let Some(detail) = why.detail() {
                    self.say_once(format!("#{number}, {workload}: {detail}"));
                }
                return Ok(Answer::cannot_by(&on, Cannot::read(&why)));
            }
            Some(Ok(found)) => found,
        };
        if found.signed_in && !keeps {
            return Ok(Answer::cannot_by(
                &on,
                Cannot::nowhere_to_keep(&found, charter, others),
            ));
        }

        let longest = Longest::of(&model.traffic);
        let others: Vec<_> = main
            .workloads
            .iter()
            .filter(|(w, dir)| w.team == workload.team && *w != workload && is_accepted(dir))
            .filter_map(|(_, dir)| dir.workload.model.as_ref())
            .collect();
        // Before the team says what its calls are, the shortest one tells
        // whether the weights fit at all.
        let shortest = super::Traffic {
            prompt_tokens: 1,
            answer_tokens: 1,
        };
        let name = &found.checkpoint.model;
        let choice = match choose(
            &found.checkpoint,
            charter,
            &workload.team,
            &others,
            &model.gpus,
            longest.as_ref().map_or(shortest, |l| l.traffic),
        ) {
            Ok(choice) => choice,
            Err(why) => {
                let team = &workload.team;
                let cannot = Cannot::choice(&why, name, charter, team, longest.as_ref());
                return Ok(Answer::cannot_by(&on, cannot));
            }
        };
        let (longest, unsaid) = (longest.as_ref(), Unsaid::of(model));
        let (Some(longest), None) = (longest, unsaid) else {
            return Ok(Answer::Asks {
                unsaid: unsaid.unwrap_or(Unsaid {
                    callers: false,
                    traffic: true,
                }),
                model: name.clone(),
                choice,
            });
        };

        let folder = format!("workloads/{}/{}", workload.team, workload.name);
        let path = format!("{folder}/workload.yaml");
        let completed = complete(
            workload,
            &dir.workload,
            &subject.text,
            dir.scenarios.len(),
            &found.checkpoint.commit,
            &choice,
        )
        .map_err(Error::Change)?;
        let drafted = Draft {
            on: status.head.clone(),
            files: [(path, completed.text.clone().into_bytes())].into(),
        };
        let (with_draft, _) = over_main(main, &head.files, &folder, &drafted.files);
        let needs = needs(main, &with_draft, &status.author, &self.packs);
        let card = Card {
            workload,
            completed: &completed,
            found: &found,
            choice: &choice,
            longest,
            charter,
            platform: main.platforms.get(&self.cluster),
            scenarios: dir.scenarios.len(),
            needs: &model_needs(&needs),
        };
        card.comment(&drafted)
            .map(Answer::Card)
            .ok_or_else(|| Error::Change("a comment cannot hold the drafted file".into()))
    }
}
