// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says of a declared model on its pull request: its card, the
//! question for what only the team knows, and why it cannot be served. The
//! first line of `tenir status` says the same in fewer words.
//!
//! Every size is read from the model's files, or says that it is an
//! estimate. What a person has not heard of comes last.

use std::fmt::Write as _;

use tenir_packs::index::MODELS;
use tenir_packs::render::model_door::AUDIENCE as DOOR;
use tenir_record::Name;
use tenir_record::agent::Caller;
use tenir_record::charter::{Authority, AuthorityClass, Charter};
use tenir_record::platform::Platform;
use tenir_record::traffic::{Promise, Traffic};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{ModelWorkload, PassRule};

use super::blanks::Blank;
use super::complete::{Completed, Kept};
use super::reads::{CannotRead, Cure, Found};
use super::refusal::{Refusal, grouped, needed};
use super::size::{Choice, NoChoice, Room};
use crate::draft::shown;

/// How each of Tenir's comments on a model's declaration is marked, but for
/// its card.
pub const MARK: &str = tenir_githost::drafted::MODEL;
/// On what stops a model, whoever can mend it.
pub const CANNOT: &str = "<!-- tenir:model cannot -->";
/// On what stops it for now, and passes.
pub const WAITS: &str = "<!-- tenir:model waits -->";
/// On what is still blank of the lines to paste.
pub const BLANK: &str = "<!-- tenir:model blank -->";
/// On the answer that what stopped it is gone, while a question is open.
pub const READS: &str = "<!-- tenir:model reads -->";
/// Before what the question asks for, one word each.
const ASKS: &str = "<!-- tenir:model asks";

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

    fn mark(self) -> String {
        let callers = if self.callers { " callers" } else { "" };
        let traffic = if self.traffic { " traffic" } else { "" };
        format!("{ASKS}{callers}{traffic} -->")
    }

    /// Whether `comment` asks for all of it.
    pub fn asked_in(self, comment: &str) -> bool {
        let Some(asked) = comment
            .lines()
            .find_map(|l| l.trim().strip_prefix(ASKS)?.strip_suffix(" -->"))
        else {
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
    /// The whole comment, when it is on what is still blank.
    blank: Option<String>,
}

/// The most blanks that one comment names.
const BLANKS_SHOWN: usize = 12;

impl Cannot {
    fn new(sentence: impl Into<String>, cure: Cure) -> Self {
        Self {
            sentence: sentence.into().trim_end_matches('.').to_owned(),
            more: None,
            cure,
            blank: None,
        }
    }

    fn with(mut self, more: String) -> Self {
        self.more = Some(more);
        self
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

    /// The model is somewhere that Tenir cannot read.
    pub fn elsewhere() -> Self {
        Self::new(tenir_api::actions::ONLY_HUGGING_FACE, Cure::TheFile)
    }

    /// The record accepts the model already.
    pub fn accepted(workload: &WorkloadRef) -> Self {
        Self::new(
            format!(
                "`{workload}` is accepted already, and Tenir cannot change an accepted model yet: what is accepted stays as it is"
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
            .map(|b| format!("- {}: {}", shown(&b.field), b.what))
            .collect();
        if blanks.len() > BLANKS_SHOWN {
            list.push(format!("- and {} more", blanks.len() - BLANKS_SHOWN));
        }
        let mut cannot = Self::new(
            format!("{}, {}{more}", shown(&first.field), first.what),
            Cure::TheFile,
        );
        cannot.blank = Some(format!(
            "Still blank in `workloads/{workload}/workload.yaml`:\n\n{}\n\nFill in what is blank in this pull request, and Tenir goes on.\n\n{BLANK}",
            list.join("\n")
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
    pub fn stands(&self, number: u64) -> String {
        format!(
            "Tenir's last answer in #{number} stands for now: {}",
            self.sentence
        )
    }

    /// Its files ask for a sign-in, and nothing on the cluster can keep them.
    pub fn nowhere_to_keep(found: &Found, charter: &Charter) -> Self {
        let cluster = &charter.cluster;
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
        if let Some(blank) = &self.blank {
            return blank.clone();
        }
        let (next, mark) = match self.cure {
            Cure::TheFile => (
                "Change the file in this pull request, and Tenir looks again.",
                CANNOT,
            ),
            Cure::Elsewhere => (
                "Tenir looks again by itself once that is done: there is nothing to push here.",
                CANNOT,
            ),
            Cure::Either => (
                "Tenir looks again by itself once one of these is done.",
                CANNOT,
            ),
            Cure::AnotherName => (
                "To serve this one beside it, declare it under another name.",
                CANNOT,
            ),
            Cure::Time => (
                "Nothing is wrong with what you declared. Tenir asks again by itself: there is nothing for you to do.",
                WAITS,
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

    /// For the status of the pull request `number`.
    pub fn status(&self, number: u64) -> String {
        let sentence = &self.sentence;
        if self.blank.is_some() {
            return format!("Tenir waits in #{number} for its team to fill in {sentence}");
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
    let _ = write!(out, "\n{}", unsaid.mark());
    out
}

/// The comment that follows one of [`Cannot`]'s when it holds no longer, and
/// the question above it is still open.
pub fn reads_now(model: &str, unsaid: Unsaid) -> String {
    format!(
        "Nothing stops {} now, and it waits only for what Tenir asked above: {}.\n\n{READS}",
        shown(model),
        unsaid.in_words()
    )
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
    /// The rows of [`tenir_api::card::model_needs`].
    pub needs: &'a [(&'static str, Vec<String>)],
}

/// The words before the last of `items`, such as `a, b or c`.
fn listed(items: &[&str], last: &str) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [before @ .., end] => format!("{} {last} {end}", before.join(", ")),
    }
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
    }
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
        let mut lines = vec![match room {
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
        }];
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
                "what each turn adds to the prompt is not counted: write sharedPrefix, and it is"
                    .to_owned(),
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
        if !MODELS.iter().all(|pack| there(pack)) {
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
                "approve each version that is proven: the charter gives {team} no GPU time for proofs"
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
        rows.push(("Called by", vec![callers.join(" · ")]));
        rows.push((
            "Called at",
            vec![
                format!("{DOOR}/{}/v1", self.workload),
                format!(
                    "with the model name {served} and the header Tenir-Class: {}",
                    listed(&classes, "or")
                ),
            ],
        ));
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
        rows.push(("Still to prove", self.still_to_prove()));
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
        match self.completed.kept {
            Kept::Whole => "Nothing was missing: the file stays as you wrote it.".to_owned(),
            Kept::LineEnds => {
                "Nothing was missing: only the ends of the lines change, from CRLF to LF."
                    .to_owned()
            }
            Kept::Beside => format!("{did}. The rest is as you wrote it."),
            Kept::Anew { comments } => {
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
            let does = match self.completed.kept {
                Kept::Whole => "approves and merges this pull request in your name",
                Kept::LineEnds | Kept::Beside | Kept::Anew { .. } => {
                    "commits the drafted file to this pull request in your name, then approves and merges it"
                }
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
