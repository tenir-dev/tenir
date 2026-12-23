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
//! Reading a checkpoint runs beside the tick, which waits for it only a
//! moment: a slow answer holds up nothing else that the keeper does.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tenir_api::card::{model_needs, needs, over_main};
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::drafted::Draft;
use tenir_githost::{COMMENT_CHARS_MAX, ChangeStatus, Comment, GitHost, Revision};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Completeness;
use tenir_record::{RecordPath, Snapshot};
use tokio::task::JoinHandle;

use super::card::{CANNOT, Cannot, Card, Longest, MARK, Unsaid, asks, reads_now};
use super::complete::complete;
use super::reads::{CannotRead, Cure, Found, Reads, Wanted};
use super::size::{Choice, choose};
use crate::execute::Checker;
use crate::{DRAFT_AGAIN_AT_MOST, Error, Keeper, RecordSource, declare, draft, with_main};

/// How long one tick waits for the checkpoints it reads, all together.
const WAIT: Duration = Duration::from_secs(5);
/// How long what was read of a model is used, before it is read again.
const FRESH_FOR: Duration = Duration::from_secs(3600);

/// The keeper's part for the models that teams declare.
#[derive(Default)]
pub struct Declared {
    /// Whether Tenir serves models. While it does not, the keeper says
    /// nothing of a declared one: the gate refuses it and says why. Only the
    /// tests set it.
    #[doc(hidden)]
    pub ready: bool,
    /// What reads a checkpoint, when the keeper runs in a cluster.
    pub reads: Option<Arc<dyn Reads>>,
    memory: Mutex<BTreeMap<u64, Memory>>,
}

type Read = Result<Found, CannotRead>;

/// What the keeper knows of one open declaration.
#[derive(Default)]
struct Memory {
    /// What its status says, and the head that it is said of.
    said: Option<(Revision, String)>,
    wanted: Option<Wanted>,
    reading: Option<JoinHandle<Read>>,
    read: Option<Read>,
    /// When it is read again.
    again: Option<Instant>,
    /// How many times in a row it was not read.
    tries: u32,
}

impl Declared {
    fn memory(&self) -> MutexGuard<'_, BTreeMap<u64, Memory>> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// The checkpoint that the pull request `number` wants. `None` while it
    /// is being read. It waits at most `left` for it, and takes what it
    /// waited from it.
    async fn checkpoint(
        &self,
        reads: &Arc<dyn Reads>,
        number: u64,
        wanted: Wanted,
        again_after: Duration,
        left: &mut Duration,
    ) -> Option<Read> {
        let mut memory = self.memory().remove(&number).unwrap_or_default();
        if memory.wanted.as_ref() != Some(&wanted) {
            if let Some(reading) = memory.reading.take() {
                reading.abort();
            }
            memory = Memory {
                said: memory.said,
                wanted: Some(wanted.clone()),
                ..Memory::default()
            };
        }
        let due = memory.again.is_none_or(|again| Instant::now() >= again);
        if memory.reading.is_none() && due {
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
                let read = ended.ok();
                let cure = match &read {
                    Some(Ok(_)) => None,
                    Some(Err(why)) => Some(why.cure()),
                    None => Some(Cure::Time),
                };
                let wait = match cure {
                    None | Some(Cure::TheFile | Cure::AnotherName) => {
                        memory.tries = 0;
                        FRESH_FOR
                    }
                    Some(Cure::Elsewhere | Cure::Time) => {
                        memory.tries = memory.tries.saturating_add(1);
                        again_after
                            .saturating_mul(1 << (memory.tries - 1).min(10))
                            .min(DRAFT_AGAIN_AT_MOST)
                    }
                };
                memory.again = Some(Instant::now() + wait);
                if read.is_some() {
                    memory.read = read;
                }
            }
        }
        let read = memory.read.clone();
        self.memory().insert(number, memory);
        read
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

/// Whether a comment is `body`, as the Git host gives it back.
fn same(comment: &str, body: &str) -> bool {
    comment.replace("\r\n", "\n").trim() == body.trim()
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
    /// Answers each open declaration of a model. What goes wrong with one
    /// is in the log, and holds up no other.
    pub(crate) async fn draft_models(
        &self,
        main: &Snapshot,
        main_at: &Revision,
        charter: &Charter,
    ) -> Result<(), Error> {
        let Some(reads) = self.declared.reads.as_ref().filter(|_| self.declared.ready) else {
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
        let workloads: Vec<WorkloadRef> = status
            .paths
            .iter()
            .filter_map(|p| match RecordPath::parse(p) {
                Ok(RecordPath::Workload { team, name }) => Some(WorkloadRef { team, name }),
                _ => None,
            })
            .collect();
        if workloads.is_empty() {
            return Ok(());
        }
        let (head, errors) = self.source.record(&status.head).await?;
        let declared = workloads.iter().find_map(|w| {
            let dir = head.workloads.get(w)?;
            dir.workload.model.as_ref().map(|_| (w, dir))
        });
        let Some((workload, dir)) = declared.filter(|_| errors.is_empty()) else {
            // The gate says what does not read; Tenir answers once it does.
            self.declared.say(status, None);
            return Ok(());
        };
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
        if let Some(card) = last
            && let Some(drafted) = Draft::read(card)
            && self.unchanged_since(&drafted, &head, workload).await?
            && self.card_moved(status, card, main, main_at).await.is_none()
        {
            self.declared.say(status, None);
            return Ok(());
        }

        let answer = self
            .answer_for(status, workload, dir, &head, main, charter, reads, left)
            .await?;
        let number = status.change.number;
        let (said, body) = match answer {
            Answer::Reading => (
                Some(format!("Tenir is reading the model's files in #{number}")),
                None,
            ),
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
                let body = if !asked {
                    Some(asks(workload, unsaid, &model, &choice))
                } else if last.is_some_and(|body| body.contains(CANNOT)) {
                    Some(reads_now(&model, unsaid))
                } else {
                    None
                };
                (Some(unsaid.status(number)), body)
            }
            Answer::Card(body) => {
                let body = with_main(&body, main_at);
                let long = body.chars().count();
                if long > COMMENT_CHARS_MAX {
                    self.say_once(format!(
                        "#{number}, {workload}: the card would be {long} characters, and the Git host takes at most {COMMENT_CHARS_MAX}. Its longest lines: {}",
                        draft::longest_lines(&body)
                    ));
                    let said = format!("Tenir's card for #{number} is too long to post");
                    (Some(said), None)
                } else {
                    (None, Some(body))
                }
            }
        };
        self.declared.say(status, said);
        if let Some(body) = body
            && !last.is_some_and(|last| same(last, &body))
        {
            self.host.comment(&status.change, &body).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn answer_for(
        &self,
        status: &ChangeStatus,
        workload: &WorkloadRef,
        dir: &WorkloadDir,
        head: &Snapshot,
        main: &Snapshot,
        charter: &Charter,
        reads: &Arc<dyn Reads>,
        left: &mut Duration,
    ) -> Result<Answer, Error> {
        let Some(model) = &dir.workload.model else {
            return Err(Error::Change(format!("{workload} is not a model")));
        };
        let accepted = |dir: &WorkloadDir| {
            dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
        };
        if main.workloads.get(workload).is_some_and(accepted) {
            return Ok(Answer::Cannot(Cannot::accepted(workload)));
        }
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
            .checkpoint(reads, number, wanted, self.draft_again_after, left)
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
            .filter(|(w, dir)| w.team == workload.team && *w != workload && accepted(dir))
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
        let text = head
            .files
            .get(&path)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default();
        let completed = complete(
            workload,
            &dir.workload,
            &text,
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
