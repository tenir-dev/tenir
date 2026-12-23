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

use tenir_api::card::{model_needs, needs, over_main};
use tenir_charter::models::{NOT_READY, refusals};
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::drafted::Draft;
use tenir_githost::{COMMENT_CHARS_MAX, ChangeStatus, Comment, GitHost, Revision};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Completeness;
use tenir_record::{RecordPath, Snapshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::blanks::{blanks, is_model};
use super::card::{
    CANNOT, Cannot, Card, Longest, MARK, Unsaid, WAITS, asks, is_question, reads_now,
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
const LAST: &str = "This is Tenir's last word here on the file as it is: it goes on looking, and `tenir status` has the latest. It answers again once the file changes or its card is ready.";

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
    memory: Mutex<BTreeMap<u64, Memory>>,
}

type Read = Result<Found, CannotRead>;

/// What the keeper knows of one open declaration.
#[derive(Default)]
pub(super) struct Memory {
    /// What its status says, and the head that it is said of.
    said: Option<(Revision, String)>,
    /// How many comments it got on this head since its last card, but for
    /// that card and the question.
    comments: Option<(Revision, u32)>,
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

    /// What the status says of the pull request `number` at `head`, when it
    /// declares a model that has no card.
    pub fn said(&self, number: u64, head: &Revision) -> Option<String> {
        let memory = self.memory();
        let (at, said) = memory.get(&number)?.said.as_ref()?;
        (at == head).then(|| said.clone())
    }

    fn say(&self, status: &ChangeStatus, said: Option<String>) {
        self.memory().entry(status.change.number).or_default().said =
            said.map(|said| (status.head.clone(), said));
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

/// Whether a comment of Tenir's stands while the model cannot be read: a
/// question that is still open, or why it cannot be served.
fn stands(comment: &str, unsaid: Option<Unsaid>) -> bool {
    if is_question(comment) {
        unsaid.is_some()
    } else {
        comment.contains(CANNOT)
    }
}

/// What Tenir has to say of a declaration.
enum Answer {
    /// Its files are being read.
    Reading,
    Cannot(Cannot),
    Asks {
        unsaid: Unsaid,
        model: String,
        choice: Choice,
    },
    Card(String),
    /// The file does not read, and the gate says why on the pull request.
    Unread(String),
}

/// A model that a pull request declares.
struct Subject<'a> {
    workload: &'a WorkloadRef,
    /// Its file, as it is at the head.
    text: String,
    /// Its folder, when the file reads.
    dir: Option<&'a WorkloadDir>,
}

/// The first of `workloads` that is a model at `head`.
fn subject<'a>(workloads: &'a [WorkloadRef], head: &'a Snapshot) -> Option<Subject<'a>> {
    workloads.iter().find_map(|workload| {
        let bytes = head
            .files
            .get(&format!("workloads/{workload}/workload.yaml"))?;
        let text = String::from_utf8_lossy(bytes).into_owned();
        let dir = head.workloads.get(workload);
        let model = match dir {
            Some(dir) => dir.workload.model.is_some(),
            None => is_model(&text),
        };
        model.then_some(Subject {
            workload,
            text,
            dir,
        })
    })
}

/// The workloads whose files a pull request changes.
fn declares(status: &ChangeStatus) -> Vec<WorkloadRef> {
    status
        .paths
        .iter()
        .filter_map(|p| match RecordPath::parse(p) {
            Ok(RecordPath::Workload { team, name }) => Some(WorkloadRef { team, name }),
            _ => None,
        })
        .collect()
}

fn is_accepted(dir: &WorkloadDir) -> bool {
    dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// The last of `comments` that Tenir wrote of the model.
fn last<'a>(comments: &'a [Comment], charter: &Charter) -> Option<&'a str> {
    comments
        .iter()
        .rev()
        .find(|c| {
            charter.bot.matches(&c.author)
                && (c.body.contains(draft::DRAFTED) || c.body.contains(MARK))
        })
        .map(|c| c.body.as_str())
}

/// Whether a comment is `body`, as the Git host gives it back, whether or
/// not it was the last one on its head.
fn same(comment: &str, body: &str) -> bool {
    let comment = comment.replace("\r\n", "\n");
    comment.replacen(&format!("{LAST}\n\n"), "", 1).trim() == body.trim()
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
    /// What the status says of an open pull request that declares a model
    /// and has no card, `None` for one that declares none.
    pub(crate) async fn said_of_model(&self, status: &ChangeStatus) -> Option<String> {
        let number = status.change.number;
        if let Some(said) = self.declared.said(number, &status.head) {
            return Some(said);
        }
        let workloads = declares(status);
        let (head, _) = self.source.record(&status.head).await.ok()?;
        subject(&workloads, &head)?;
        Some(if self.declared.serves() {
            format!("Tenir is reading the model's files in #{number}")
        } else {
            NOT_READY.to_owned()
        })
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
        let workloads = declares(status);
        if workloads.is_empty() {
            return Ok(());
        }
        let (head, errors) = self.source.record(&status.head).await?;
        let Some(subject) = subject(&workloads, &head) else {
            self.declared.say(status, None);
            return Ok(());
        };
        let workload = subject.workload;
        let comments = self.host.comments(&status.change).await?;
        let refused = declare::marked(&comments, charter, declare::REFUSED);
        if let Some(reason) = declare::refusal(charter, workload, &status.author) {
            if !refused {
                let body = format!("{reason}\n\n{}", declare::REFUSED);
                self.host.comment(&status.change, &body).await?;
            }
            self.declared.say(status, Some(reason));
            return Ok(());
        }
        let last = last(&comments, charter);
        let accepted = main.workloads.get(workload).is_some_and(is_accepted);
        if let Some(card) = last.filter(|_| !accepted)
            && let Some(drafted) = Draft::read(card)
            && self.unchanged_since(&drafted, &head, workload).await?
            && self.card_moved(status, card, main, main_at).await.is_none()
        {
            self.declared.say(status, None);
            return Ok(());
        }

        let blanks = blanks(&subject.text);
        let answer = if accepted {
            Answer::Cannot(Cannot::accepted(workload))
        } else if let Some(blank) = Cannot::blank(workload, &blanks) {
            Answer::Cannot(blank)
        } else if let (Some(dir), None) = (subject.dir, errors.first()) {
            self.answer_for(status, &subject, dir, &head, main, charter, reads, left)
                .await?
        } else {
            Answer::Unread(errors.first().map(ToString::to_string).unwrap_or_default())
        };
        let number = status.change.number;
        let unsaid = subject
            .dir
            .and_then(|dir| Unsaid::of(dir.workload.model.as_ref()?));
        // What stops a model counts on its head, and its card and the
        // question do not: they come once each.
        let mut counts = true;
        let (said, body) = match answer {
            Answer::Reading => (
                Some(format!("Tenir is reading the model's files in #{number}")),
                None,
            ),
            Answer::Unread(why) => (
                Some(format!(
                    "Tenir waits in #{number} for a file that it can read: {why}"
                )),
                None,
            ),
            // What Tenir said last stands while Hugging Face does not answer.
            Answer::Cannot(cannot)
                if cannot.passes() && last.is_some_and(|l| stands(l, unsaid)) =>
            {
                let asked = unsaid.filter(|_| last.is_some_and(is_question));
                let said = asked.map_or_else(|| cannot.stands(number), |u| u.status(number));
                (Some(said), None)
            }
            Answer::Cannot(cannot) => (Some(cannot.status(number)), Some(cannot.comment())),
            Answer::Asks {
                unsaid,
                model,
                choice,
            } => {
                let card = comments.iter().rposition(|c| {
                    charter.bot.matches(&c.author) && c.body.contains(draft::DRAFTED)
                });
                let asked = comments
                    .iter()
                    .skip(card.map_or(0, |n| n + 1))
                    .any(|c| charter.bot.matches(&c.author) && unsaid.asked_in(&c.body));
                let body = match last {
                    Some(body) if asked && is_question(body) => None,
                    Some(body) if asked && !body.contains(WAITS) => Some(reads_now(&model, unsaid)),
                    _ => {
                        counts = false;
                        Some(asks(workload, unsaid, &model, &choice, charter))
                    }
                };
                (Some(unsaid.status(number)), body)
            }
            Answer::Card(body) => {
                let body = with_main(&body, main_at);
                if body.chars().count() > COMMENT_CHARS_MAX {
                    let cannot = Cannot::too_long(&body, &subject.text);
                    (Some(cannot.status(number)), Some(cannot.comment()))
                } else {
                    counts = false;
                    (None, Some(body))
                }
            }
        };
        let is_card = said.is_none();
        self.declared.say(status, said);
        let Some(mut body) = body.filter(|body| !last.is_some_and(|last| same(last, body))) else {
            return Ok(());
        };
        let commented = self.declared.commented(number, &status.head);
        if counts {
            if commented >= HOLD_COMMENTS_MAX {
                self.say_once(format!(
                    "#{number} still stops {workload}, and says nothing more on this head"
                ));
                return Ok(());
            }
            if commented + 1 == HOLD_COMMENTS_MAX {
                body = as_last(&body);
            }
        }
        self.host.comment(&status.change, &body).await?;
        if is_card {
            self.declared.comments(status, 0);
        } else if counts {
            self.declared.comments(status, commented + 1);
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
            return Ok(Answer::Cannot(Cannot::not_allowed(charter)));
        }
        if !tenir_api::actions::is_readable(&model.source) {
            return Ok(Answer::Cannot(Cannot::elsewhere()));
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
                return Ok(Answer::Cannot(Cannot::read(&why)));
            }
            Some(Ok(found)) => found,
        };
        if found.signed_in && checkpoints.is_none_or(|c| c.storage_class.is_none()) {
            return Ok(Answer::Cannot(Cannot::nowhere_to_keep(&found, charter)));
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
                return Ok(Answer::Cannot(Cannot::choice(
                    &why,
                    name,
                    charter,
                    team,
                    longest.as_ref(),
                )));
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
