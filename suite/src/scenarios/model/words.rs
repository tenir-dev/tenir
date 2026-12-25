// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What `tenir status` tells a team of its model on its way, held to what the
//! team should read: each state in its own words, in order, none left out.
//!
//! The words are the product's, as its own tests keep them
//! (`crates/tenir-keeper/tests/snapshots/place_model__*.snap`,
//! `model_server__*.snap` and `prove_model__*.snap`), so a sentence that changes
//! there changes here too. The sentence of a model that serves is the exception:
//! it is long and has many forms, so only its beginning is held here, with the
//! state that `tenir status` gives beside it ([`as_told`]). What it says of the
//! callers is for the scenario to hold against what they had. Three things it may
//! never say here, and each ends the scenario ([`fails`]).

use std::time::{Duration, Instant};

/// Where a model is, in the order in which a team reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Declared,
    PlatformFirst,
    Placing,
    FetchStarts,
    Fetching,
    FilesThere,
    ServerStarts,
    BeingProven,
    /// It passed, and one change opens it.
    Opens,
    /// It answers its callers, and Tenir has not looked yet at what they get.
    Serves,
    /// Tenir has looked, and the state is `kept`. A keeper that starts again
    /// has to look again, and one that cannot see says so: both are read of it
    /// too.
    Kept,
    /// It missed its promise, or could not be measured or started, and its
    /// server is stopped.
    Stopped,
    Leaving,
    Gone,
}

/// The state that no model comes to that goes its whole way.
const OFF_THE_WAY: State = State::Stopped;

/// The beginning of every sentence of a model that serves.
const SERVES: &str = "serves its callers on lab at `https://door.tenir-models.svc/*/v1`*";
/// In every form of the sentence that classes do not get what they are promised.
const MISSED: [&str; 2] = [" missed its promise", " missed their promise"];
/// In every form of the sentence that a pod of the model went away, or that
/// Prometheus does not read one. Nothing here takes one away.
const OF_THE_PODS: [&str; 6] = [
    " a pod of the model keeps going away",
    " a pod of the model went away or started again",
    " a pod of it that went away",
    " Prometheus does not read every pod of the model",
    " Prometheus gets no new numbers of the model",
    " answers, and Prometheus has no number of how those were",
];
/// The model is open, and its server is away or does not answer.
const NO_ANSWER: &str = "it is open to its callers on lab, at `https://door.tenir-models.svc/*/v1`, and nobody gets an answer now: *";
/// What stands before a sentence that is read with the state `kept`.
const KEPT: &str = "kept: ";

/// The model waits for another change of Tenir's, while what models run on is
/// put in place or once it is there.
const AFTER_ANOTHER: &str = "accepted: Tenir places it on lab after *";

/// Each state with the sentence that has to be read of it, then others that
/// may be read of it too: a moment before, or for a reason that they give. A
/// `*` stands for what differs from run to run.
const WORDS: [(State, &str, &[&str]); 14] = [
    (
        State::Declared,
        "Tenir drafted it in #*; nobody has accepted it",
        &["Tenir is reading the model's files in #*"],
    ),
    (
        State::PlatformFirst,
        "accepted: Tenir first puts in place what models run on (*)*",
        &[
            // What the record alone tells, before the keeper has looked.
            "accepted: Tenir first puts in place on lab what models run on, of which * is still missing",
            AFTER_ANOTHER,
        ],
    ),
    (
        State::Placing,
        "accepted: Tenir is placing it on lab in #*",
        &[
            "accepted: Tenir is placing it on lab",
            "accepted: Tenir is reading the model's files",
            AFTER_ANOTHER,
        ],
    ),
    (
        State::FetchStarts,
        "placed on lab: the fetch of its files is starting",
        &[
            // What the record alone tells, before the keeper has looked.
            "placed on lab: its files are being fetched",
            "placed on lab: Tenir reads the list of its files, and then fetches them",
            "placed on lab: the fetch of its files starts once Argo CD has applied Tenir's right to start it. If that takes longer than *, something is wrong, and what ops look at is said here",
            "placed on lab: the fetch of its files cannot start yet: *",
        ],
    ),
    (
        State::Fetching,
        "placed on lab: its files are being fetched, * of * so far",
        &["placed on lab: its files are being fetched"],
    ),
    (
        State::FilesThere,
        "placed on lab: its files are there, and Tenir starts its server in #*",
        &[
            "placed on lab: its files are there, and its server starts next",
            "placed on lab: its files are there, and Tenir starts its server after *",
        ],
    ),
    (
        State::ServerStarts,
        "placed on lab: its files are there, and its server is starting",
        &[
            "placed on lab: its server is starting",
            "placed on lab: its files are there, and its server is starting. It waits: *",
            "placed on lab: its files are there, and its server is starting. It is not on the cluster yet. Ops look at whether Argo CD has applied *",
            "placed on lab: its files are there, and its server is starting. Its last copy did not last*",
            // Without a storage class, the server fetches them itself.
            "placed on lab: its server is starting, and fetches its files first*",
            "placed on lab: its server fetches its files now, and starts once they are there. *",
            // It is up, and what is around it is not.
            "placed on lab: its server is ready, and the part of it that passes it each call is not*",
            "placed on lab: its server is ready, and the door in front of all models is not, so nothing can call it yet*",
            "placed on lab: all of its server is ready, and KServe, which runs it, has not said so yet*",
        ],
    ),
    (
        State::BeingProven,
        "placed on lab: it is being proven, and nobody may call it before that is over. Tenir sends it *, part * of *. *",
        &[
            "placed on lab: its server is ready, and nobody may call it before it is proven",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once the door in front of models knows its address. That takes a moment, and nobody has to do anything",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once the door in front of models has its certificate",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once it can read the certificate of the door in front of models",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once Argo CD has applied `*` as the record has it by now",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once the change of what models run on is over",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once its last proof has stopped",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it after *",
            // Its right to start a proof comes with a sync of Argo CD's.
            "placed on lab: its server is ready, and nobody may call it before it is proven. The cluster does not let Tenir start its proof yet, *",
            // For room in the week's GPU time.
            "placed on lab: its server is ready, and Tenir asks ops for the GPU time to prove it*",
            "placed on lab: its server is ready, and nobody may call it before it is proven. Its proof has waited for *",
            "placed on lab: what is to be proven has changed, so it is proven again. Before that, Tenir writes down what its last proof took*",
            "placed on lab: what is to be proven has changed, so it is proven again. Before that, Tenir stops the part of its last proof that runs",
            "placed on lab: it is not proven yet. The charter or a release of Tenir gives its server other settings by now, and Tenir writes them first*",
            "placed on lab: its server stays as it is, and Tenir writes what changed in its file into the platform*",
        ],
    ),
    (
        State::Opens,
        "placed on lab: it keeps what it promises, and Tenir opens it to its callers in #*",
        &[
            "placed on lab: it keeps what it promises, and Tenir opens it to its callers*",
            // The door learns that a moment after the merge.
            "it keeps what it promises, and its callers come in on lab, at `https://door.tenir-models.svc/*/v1`, once the door in front of models knows its address. That takes a moment, and nobody has to do anything",
        ],
    ),
    (State::Serves, SERVES, &[]),
    (
        State::Kept,
        "kept: serves its callers on lab at `https://door.tenir-models.svc/*/v1`*",
        &[SERVES],
    ),
    (
        State::Stopped,
        "placed on lab: its server is stopped*",
        &[
            "placed on lab: it misses what it promises. What went wrong: *",
            "placed on lab: it is not proven. What went wrong: *",
            "placed on lab: it can never be proven. What went wrong: *",
            "placed on lab: its server does not come up. What went wrong: *",
            "placed on lab: its server stays stopped, and Tenir writes what changed in its file into the platform*",
            "placed on lab: its server was stopped, and Tenir starts it again*",
            "placed on lab: its server was stopped after its proof, and Tenir starts it again and proves it once more",
        ],
    ),
    (
        State::Leaving,
        "no longer accepted: Tenir is taking it off lab in #*",
        &[
            "no longer accepted: Tenir is taking it off lab",
            "no longer accepted: Tenir takes it off lab once the fetch of its files has stopped",
            "no longer accepted: Tenir takes it off lab once its proof has stopped",
            "no longer accepted: Tenir takes it off lab after *",
        ],
    ),
    (State::Gone, "its file is gone from the record", &[]),
];

/// What a team may read while Hugging Face, or the cluster, gives the keeper
/// no answer: true, of no state of its own, and gone once there is one.
const PASSING: [&str; 12] = [
    "Tenir has not read it yet in #*: Hugging Face gave no answer about *",
    "Hugging Face does not answer now; what Tenir last said in #* holds",
    "accepted: Tenir could not read the model yet, and asks again by itself: Hugging Face gave no answer about *",
    NO_FILES_FROM_THE_HUB,
    SLOW_DOWN,
    "placed on lab: its files are being fetched. The cluster does not say now how far that is, and Tenir asks again by itself",
    "no longer accepted: Tenir takes it off lab once it knows that no fetch of its files runs. The cluster does not say so now, and Tenir asks again by itself",
    "no longer accepted: Tenir takes it off lab once it knows what its proof took. The cluster does not say so now, and Tenir asks again by itself",
    "placed on lab: its files are there. Tenir cannot see its server now, and asks again by itself",
    "placed on lab: Tenir cannot see its server now, and asks again by itself",
    "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir cannot see its proof now, and asks again by itself*",
    "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir cannot read the last result of its proof now, and asks again by itself",
];
const SLOW_DOWN: &str =
    "placed on lab: its files are not all there: Hugging Face asks Tenir to slow down*";
const NO_FILES_FROM_THE_HUB: &str =
    "placed on lab: its files are not all there: Hugging Face gave no answer*";

/// What Tenir comments while Hugging Face gives it no answer about a declared
/// model. Its answer comes in another comment.
const NOT_READ_YET: &str = "Tenir could not read the model on Hugging Face, so it cannot say yet whether it fits. It asks again by itself.";

/// A sentence of the status as [`Words`] reads it: with the state before it when
/// that is `kept`, since the sentence alone does not have to say so.
pub fn as_told(state: &str, because: &str) -> String {
    if state == "kept" {
        format!("{KEPT}{because}")
    } else {
        because.to_owned()
    }
}

/// What went wrong for good when the status says `line` of a model that was
/// opened: nothing of this way brings it there.
pub fn fails(line: &str) -> Option<&'static str> {
    if fits(NO_ANSWER, line) {
        Some("the model is open to its callers, and does not answer them")
    } else if !is_of(State::Kept, true, line) {
        None
    } else if MISSED.iter().any(|words| line.contains(words)) {
        Some("the callers of the model do not get what they are promised")
    } else if OF_THE_PODS.iter().any(|words| line.contains(words)) {
        Some("a pod of the model went away, or Prometheus does not read it")
    } else {
        None
    }
}

/// Whether a line of the status only says that somebody does not answer now.
pub fn passes(line: &str) -> bool {
    PASSING.iter().any(|words| fits(words, line))
}

/// Whether a comment of Tenir's only says that it asks again.
pub fn asks_again(comment: &str) -> bool {
    comment.contains(NOT_READ_YET)
}

/// Whether `line` is the sentence that has to be read of `state`, or, with
/// `any`, one that may be read of it.
pub fn is_of(state: State, any: bool, line: &str) -> bool {
    WORDS
        .iter()
        .filter(|(of, ..)| *of == state)
        .any(|(_, own, others)| fits(own, line) || (any && others.iter().any(|o| fits(o, line))))
}

/// What has to be read while the `n`th of `all` parts of a proof runs: the one
/// that sends the calls of `class` alone, or those of all classes.
pub fn part_of_the_proof(class: Option<&str>, n: usize, all: usize) -> String {
    let calls = class.map_or_else(
        || "the calls of all its classes at the same time".to_owned(),
        |class| format!("the calls of its class {class} alone"),
    );
    format!(
        "placed on lab: it is being proven, and nobody may call it before that is over. Tenir sends it {calls}, part {n} of {all}. *"
    )
}

/// Whether `line` is `words`, with anything at all but nothing where they
/// have a `*`.
pub fn fits(words: &str, line: &str) -> bool {
    let mut parts = words.split('*');
    let Some(mut rest) = parts.next().and_then(|first| line.strip_prefix(first)) else {
        return false;
    };
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        // The last part ends the line. A `*` that ends the words takes the
        // rest of it, and that may be nothing.
        if parts.peek().is_none() {
            return part.is_empty() || rest.strip_suffix(part).is_some_and(|r| !r.is_empty());
        }
        match rest.char_indices().nth(1).and_then(|(second, _)| {
            let at = rest[second..].find(part)?;
            Some(second + at + part.len())
        }) {
            Some(end) => rest = &rest[end..],
            None => return false,
        }
    }
    rest.is_empty()
}

/// One sentence that was read, and for how long it stood.
#[derive(Debug, Clone)]
struct Heard {
    line: String,
    at: Instant,
}

/// What a new sentence is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// One of the state that the model is in, or of a later one.
    OfItsState,
    /// One that passes by itself: somebody did not answer.
    Passes,
    /// One that no team should read, or not now.
    Wrong,
}

/// What was read of one model, one sentence after the other.
#[derive(Debug, Default)]
pub struct Words {
    heard: Vec<Heard>,
    /// When it was asked last.
    last: Option<Instant>,
    /// The states whose own sentence was read, and where the model is.
    said: Vec<State>,
    now: Option<State>,
    wrong: Vec<String>,
    /// The last sentence only said that somebody did not answer.
    passes: bool,
    /// Hugging Face gave a fetch no answer.
    fetched_again: bool,
}

impl Words {
    /// Takes in what the status says now, and says what it is when it is new.
    /// With `unread`, the keeper found no answer to a question of its own in
    /// this tick, which can take the status back for a moment.
    pub fn hear(&mut self, line: &str, unread: bool) -> Option<Told> {
        let at = Instant::now();
        self.last = Some(at);
        if self.heard.last().is_some_and(|last| last.line == line) {
            return None;
        }
        self.heard.push(Heard {
            line: line.to_owned(),
            at,
        });
        let after = std::mem::replace(&mut self.passes, passes(line));
        if self.passes {
            let of_the_files = [NO_FILES_FROM_THE_HUB, SLOW_DOWN];
            self.fetched_again |= of_the_files.iter().any(|words| fits(words, line));
            return Some(Told::Passes);
        }
        if let Some(why) = fails(line) {
            self.wrong.push(format!("{why}: \"{line}\""));
            return Some(Told::Wrong);
        }
        let known: Vec<_> = WORDS
            .iter()
            .filter(|(_, own, others)| fits(own, line) || others.iter().any(|o| fits(o, line)))
            .collect();
        // Two states can share a sentence: it is of the one the model is in,
        // or of the next that has it.
        let next = known
            .iter()
            .find(|(state, ..)| self.now.is_none_or(|now| *state >= now));
        match (next, known.last()) {
            (Some((OFF_THE_WAY, ..)), _) => {
                let why = if self.now.is_none_or(|now| now < State::BeingProven) {
                    "its server did not come up"
                } else {
                    "it was to be opened after its proof, and was stopped"
                };
                self.wrong.push(format!("{why}: \"{line}\""));
                return Some(Told::Wrong);
            }
            (Some((state, own, _)), _) => {
                self.now = Some(*state);
                if fits(own, line) && !self.said.contains(state) {
                    self.said.push(*state);
                }
            }
            // Without an answer the keeper says what it knew before, or
            // begins again.
            (None, Some(_)) if unread || after => {
                self.passes = after;
                return Some(Told::Passes);
            }
            (None, Some((state, ..))) => {
                self.wrong.push(format!(
                    "after {:?} it went back to {state:?}: \"{line}\"",
                    self.now
                ));
                return Some(Told::Wrong);
            }
            (None, None) => {
                self.wrong.push(format!(
                    "a team would not know what this says, or the suite does not: \"{line}\""
                ));
                return Some(Told::Wrong);
            }
        }
        Some(Told::OfItsState)
    }

    /// Whether Hugging Face gave a fetch no answer, so that Tenir may have had
    /// to start another.
    pub fn fetched_again(&self) -> bool {
        self.fetched_again
    }

    /// Whether the sentence of `state` was read, or that of a later one.
    pub fn reached(&self, state: State) -> bool {
        self.said.iter().any(|said| *said >= state)
    }

    /// Whether a sentence that is `words` was read, at any time.
    pub fn was_read(&self, words: &str) -> bool {
        self.heard.iter().any(|heard| fits(words, &heard.line))
    }

    /// The sentence that was read last.
    pub fn now(&self) -> &str {
        self.heard.last().map_or("nothing yet", |h| &h.line)
    }

    /// Every sentence with the time that it stood for.
    pub fn told(&self) -> Vec<String> {
        let ends = self.heard.iter().skip(1).map(|h| Some(h.at));
        let ends = ends.chain([self.last]);
        let stood = |from: Instant, to: Option<Instant>| {
            to.map_or(Duration::ZERO, |to| to.duration_since(from))
        };
        self.heard
            .iter()
            .zip(ends)
            .map(|(heard, end)| format!("{} s: {}", stood(heard.at, end).as_secs(), heard.line))
            .collect()
    }

    /// What a team was told wrong, or was not told.
    pub fn wrong(&self) -> Vec<String> {
        let missing = WORDS
            .iter()
            .filter(|(state, ..)| !self.said.contains(state) && *state != OFF_THE_WAY)
            .map(|(state, own, _)| format!("nobody was told of {state:?}: \"{own}\""));
        self.wrong.iter().cloned().chain(missing).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE_WAY: [&str; 23] = [
        "Tenir is reading the model's files in #1",
        "Tenir drafted it in #1; nobody has accepted it",
        "accepted: Tenir first puts in place on lab what models run on, of which the door in front of models is still missing",
        "accepted: Tenir first puts in place what models run on (cert-manager, KServe) after #4, which Tenir has just opened",
        "accepted: Tenir first puts in place what models run on (cert-manager, KServe) in #4, which waits for ops (avery) to approve it",
        "accepted: Tenir places it on lab after #4, which has just merged",
        "accepted: Tenir is placing it on lab in #6, which waits for ops (avery) to approve it",
        "placed on lab: its files are being fetched",
        "placed on lab: the fetch of its files starts once Argo CD has applied Tenir's right to start it. If that takes longer than 5 minutes, something is wrong, and what ops look at is said here",
        "placed on lab: the fetch of its files is starting",
        "placed on lab: its files are being fetched, 0.0 of 4.0 GB so far",
        "placed on lab: its files are being fetched, 3.1 of 4.0 GB so far",
        "placed on lab: its files are there, and Tenir starts its server after #6, which has just merged",
        "placed on lab: its files are there, and Tenir starts its server in #7",
        "placed on lab: its files are there, and its server is starting",
        "placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once the door in front of models knows its address. That takes a moment, and nobody has to do anything",
        "placed on lab: it is being proven, and nobody may call it before that is over. Tenir sends it the calls of its class chat alone, part 1 of 1. From now on it takes 3 hours and 5 minutes at most, when no part has to run again",
        "placed on lab: it keeps what it promises, and Tenir opens it to its callers in #8",
        "it keeps what it promises, and its callers come in on lab, at `https://door.tenir-models.svc/growth/answers/v1`, once the door in front of models knows its address. That takes a moment, and nobody has to do anything",
        "serves its callers on lab at `https://door.tenir-models.svc/growth/answers/v1`. Tenir has not looked yet at what they get, and does so by itself",
        "kept: serves its callers on lab at `https://door.tenir-models.svc/growth/answers/v1`. Nobody has called it since it opened; its proof stands",
        "no longer accepted: Tenir is taking it off lab in #8",
        "its file is gone from the record",
    ];

    fn read(lines: &[&str]) -> Words {
        let mut words = Words::default();
        for line in lines {
            words.hear(line, false);
        }
        words
    }

    /// While somebody does not answer, a team reads that, and then where the
    /// model is, which may be a step back.
    #[test]
    fn what_passes_by_itself_is_no_fault() {
        let mut lines = WHOLE_WAY.to_vec();
        lines.insert(1, "Tenir has not read it yet in #1: Hugging Face gave no answer about `Qwen/Qwen3-1.7B` that Tenir can use");
        let at = lines
            .iter()
            .position(|l| l.contains("3.1 of 4.0"))
            .expect("a line");
        lines.splice(at..at, [
            "placed on lab: its files are not all there: Hugging Face gave no answer about `Qwen/Qwen3-1.7B` that Tenir can use (the hub answered 503). Tenir fetches again within 10 minutes",
            "placed on lab: the fetch of its files is starting",
        ]);
        let words = read(&lines);
        assert!(words.wrong().is_empty(), "{:#?}", words.wrong());
        assert!(words.fetched_again() && !read(&WHOLE_WAY).fetched_again());

        let mut words = read(&WHOLE_WAY[..12]);
        assert_eq!(
            words.hear("placed on lab: the fetch of its files is starting", true),
            Some(Told::Passes)
        );
        assert_eq!(
            words.hear(
                "placed on lab: its files are being fetched, 3.2 of 4.0 GB so far",
                false
            ),
            Some(Told::OfItsState)
        );
        assert_eq!(
            words.hear("placed on lab: its files are not all there: a try of the fetch ended without saying why. The next try starts by itself", false),
            Some(Told::Wrong)
        );
    }

    #[test]
    fn a_line_is_of_a_state_by_its_own_sentence_or_by_any() {
        let far = "placed on lab: its files are being fetched, 0.4 of 4.0 GB so far";
        let near = "placed on lab: its files are being fetched";
        assert!(is_of(State::Fetching, false, far) && !is_of(State::Fetching, false, near));
        assert!(is_of(State::Fetching, true, near));
        assert!(!is_of(State::Fetching, true, WHOLE_WAY[22]));
        for stopped in ["", ", as growth decided"] {
            let line = format!("placed on lab: its server is stopped{stopped}, and holds no GPU");
            assert!(is_of(State::Stopped, false, &line), "{line}");
        }
    }

    #[test]
    fn the_whole_way_reads_as_it_should() {
        let words = read(&WHOLE_WAY);
        assert!(words.wrong().is_empty(), "{:#?}", words.wrong());
        assert!(words.reached(State::Gone));
        assert_eq!(words.told().len(), WHOLE_WAY.len());
        assert_eq!(words.now(), WHOLE_WAY[22]);
    }

    /// What the door's pods have is for ops, and only once it lasts.
    #[test]
    fn a_wait_for_the_door_is_told_in_plain_words() {
        for (state, line) in [(State::BeingProven, 15), (State::Opens, 18)] {
            let line = WHOLE_WAY[line];
            assert!(is_of(state, true, line), "{line}");
            let (says, _) = line
                .split_once(". That takes")
                .expect("the door's sentence");
            for then in [
                ": 2 of the 2 pods behind Service tenir-models/door-status's port 8090 do not hold the routes of the record's head, 0b2b8910: door-7cd5-g67q7 (10.244.0.28:8090/routes/0b2b8910) answered 404",
                ". That takes longer than it should, and ops look at the door, at `door-7cd5-g67q7`",
            ] {
                assert!(!is_of(state, true, &format!("{says}{then}")), "{then}");
            }
        }
    }

    #[test]
    fn a_state_that_nobody_was_told_of_is_named() {
        let without: Vec<&str> = WHOLE_WAY
            .iter()
            .copied()
            .filter(|line| !line.contains("so far"))
            .collect();
        let [missing] = &read(&without).wrong()[..] else {
            panic!("one state is missing");
        };
        assert!(missing.contains("Fetching"), "{missing}");
        assert!(!read(&without[..9]).reached(State::Fetching));
    }

    #[test]
    fn a_step_back_and_a_sentence_that_says_nothing_are_named() {
        let mut lines = WHOLE_WAY.to_vec();
        lines.insert(14, "placed on lab: the fetch of its files is starting");
        lines.insert(4, "accepted: working on it");
        let wrong = read(&lines).wrong();
        assert_eq!(wrong.len(), 2, "{wrong:#?}");
        assert!(wrong[0].contains("\"accepted: working on it\""));
        assert!(
            wrong[1].contains("went back to FetchStarts"),
            "{}",
            wrong[1]
        );
    }

    /// The sentences that the keeper's own tests keep of a server that is not
    /// ready, or not there.
    fn kept(of: &str) -> Vec<String> {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crates/tenir-keeper/tests/snapshots/model_server__"
        );
        let file = std::fs::read_to_string(format!("{dir}{of}.snap")).expect("the snapshot");
        let lines = file.lines().filter(|l| l.starts_with("placed on lab: "));
        let lines: Vec<String> = lines.map(str::to_owned).collect();
        assert!(!lines.is_empty(), "{of}");
        lines
    }

    #[test]
    fn a_server_that_is_not_ready_is_on_its_way_and_a_stopped_one_is_not() {
        for of in [
            "each_cause_says_whose_turn_it_is",
            "a_server_that_fetches_its_files_says_so",
        ] {
            for line in kept(of) {
                assert!(is_of(State::ServerStarts, true, &line), "{line}");
            }
        }
        for of in [
            "only_a_server_that_cannot_come_up_is_stopped",
            "a_server_that_does_not_come_up_is_stopped_and_its_team_asked_once",
            "a_model_that_its_server_does_not_know_waits_for_another_server",
        ] {
            for line in kept(of) {
                let mut words = read(&WHOLE_WAY[..15]);
                assert_eq!(words.hear(&line, false), Some(Told::Wrong), "{line}");
                let wrong = words.wrong();
                assert!(wrong[0].contains("did not come up"), "{}", wrong[0]);
            }
        }
    }

    /// The sentences that the keeper's own tests keep of a proof, one after
    /// the other as a team reads them.
    fn kept_of_a_proof(of: &str) -> Vec<String> {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crates/tenir-keeper/tests/snapshots/prove_model__"
        );
        let file = std::fs::read_to_string(format!("{dir}{of}.snap")).expect("the snapshot");
        // Where the numbers are kept too, a line starts with the state.
        let said = |line: &str| {
            let states = [("Kept: ", "kept"), ("Unmet: ", "unmet")];
            let (state, line) = states
                .iter()
                .find_map(|(s, state)| Some((*state, line.strip_prefix(s)?)))
                .unwrap_or(("", line));
            let told = ["placed on ", "serves its ", "it is open "];
            told.iter()
                .any(|s| line.starts_with(s))
                .then(|| as_told(state, line))
        };
        file.lines().filter_map(said).collect()
    }

    #[test]
    fn a_proof_is_read_part_by_part_and_then_the_model_is_kept() {
        let mut words = read(&WHOLE_WAY[..15]);
        for line in kept_of_a_proof("a_model_is_proven_and_opened_once") {
            assert_eq!(words.hear(&line, false), Some(Told::OfItsState), "{line}");
        }
        assert!(!words.reached(State::Kept), "nobody has looked yet");
        for line in kept_of_a_proof("a_model_is_kept_by_what_its_callers_get") {
            assert_ne!(words.hear(&line, false), Some(Told::Wrong), "{line}");
        }
        assert!(words.reached(State::Kept) && !words.reached(State::Leaving));
        assert!(words.said.contains(&State::Serves));
        let parts = [Some("chat"), Some("batch"), None];
        for (n, class) in parts.into_iter().enumerate() {
            assert!(words.was_read(&part_of_the_proof(class, n + 1, 3)), "{n}");
        }
        assert!(!words.was_read(&part_of_the_proof(Some("batch"), 1, 3)));
    }

    /// A keeper that starts again has not looked, and one without Prometheus
    /// cannot see. Neither is a step back, and a promise that is missed is no
    /// sentence of this way.
    #[test]
    fn a_kept_model_may_be_looked_at_again_but_misses_nothing() {
        let (unlooked, kept) = (WHOLE_WAY[19], WHOLE_WAY[20]);
        let mut words = read(&WHOLE_WAY[..20]);
        assert!(words.reached(State::Serves) && !words.reached(State::Kept));
        for line in [kept, unlooked, kept] {
            assert_eq!(words.hear(line, false), Some(Told::OfItsState), "{line}");
        }
        assert!(words.reached(State::Kept));
        let missed = kept_of_a_proof("a_promise_that_is_not_kept_is_asked_about_once");
        let away = kept_of_a_proof("a_server_that_is_away_is_no_promise_that_was_missed");
        let goes = kept_of_a_proof("a_model_whose_pods_keep_going_away_is_for_ops");
        assert!(goes.iter().all(|line| fails(line).is_some()), "{goes:?}");
        for (lines, whys) in [
            (missed, &["promised"][..]),
            (away, &["does not answer", "a pod of the model"]),
            (goes, &["a pod of the model"]),
        ] {
            let wrong: Vec<&String> = lines.iter().filter(|l| fails(l).is_some()).collect();
            assert!(!wrong.is_empty(), "{lines:?}");
            for line in wrong {
                // Two in a row can be the same but for their times.
                words.hear(WHOLE_WAY[20], false);
                assert_eq!(words.hear(line, false), Some(Told::Wrong), "{line}");
                let said = words.wrong.last().expect("a wrong");
                assert!(whys.iter().any(|why| said.contains(why)), "{said}");
                assert!(said.contains(line), "{said}");
            }
        }
    }

    /// Every sentence of a model that serves, as the keeper's own tests keep
    /// them, is known here: as one of a model that is kept, or as what ends the
    /// scenario.
    #[test]
    fn each_sentence_of_a_model_that_serves_is_known() {
        let life = include_str!(
            "../../../../crates/tenir-keeper/src/model/proving/snapshots/tenir_keeper__model__proving__life__the_life_of_a_model.snap"
        );
        let (mut fine, mut wrong) = (0, 0);
        for line in life
            .lines()
            .filter(|line| line.contains("serves its callers on lab"))
        {
            let line = match line.strip_prefix("unmet: ") {
                Some(line) => as_told("unmet", line),
                None => line.to_owned(),
            };
            let mut words = read(&WHOLE_WAY[..21]);
            let told = words.hear(&line, false);
            if fails(&line).is_some() {
                assert_eq!(told, Some(Told::Wrong), "{line}");
                wrong += 1;
            } else {
                assert_eq!(told, Some(Told::OfItsState), "{line}");
                fine += 1;
            }
        }
        assert!(fine > 15 && wrong > 8, "{fine} and {wrong}");
    }

    #[test]
    fn a_model_that_is_stopped_after_its_proof_went_wrong() {
        let lines =
            kept_of_a_proof("a_model_that_misses_its_promise_is_stopped_and_its_team_asked_once");
        let [misses, stopped, ..] = &lines[..] else {
            panic!("{lines:?}");
        };
        for line in [misses, stopped] {
            let mut words = read(&WHOLE_WAY[..17]);
            assert_eq!(words.hear(line, false), Some(Told::Wrong), "{line}");
            assert!(!words.reached(State::Opens));
            let wrong = words.wrong();
            assert!(wrong[0].contains("was stopped"), "{}", wrong[0]);
        }
    }

    #[test]
    fn a_star_stands_for_something() {
        assert!(fits("in #*; b", "in #12; b"));
        assert!(!fits("in #*; b", "in #; b"));
        assert!(fits("(*)*", "(a, b), in #4"));
        assert!(fits("(*)*", "(a)"));
        assert!(!fits("a", "a b"));
        assert!(fits("* of * so far", "0.0 of 4.0 GB so far"));
        assert!(!fits("* of * so far", "0.0 of 4.0 GB"));
    }
}
