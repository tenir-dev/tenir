// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says of a declared model on its pull request: its card, the
//! question for what only the team knows, and why it cannot be served. The
//! first line of `tenir status` says the same in fewer words.
//!
//! Every size is read from the model's files, or says that it is an
//! estimate. What a person has not heard of comes last.

use std::fmt::Write as _;

use tenir_githost::drafted::{MODEL, UNTYPED};
use tenir_packs::needs::{MODEL_DOOR, PROMETHEUS};
use tenir_packs::render::model_door;
use tenir_packs::render::model_proof::load::Unsendable;
use tenir_record::agent::Caller;
use tenir_record::charter::{Authority, AuthorityClass, Charter};
use tenir_record::platform::Platform;
use tenir_record::traffic::{Promise, Traffic};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{ModelWorkload, PassRule};
use tenir_record::{Name, Snapshot};

use super::beside::Meanwhile;
use super::blanks::Blank;
use super::complete::{Completed, Ends, GPUS, Kept};
use super::reads::{CannotRead, Cure, Found};
use super::refusal::{Refusal, grouped, needed};
use super::size::{Choice, NoChoice, Room};
use crate::draft::{shown, unmarked};

/// How each of Tenir's comments on a model's declaration is marked, but for
/// its card.
pub const MARK: &str = MODEL;
/// On what stops a model, whoever can mend it. What it rests on follows,
/// where that was read from Hugging Face.
const CANNOT: &str = "<!-- tenir:model cannot";
/// On what stops it for now, and passes.
pub const WAITS: &str = "<!-- tenir:model waits -->";
/// On what is still blank of the lines to paste.
pub const BLANK: &str = "<!-- tenir:model blank -->";
/// On the answer that what stopped it is gone, while a question is open.
pub const READS: &str = "<!-- tenir:model reads -->";
/// Before what the question asks for, one word each. The folder that it is of
/// and what it rests on follow.
const ASKS: &str = "<!-- tenir:model asks";

/// The end of a comment on what stops a model, which rests on `rests_on`.
fn cannot_mark(rests_on: Option<&str>) -> String {
    rests_on.map_or_else(
        || format!("{CANNOT} -->"),
        |on| format!("{CANNOT} {on} -->"),
    )
}

/// Whether `comment` says what stops a model, by what is there of
/// `rests_on`.
pub fn is_refusal(comment: &str, rests_on: &str) -> bool {
    comment.contains(&cannot_mark(Some(rests_on)))
}

/// `comment` without what its refusal or its question rests on, which nobody
/// reads.
pub fn without_what_it_rests_on(comment: &str) -> String {
    let without = |mark: &str, from: &str| {
        let (before, rest) = comment.rsplit_once(mark)?;
        let (said, after) = rest.split_once(" -->")?;
        let said = &said[..said.rfind(from)?];
        Some(format!("{before}{mark}{said} -->{after}"))
    };
    without(CANNOT, " ")
        .or_else(|| without(ASKS, " on "))
        .unwrap_or_else(|| comment.to_owned())
}

/// Whether a comment is the question itself.
pub fn asks_for_it(comment: &str) -> bool {
    comment.contains(ASKS)
}

/// Whether a comment is a question, or says that one is still open.
pub fn is_question(comment: &str) -> bool {
    comment.contains(ASKS) || comment.contains(READS)
}

/// What only the team knows, and its file does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsaid {
    pub callers: bool,
    pub traffic: bool,
}

impl Unsaid {
    pub fn of(model: &ModelWorkload) -> Option<Self> {
        let unsaid = Self {
            callers: model.callers.is_empty(),
            traffic: model.traffic.is_empty(),
        };
        (unsaid.callers || unsaid.traffic).then_some(unsaid)
    }

    /// The mark of the question to `workload`, which rests on `rests_on`.
    fn mark(self, workload: &WorkloadRef, rests_on: &str) -> String {
        let callers = if self.callers { " callers" } else { "" };
        let traffic = if self.traffic { " traffic" } else { "" };
        format!("{ASKS}{callers}{traffic} of {workload} on {rests_on} -->")
    }

    /// Whether `comment` asks `workload` for all of it, and rests on what is
    /// there now.
    pub fn asked_in(self, comment: &str, workload: &WorkloadRef, rests_on: &str) -> bool {
        let Some(asked) = comment
            .lines()
            .find_map(|l| l.trim().strip_prefix(ASKS)?.strip_suffix(" -->"))
        else {
            return false;
        };
        let Some(asked) = asked.strip_suffix(&format!(" of {workload} on {rests_on}")) else {
            return false;
        };
        let asked = |word| asked.split(' ').any(|w| w == word);
        (!self.callers || asked("callers")) && (!self.traffic || asked("traffic"))
    }

    fn in_words(self) -> &'static str {
        match (self.callers, self.traffic) {
            (true, true) => "who calls it, what its calls look like, and what they are promised",
            (true, false) => "who calls it",
            _ => "what its calls look like and what they are promised",
        }
    }

    /// For the status of the pull request `number`.
    pub fn status(self, number: u64) -> String {
        format!(
            "Tenir waits in #{number} for its team to say {}",
            self.in_words()
        )
    }
}

/// The longest call that the team declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Longest {
    pub class: Name,
    pub traffic: super::Traffic,
    /// The turns of the conversation that it ends, when it ends one.
    pub turns: Option<u32>,
    /// The file says what each turn adds to the prompt, so nothing is left
    /// out of the count.
    pub whole: bool,
}

impl Longest {
    pub fn of(traffic: &Traffic) -> Option<Self> {
        let mut longest: Option<(u128, Self)> = None;
        for (class, of) in traffic.iter() {
            let whole = of.shape.longest_call();
            if longest.as_ref().is_some_and(|(most, _)| *most >= whole) {
                continue;
            }
            let tokens = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
            let answer = u128::from(of.shape.output);
            let this = Self {
                class: class.clone(),
                traffic: super::Traffic {
                    prompt_tokens: tokens(whole.saturating_sub(answer)),
                    answer_tokens: tokens(answer),
                },
                turns: of
                    .shape
                    .conversation
                    .as_ref()
                    .map(|c| c.turns)
                    .filter(|turns| *turns > 1),
                whole: of.shape.shared_prefix.is_some(),
            };
            longest = Some((whole, this));
        }
        longest.map(|(_, longest)| longest)
    }
}

/// What stops a model, in a sentence, and who can mend it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cannot {
    /// As it goes on after a colon.
    sentence: String,
    /// What else helps, in sentences of their own.
    more: Option<String>,
    cure: Cure,
    /// The whole comment and the status, where they are not of one form with
    /// the others.
    whole: Option<(String, Whole)>,
    /// What was read of the model and of the charter, when it rests on that.
    rests_on: Option<String>,
}

/// How a status goes on to the sentence of a [`Cannot`] with a comment of its
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whole {
    Blank,
    Unread,
    Together,
}

/// The most blanks that one comment names.
const BLANKS_SHOWN: usize = 12;
/// The most characters of why a file does not read, which may quote it.
const REASON_CHARS_MAX: usize = 600;

impl Cannot {
    fn new(sentence: impl Into<String>, cure: Cure) -> Self {
        Self {
            sentence: sentence.into().trim_end_matches('.').to_owned(),
            more: None,
            cure,
            whole: None,
            rests_on: None,
        }
    }

    fn with(mut self, more: String) -> Self {
        self.more = Some(more);
        self
    }

    /// The same, which stands while `rests_on` stays as it is.
    #[must_use]
    pub fn resting_on(mut self, rests_on: &str) -> Self {
        self.rests_on = Some(rests_on.to_owned());
        self
    }

    /// The pull request changes other workloads beside the model. `words`
    /// says so, of "This pull request".
    pub fn together(words: &str) -> Self {
        let mut cannot = Self::new(
            words.trim_start_matches("This pull request "),
            Cure::TheFile,
        );
        cannot.whole = Some((
            format!("{words}.\n\n{}", cannot_mark(None)),
            Whole::Together,
        ));
        cannot
    }

    /// A file of the pull request does not read, for `why`. `is_model` where
    /// the workload is known to be a model all the same.
    pub fn unread(why: &str, is_model: bool) -> Self {
        let mark = if is_model {
            cannot_mark(None)
        } else {
            UNTYPED.to_owned()
        };
        let mut why = unmarked(why);
        if let Some((at, _)) = why.char_indices().nth(REASON_CHARS_MAX) {
            why.truncate(at);
            why.push('…');
        }
        let mut cannot = Self::new(why, Cure::TheFile);
        cannot.whole = Some((
            format!(
                "Tenir waits for a file that it can read: {}.\n\nMend it in this pull request, and Tenir goes on.\n\n{mark}",
                cannot.sentence
            ),
            Whole::Unread,
        ));
        cannot
    }

    pub fn read(why: &CannotRead) -> Self {
        let cure = why.cure();
        let mut words = why.to_string();
        // Tenir asks again by itself, so nobody is told that it is worth it.
        if cure == Cure::Time
            && let Some(end) = words.find("; ")
        {
            words.truncate(end);
        }
        Self::new(words, cure)
    }

    /// The charter lets no model run on the cluster.
    pub fn not_allowed(charter: &Charter) -> Self {
        let cluster = &charter.cluster;
        Self::new(
            format!(
                "the charter of {cluster} lets no model run: ask ops to add `{{ type: model, sandbox: none }}` under `mayRun` in `charter/{cluster}.yaml`"
            ),
            Cure::Elsewhere,
        )
    }

    /// No proof can send the calls that the file describes, so nobody could
    /// ever call the model.
    pub fn never_proven(why: &Unsendable) -> Self {
        Self::new(
            format!("it could never be proven, since {why}"),
            Cure::TheFile,
        )
    }

    /// The model is somewhere that Tenir cannot read.
    pub fn elsewhere() -> Self {
        Self::new(tenir_api::actions::ONLY_HUGGING_FACE, Cure::TheFile)
    }

    /// The record accepted another model of this name since the pull request
    /// declared it.
    pub fn accepted(workload: &WorkloadRef) -> Self {
        Self::new(
            format!(
                "`{workload}` is accepted already, by a pull request that was merged after this one began: what is accepted stays as it is"
            ),
            Cure::AnotherName,
        )
    }

    /// The lines to paste were pasted, and `blanks` are still blank in it.
    pub fn blank(workload: &WorkloadRef, blanks: &[Blank]) -> Option<Self> {
        let first = blanks.first()?;
        let more = match blanks.len() {
            1 => String::new(),
            n => format!(", and {} more", n - 1),
        };
        let mut list: Vec<String> = blanks
            .iter()
            .take(BLANKS_SHOWN)
            .map(|b| {
                let take = if b.out { "take it out, " } else { "" };
                format!("- {}: {take}{}", shown(&b.field), b.what)
            })
            .collect();
        if blanks.len() > BLANKS_SHOWN {
            list.push(format!("- and {} more", blanks.len() - BLANKS_SHOWN));
        }
        let to = if first.out { "take out" } else { "fill in" };
        let mut cannot = Self::new(
            format!("{to} {}, {}{more}", shown(&first.field), first.what),
            Cure::TheFile,
        );
        let next = if blanks.iter().all(|b| b.out) {
            "Take it out in this pull request"
        } else {
            "Fill in what is blank in this pull request"
        };
        cannot.whole = Some((
            format!(
                "Still blank in `workloads/{workload}/workload.yaml`:\n\n{}\n\n{next}, and Tenir goes on.\n\n{BLANK}",
                list.join("\n")
            ),
            Whole::Blank,
        ));
        Some(cannot)
    }

    /// The card is longer than the Git host takes. `file` is the team's.
    pub fn too_long(card: &str, file: &str) -> Self {
        Self::new(
            format!(
                "its card would be {} characters, and the Git host takes at most {} in a comment: make the workload file shorter, starting with its longest lines, {}",
                grouped(card.chars().count() as u64),
                grouped(tenir_githost::COMMENT_CHARS_MAX as u64),
                crate::draft::longest_lines(file)
            ),
            Cure::TheFile,
        )
    }

    pub fn passes(&self) -> bool {
        self.cure == Cure::Time
    }

    /// For the status of the pull request `number`, while Tenir cannot read
    /// the model and what it said there of it stands.
    pub fn stands(number: u64) -> String {
        format!("Hugging Face does not answer now; what Tenir last said in #{number} holds")
    }

    /// Its files ask for a sign-in, and nothing on the cluster can keep them.
    /// While `others` are placed that each copy downloads for itself, the
    /// gate lets ops name no place either.
    pub fn nowhere_to_keep(found: &Found, charter: &Charter, others: bool) -> Self {
        let cluster = &charter.cluster;
        if others {
            return Self::new(
                format!(
                    "the files of {} ask for a sign-in, and Tenir has no place in the cluster to keep them: choose a model whose files are open, or wait until the models on {cluster} that download their own files are retired and taken off. Only then can ops name a storage class that many nodes can mount at once, as `checkpoints.storageClass` in `charter/{cluster}.yaml`",
                    shown(&found.checkpoint.model)
                ),
                Cure::Either,
            );
        }
        Self::new(
            format!(
                "the files of {} ask for a sign-in, and Tenir needs a place in the cluster to keep them: ask ops to name a storage class that many nodes can mount at once, as `checkpoints.storageClass` in `charter/{cluster}.yaml`",
                shown(&found.checkpoint.model)
            ),
            Cure::Elsewhere,
        )
    }

    /// No GPU was chosen.
    pub fn choice(
        why: &NoChoice,
        model: &str,
        charter: &Charter,
        team: &Name,
        longest: Option<&Longest>,
    ) -> Self {
        let cluster = &charter.cluster;
        match why {
            NoChoice::NoGpuInCharter => Self::new(
                format!(
                    "the charter of {cluster} describes no GPU, and a model needs one: ask ops to describe the cluster's under `gpus` in `charter/{cluster}.yaml`, and to give {team} some under `allocations.{team}.gpus`"
                ),
                Cure::Elsewhere,
            ),
            NoChoice::Unknown(gpu) => {
                let known: Vec<String> = charter.gpus.keys().map(|g| format!("`{g}`")).collect();
                Self::new(
                    format!(
                        "`allocation.gpus` names `{gpu}`, which the charter of {cluster} does not describe: name one that it does ({}), or leave `allocation` out and Tenir chooses",
                        known.join(", ")
                    ),
                    Cure::TheFile,
                )
            }
            NoChoice::TooFew { gpu, wrote, needs } => Self::new(
                format!(
                    "one copy of {} needs {needs} `{gpu}`, and `allocation.gpus` allows {wrote}: write {needs} or more, or leave `allocation` out and Tenir chooses",
                    shown(model)
                ),
                Cure::TheFile,
            ),
            NoChoice::Refused { refusal, gpu } => {
                let cannot = Self::new(refusal.to_string(), Cure::of(refusal));
                match (refusal, longest) {
                    (Refusal::DoesNotFit(_), _) => {
                        let per_node = charter.gpus.get(gpu).map_or(1, |g| g.per_node);
                        cannot.with(format!(
                            "Of the GPUs it may have here, `{gpu}` holds the most, with {per_node} on a node."
                        ))
                    }
                    (
                        Refusal::PromptTooLong { .. },
                        Some(Longest {
                            class,
                            turns: Some(turns),
                            ..
                        }),
                    ) => cannot.with(format!(
                        "It is the last of the {turns} turns of `{class}`, which carries all that was said before: fewer turns make it shorter too."
                    )),
                    _ => cannot,
                }
            }
        }
    }

    /// The comment on the pull request.
    pub fn comment(&self) -> String {
        if let Some((whole, _)) = &self.whole {
            return whole.clone();
        }
        let stops = cannot_mark(self.rests_on.as_deref());
        let (next, mark) = match self.cure {
            Cure::TheFile => (
                "Change the file in this pull request, and Tenir looks again.",
                stops,
            ),
            Cure::Elsewhere => (
                "Tenir looks again by itself once that is done: there is nothing to push here.",
                stops,
            ),
            Cure::Either => (
                "Tenir looks again by itself once one of these is done.",
                stops,
            ),
            Cure::AnotherName => (
                "To serve this one beside it, declare it under another name.",
                stops,
            ),
            Cure::Time => (
                "Tenir could not read the model on Hugging Face, so it cannot say yet whether it fits. It asks again by itself.",
                WAITS.to_owned(),
            ),
        };
        let mut letters = self.sentence.chars();
        let first = letters.next().map(char::to_uppercase);
        let mut out: String = first.into_iter().flatten().chain(letters).collect();
        out.push('.');
        if let Some(more) = &self.more {
            out.push(' ');
            out.push_str(more);
        }
        format!("{out}\n\n{next}\n\n{mark}")
    }

    /// The sentence alone, for a model whose pull request is merged: what its
    /// file needs goes into another one.
    pub fn once_accepted(&self) -> String {
        self.sentence
            .replace("in this pull request", "in a new pull request")
    }

    /// For the status of the pull request `number`.
    pub fn status(&self, number: u64) -> String {
        let sentence = &self.sentence;
        match &self.whole {
            Some((_, Whole::Blank)) => {
                return format!("Tenir waits in #{number} for its team to {sentence}");
            }
            Some((_, Whole::Unread)) => {
                return format!("Tenir waits in #{number} for a file that it can read: {sentence}");
            }
            Some((_, Whole::Together)) => return format!("#{number} {sentence}"),
            None => {}
        }
        match self.cure {
            Cure::Time => format!("Tenir has not read it yet in #{number}: {sentence}"),
            Cure::TheFile | Cure::Elsewhere | Cure::Either | Cure::AnotherName => {
                format!("Tenir cannot serve it as #{number} declares it: {sentence}")
            }
        }
    }
}

/// `n` left of something, in words where there is none.
fn left(n: u32) -> String {
    match n {
        0 => "none".to_owned(),
        n => n.to_string(),
    }
}

/// What the team's share lacks for one copy, and who can change that, when
/// somebody has to.
fn lacks_share(team: &Name, choice: &Choice, charter: &Charter) -> Option<String> {
    let Choice {
        gpu, share, room, ..
    } = choice;
    let lacks = match room {
        Room::Left(_) => return None,
        Room::Taken(n) if n == share => {
            format!("The share of {team} has {share} `{gpu}`, too few for one copy")
        }
        Room::Taken(n) => format!(
            "Of {team}'s {share} `{gpu}`, its other models leave {}",
            left(*n)
        ),
        Room::NoShare => format!("The charter gives {team} no `{gpu}`"),
    };
    let field = format!("`allocations.{team}.gpus`");
    let more = match room {
        Room::NoShare => "some",
        Room::Left(_) | Room::Taken(_) => "more",
    };
    match charter.authority(AuthorityClass::Allocation) {
        Authority::Alone => None,
        Authority::Ask => Some(format!(
            "{lacks}: ops can approve this model all the same, once its card is here, or give {team} {more} under {field} in the charter."
        )),
        Authority::Never => Some(format!(
            "{lacks}: only ops can change that, under {field} in the charter."
        )),
    }
}

/// The question for what only the team knows, with the lines to paste. No
/// number is in it: each of them is the team's.
pub fn asks(
    workload: &WorkloadRef,
    rests_on: &str,
    unsaid: Unsaid,
    model: &str,
    choice: &Choice,
    charter: &Charter,
) -> String {
    let share = lacks_share(&workload.team, choice, charter)
        .map_or_else(|| " ".to_owned(), |lacks| format!(" {lacks}\n\n"));
    let mut out = format!(
        "Tenir read {}: its weights fit on {} `{}`.{share}Only your team can say the rest: {}. Fill in the blanks below, add the lines to `workloads/{workload}/workload.yaml` in this pull request, and Tenir's card follows.\n\n```yaml\n",
        shown(model),
        choice.fit.gpus,
        choice.gpu,
        unsaid.in_words(),
    );
    if unsaid.callers {
        out.push_str(
            "serve:
  callers:
    -            # who may call it, one on each line: a task or an agent as team/name,
                 # or the service account of a pod as pod:namespace/account
",
        );
    }
    if unsaid.traffic {
        out.push_str(
            "traffic:
  chat:          # a kind of call, under a name you choose
    shape:
      prompt:    # tokens in the prompt, as a number or a range
      output:    # tokens in the answer
    slo:
      ttft:      # the longest wait for the first token, in s or ms
      tpot:      # the longest wait for each token after it, in ms
      goodput:   # how many of the calls get both, in %
",
        );
    }
    out.push_str("```\n");
    if unsaid.traffic {
        out.push_str(
            "
A token is about four characters of English. Repeat `chat` for each kind of call, the one that matters most first. A kind of call can also say:

- `sheddable: true` instead of `slo`: it can wait, and is refused first when there is no room. At least one kind of call needs an `slo`.
- `sharedPrefix` in `shape`: how many tokens at the start of the prompt are the same in every call, such as instructions.
- `turns` and `gap` in `shape`: the calls are a conversation of so many turns, with so long between them.
",
        );
    }
    let _ = write!(out, "\n{}", unsaid.mark(workload, rests_on));
    out
}

/// The comment that follows one of [`Cannot`]'s when it holds no longer, and
/// the question above it is still open.
pub fn reads_now(
    workload: &WorkloadRef,
    unsaid: Unsaid,
    model: &str,
    choice: &Choice,
    charter: &Charter,
) -> String {
    let (model, asked) = (shown(model), unsaid.in_words());
    // Where the share lacks it, and the gate lets nobody approve that, the
    // team's words alone do not bring the model on.
    let only_ops = lacks_share(&workload.team, choice, charter)
        .filter(|_| charter.authority(AuthorityClass::Allocation) == Authority::Never);
    let now = match only_ops {
        Some(lacks) => format!(
            "Tenir read {model}. {lacks}\n\nIt waits for that, and for what Tenir asked above: {asked}."
        ),
        None => format!(
            "Nothing stops {model} now, and it waits only for what Tenir asked above: {asked}."
        ),
    };
    format!("{now}\n\n{READS}")
}

/// All that a model's card says.
pub struct Card<'a> {
    pub workload: &'a WorkloadRef,
    pub completed: &'a Completed,
    pub found: &'a Found,
    pub choice: &'a Choice,
    pub longest: &'a Longest,
    pub charter: &'a Charter,
    pub platform: Option<&'a Platform>,
    pub scenarios: usize,
    /// What the files of its callers still have to say ([`to_be_named`]).
    pub to_be_named: Vec<String>,
    /// The rows of [`tenir_api::card::model_needs`].
    pub needs: &'a [(&'static str, Vec<String>)],
    /// What happens to an accepted model until the change is there.
    pub meanwhile: Meanwhile,
}

/// The words before the last of `items`, such as `a, b or c`.
fn listed(items: &[&str], last: &str) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [before @ .., end] => format!("{} {last} {end}", before.join(", ")),
    }
}

/// What a call of a model names, in the words of a card: `served` is what it
/// sends as `model`.
pub(crate) fn sends(served: &Name, classes: &[&str]) -> String {
    format!(
        "the model name {served} and the header Tenir-Class: {}",
        listed(classes, "or")
    )
}

/// `50ms` as `50 ms`.
fn spaced(time: &str) -> String {
    let unit = time
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(time.len());
    format!("{} {}", &time[..unit], &time[unit..])
}

/// About `bytes`, rounded down, for an estimate.
fn about(bytes: u64) -> String {
    let tenths = u128::from(bytes) * 10 / (1 << 30);
    if tenths >= 100 {
        format!("about {} GiB", tenths / 10)
    } else {
        format!("about {}.{} GiB", tenths / 10, tenths % 10)
    }
}

fn caller(caller: &Caller) -> String {
    match caller {
        Caller::Workload(w) => w.to_string(),
        Caller::Pod { namespace, account } => format!("pods of {namespace}/{account}"),
        Caller::Namespace(namespace) => format!("every pod of {namespace}"),
    }
}

/// What the file of each task and agent among `callers` still has to say about
/// `model`. One that names no model has no way to the door, so it calls none
/// before its file does. One that names another has that way already, and the
/// model's own list alone decides whether the door answers it: its file should
/// say so too, since its proof waits for the models that its file names.
pub fn to_be_named(record: &Snapshot, model: &WorkloadRef, callers: &[Caller]) -> Vec<String> {
    let names = |w: &WorkloadRef| {
        let file = record.workloads.get(w);
        file.is_some_and(|dir| dir.workload.reach.models.contains(model))
    };
    let missing = callers.iter().filter_map(|caller| match caller {
        Caller::Workload(w) if !names(w) => Some(w),
        _ => None,
    });
    let calls_another = |w: &WorkloadRef| {
        let file = record.workloads.get(w);
        file.is_some_and(|dir| !dir.workload.reach.models.is_empty())
    };
    missing
        .map(|w| {
            if calls_another(w) {
                format!(
                    "{w} can call it as soon as it serves, since its file names another model and the callers of {model} decide here; team {} adds {model} under reach.models in workloads/{w}/workload.yaml too, so that its proof waits for {model}",
                    w.team
                )
            } else {
                format!(
                    "{w} calls it once workloads/{w}/workload.yaml has {model} under reach.models, which team {} adds",
                    w.team
                )
            }
        })
        .collect()
}

impl Card<'_> {
    fn team(&self) -> &Name {
        &self.workload.team
    }

    fn may_use(&self) -> Vec<String> {
        let Choice {
            gpu,
            share,
            room,
            hold,
            fit,
            beside,
            ..
        } = self.choice;
        let (team, copy) = (self.team(), fit.gpus);
        let split = match self.choice.copies() {
            0 | 1 if matches!(room, Room::Left(_)) => {
                format!("{copy} to serve, and none to try a new version beside it")
            }
            0 | 1 => format!("{copy} to serve"),
            2 => format!("{copy} to serve, {copy} to try a new version beside it"),
            _ => format!("{copy} for each copy of it"),
        };
        let there = match room {
            Room::Left(n) | Room::Taken(n) => *n,
            Room::NoShare => 0,
        };
        // What the team wrote stays, also where it is more than there is.
        let wrote = !self.completed.filled.contains(&GPUS);
        let mut lines = if wrote && *hold > there {
            let has = match room {
                Room::NoShare => format!("the charter gives {team} none"),
                Room::Left(n) | Room::Taken(n) if n == share => format!("{team} has {share}"),
                Room::Left(n) | Room::Taken(n) => {
                    let are = if *n > 1 { "are" } else { "is" };
                    format!("{team} has {share}, and {} {are} left", left(*n))
                }
            };
            vec![
                format!("up to {hold} {gpu}, as the file says; {has}"),
                split,
            ]
        } else {
            vec![match room {
                Room::Left(_) => format!("up to {hold} {gpu} of {team}'s {share}: {split}"),
                Room::Taken(n) if n == share => {
                    format!("up to {hold} {gpu}: {split}; {team}'s share is {share}")
                }
                Room::Taken(n) => format!(
                    "up to {hold} {gpu}: {split}; of {team}'s {share}, its other models leave {}",
                    left(*n)
                ),
                Room::NoShare => {
                    format!("up to {hold} {gpu}: {split}; the charter gives {team} none")
                }
            }]
        };
        for other in beside {
            let of = match other.share {
                0 => format!("the charter gives {team} none"),
                share => format!("{team} has {share}"),
            };
            let enough = if other.enough {
                ""
            } else {
                ", too few for one copy"
            };
            lines.push(format!(
                "or up to {} {}{enough}; {of}",
                other.hold, other.gpu
            ));
        }
        if !beside.is_empty() {
            lines.push(format!("Tenir starts with {gpu}"));
        }
        lines
    }

    /// The longest call that is served, and how it was counted.
    fn longest_call(&self) -> Vec<String> {
        let super::Traffic {
            prompt_tokens,
            answer_tokens,
        } = self.longest.traffic;
        let reads = self.choice.fit.max_model_len;
        let class = &self.longest.class;
        let up = if reads > prompt_tokens.saturating_add(answer_tokens) {
            ", rounded up"
        } else {
            ""
        };
        let counted = match self.longest.turns {
            None => format!(
                "{} of prompt and {} of answer",
                grouped(prompt_tokens),
                grouped(answer_tokens)
            ),
            Some(turns) if self.longest.whole => {
                format!("the last of {turns} turns, with every prompt and answer before it")
            }
            Some(turns) => {
                format!("the last of {turns} turns, with one prompt and {turns} answers")
            }
        };
        let mut lines = vec![format!(
            "{} tokens for {class}: {counted}{up}; a longer one is refused",
            grouped(reads)
        )];
        if self.longest.turns.is_some() && !self.longest.whole {
            lines.push(
                "later turns may be longer and refused: add sharedPrefix to count them".to_owned(),
            );
        }
        lines
    }

    fn still_to_prove(&self) -> Vec<String> {
        let gpus = match self.choice.fit.gpus {
            1 => "1 GPU".to_owned(),
            n => format!("{n} GPUs"),
        };
        let mut lines = vec![format!(
            "every promise above, on {gpus}, before a caller is let in"
        )];
        let budget = self
            .charter
            .team_allocation(self.team())
            .and_then(|a| a.proofs.as_ref());
        if let Some(budget) = budget {
            lines.push(format!(
                "within {}'s {} GPU-hours a week for proofs",
                self.team(),
                budget.gpu_hours_per_week
            ));
        }
        lines
    }

    /// What Tenir will ask of ops once the model is accepted.
    fn ops_later(&self) -> Vec<String> {
        let team = self.team();
        let mut lines = Vec::new();
        let there = |pack: &str| {
            self.platform
                .is_some_and(|p| p.components.iter().any(|c| c.pack.as_str() == pack))
        };
        // The door is Tenir's own on every cluster and goes in after KServe,
        // which may be the cluster's, as cert-manager and Prometheus may.
        let numbers = there(PROMETHEUS) || self.charter.must_reuse.prometheus.is_some();
        if !(there(MODEL_DOOR) && numbers) {
            match self.charter.authority(AuthorityClass::PlatformInstall) {
                Authority::Alone => {}
                Authority::Ask => lines.push(
                    "approve the install of what serves models, which the platform does not have yet"
                        .to_owned(),
                ),
                Authority::Never => lines.push(
                    "change authority.platform-install in the charter: it lets nobody install what serves models"
                        .to_owned(),
                ),
            }
        }
        let first = self
            .platform
            .is_none_or(|p| p.models.iter().all(|m| m.team != *team));
        if first {
            match self.charter.authority(AuthorityClass::Team) {
                Authority::Alone => {}
                Authority::Ask => lines.push(format!(
                    "approve {team}'s first model: its namespace and its GPU quota"
                )),
                Authority::Never => lines.push(format!(
                    "change authority.team in the charter: it lets nobody bring {team}'s first model"
                )),
            }
        }
        if self
            .charter
            .team_allocation(team)
            .is_none_or(|a| a.proofs.is_none())
        {
            lines.push(format!(
                "approve each version before Tenir proves it: the charter gives {team} no GPU time for proofs"
            ));
        }
        let secret = self
            .charter
            .checkpoints
            .as_ref()
            .and_then(|c| c.read_secret.as_ref());
        if let Some(secret) = secret.filter(|_| self.found.signed_in) {
            lines.push(format!(
                "make the Secret {secret} in tenir-models-{team} too: the model is downloaded there"
            ));
        }
        lines
    }

    fn rows(&self) -> Vec<(&'static str, Vec<String>)> {
        let Some(model) = &self.completed.workload.model else {
            return Vec::new();
        };
        let checkpoint = &self.found.checkpoint;
        let fit = &self.choice.fit;
        let served = model.name.as_ref().unwrap_or(&self.workload.name);
        let classes: Vec<&str> = model.traffic.names().map(Name::as_str).collect();
        let mut rows = vec![(
            "Serves",
            vec![format!(
                "{} from Hugging Face, at commit {}",
                checkpoint.model, checkpoint.commit
            )],
        )];
        let mut callers: Vec<String> = model.callers.iter().map(caller).collect();
        callers.push("nobody else".to_owned());
        let mut called_by = vec![callers.join(" · ")];
        called_by.extend(self.to_be_named.iter().cloned());
        rows.push(("Called by", called_by));
        let mut called_at = vec![model_door::address(self.workload)];
        if let Some(theirs) = model_door::workloads_address(&model.callers, self.workload) {
            called_at[0].push_str(" from a pod");
            called_at.push(format!("{theirs} {}", model_door::WHOSE_WORKLOADS));
        }
        called_at.push(format!("with {}", sends(served, &classes)));
        rows.push(("Called at", called_at));
        rows.push((
            "Keeps true",
            model
                .traffic
                .iter()
                .map(|(class, of)| format!("{class}: {}", promised(&of.promise)))
                .collect(),
        ));
        rows.push(("Longest call", self.longest_call()));
        rows.push(("May use", self.may_use()));
        if let (1.., Some(PassRule { passes, runs })) =
            (self.scenarios, self.completed.workload.pass)
        {
            rows.push((
                "Answers well",
                vec![match (self.scenarios, runs) {
                    (1, 1) => "1 scenario passes".to_owned(),
                    (n, 1) => format!("{n} scenarios pass"),
                    (1, _) => format!("1 scenario passes, in {passes} of {runs} runs"),
                    (n, _) => format!("{n} scenarios pass, each in {passes} of {runs} runs"),
                }],
            ));
        }
        rows.push((
            "Read",
            vec![format!(
                "{} of weights, as the model's files say",
                needed(checkpoint.weights_bytes)
            )],
        ));
        rows.push((
            "Estimated",
            vec![if self.choice.roomy {
                format!(
                    "{} of GPU memory left for the calls it answers, until its first run measures it",
                    about(fit.cache_bytes)
                )
            } else {
                "it may not fit: the model's files leave it too close to tell, and its first run will"
                    .to_owned()
            }],
        ));
        if !self.meanwhile.proves_nothing {
            rows.push(("Still to prove", self.still_to_prove()));
        }
        rows.push(("Meanwhile", self.meanwhile.lines.clone()));
        rows.extend(self.needs.iter().cloned());
        rows.push(("Ops later", self.ops_later()));
        rows.push((
            "Asks you first",
            vec![
                "before it changes the model, its revision, a promise or who may call it"
                    .to_owned(),
            ],
        ));
        let mut not = vec![if self.scenarios == 0 {
            "whether its answers are good: add scenarios to have that checked".to_owned()
        } else {
            "whether its answers are good beyond your scenarios".to_owned()
        }];
        not.push("calls without the header: they are answered, and promised nothing".to_owned());
        rows.push(("Not covered", not));
        rows.push((
            "Runs on",
            vec!["KServe · llm-d router · vLLM · Tenir's door · no sandbox".to_owned()],
        ));
        rows.retain(|(_, lines)| !lines.is_empty());
        rows
    }

    /// What Tenir filled in, and what it kept of the team's text.
    fn completed_words(&self) -> String {
        let filled = &self.completed.filled;
        let did = match filled.as_slice() {
            [] => String::new(),
            filled => format!("Tenir filled in {}", listed(filled, "and")),
        };
        const LINES: &str = "the ends of the lines change, from CRLF to LF";
        const NEWLINE: &str = "a newline is added at the end";
        let Ends { crlf, last } = self.completed.ends;
        let ends = match (crlf, last) {
            (false, false) => None,
            (true, false) => Some(LINES.to_owned()),
            (false, true) => Some(NEWLINE.to_owned()),
            (true, true) => Some(format!("{LINES}, and {NEWLINE}")),
        };
        match (self.completed.kept, ends) {
            (Kept::Whole, None) => {
                "Nothing was missing: the file stays as you wrote it.".to_owned()
            }
            (Kept::Whole, Some(ends)) => format!("Nothing was missing: only {ends}."),
            (Kept::Beside, None) => format!("{did}. The rest is as you wrote it."),
            (Kept::Beside, Some(ends)) => format!("{did}. Of the rest, only {ends}."),
            (Kept::Anew { comments }, _) => {
                let did = if filled.is_empty() {
                    "Tenir wrote the file anew".to_owned()
                } else {
                    format!("{did}, and wrote the file anew to do so")
                };
                let gone = if comments {
                    ", and your comments are gone"
                } else {
                    ""
                };
                format!("{did}: it says what yours says{gone}.")
            }
        }
    }

    /// The card as a comment, with the drafted files that `tenir accept`
    /// commits. `None` when a comment cannot hold them.
    pub fn comment(&self, drafted: &tenir_githost::drafted::Draft) -> Option<String> {
        let mut out = format!("```text\n{} · proposed\n", self.workload.name);
        for (label, lines) in self.rows() {
            for (n, line) in lines.iter().enumerate() {
                let label = match n {
                    0 => format!("{label}:"),
                    _ => String::new(),
                };
                let _ = writeln!(out, "{label:<17}{line}");
            }
        }
        out.push_str("```\n\n");
        out.push_str(&self.completed_words());
        out.push_str("\n\n");
        let refused = self.needs.iter().any(|(label, _)| *label == "In the way");
        out.push_str(&if refused {
            "It cannot be accepted while something is in the way. Once that is settled, or the file changes in this pull request, Tenir posts a new card.\n\n".to_owned()
        } else {
            let Ends { crlf, last } = self.completed.ends;
            let does = if self.completed.kept == Kept::Whole && !crlf && !last {
                "approves and merges this pull request in your name"
            } else {
                "commits the drafted file to this pull request in your name, then approves and merges it"
            };
            format!(
                "Accept it with `tenir accept {}`: it {does} once the gate has passed. Or change the file in this pull request, and Tenir posts a new card.\n\n",
                self.workload
            )
        });
        out.push_str(&drafted.section()?);
        Some(out)
    }
}

fn promised(promise: &Promise) -> String {
    match promise {
        Promise::Slo(slo) => format!(
            "the first token within {}, then one every {}, for {} of calls",
            spaced(&slo.ttft.to_string()),
            spaced(&slo.tpot.to_string()),
            slo.goodput
        ),
        Promise::Sheddable => {
            "answered when there is room, refused first when there is not".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caller whose file names the model already needs nothing more.
    #[test]
    fn a_card_says_whose_file_still_has_to_name_the_model() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-called");
        let (record, errors) = Snapshot::from_dir(&dir).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let answers = WorkloadRef::parse("growth/answers").unwrap();
        let file = &record.workloads[&answers].workload;
        let callers = &file.model.as_ref().unwrap().callers;
        assert_eq!(callers.len(), 3);
        assert_eq!(
            to_be_named(&record, &answers, callers),
            [
                "support/triage calls it once workloads/support/triage/workload.yaml has growth/answers under reach.models, which team support adds"
            ]
        );

        // The task names growth/answers, so the door already takes its calls
        // for another model that lists it.
        let other = WorkloadRef::parse("growth/drafts").unwrap();
        assert_eq!(
            to_be_named(&record, &other, &callers[..1]),
            [
                "growth/answers-eval can call it as soon as it serves, since its file names another model and the callers of growth/drafts decide here; team growth adds growth/drafts under reach.models in workloads/growth/answers-eval/workload.yaml too, so that its proof waits for growth/drafts"
            ]
        );
    }
}
