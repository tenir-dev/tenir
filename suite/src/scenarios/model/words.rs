// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What `tenir status` tells a team of its model on its way, held to what the
//! team should read: each state in its own words, in order, none left out.
//!
//! The words are the product's, as its own test keeps them
//! (`crates/tenir-keeper/tests/snapshots/place_model__*.snap`), so a sentence
//! that changes there changes here too.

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
    Leaving,
    Gone,
}

/// The model waits for another change of Tenir's, while what models run on is
/// put in place or once it is there.
const AFTER_ANOTHER: &str = "accepted: Tenir places it on lab after *";

/// Each state with the sentence that has to be read of it, then others that
/// may be read of it too: a moment before, or for a reason that they give. A
/// `*` stands for what differs from run to run.
const WORDS: [(State, &str, &[&str]); 10] = [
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
        ],
    ),
    (
        State::BeingProven,
        "placed on lab: its server is ready, and nobody may call it before it is proven",
        &[],
    ),
    (
        State::Leaving,
        "no longer accepted: Tenir is taking it off lab in #*",
        &[
            "no longer accepted: Tenir is taking it off lab",
            "no longer accepted: Tenir takes it off lab once the fetch of its files has stopped",
            "no longer accepted: Tenir takes it off lab after *",
        ],
    ),
    (State::Gone, "its file is gone from the record", &[]),
];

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
}

impl Words {
    /// Takes in what the status says now. Gives it back when it says something
    /// new.
    pub fn hear(&mut self, line: &str) -> Option<String> {
        let at = Instant::now();
        self.last = Some(at);
        if self.heard.last().is_some_and(|last| last.line == line) {
            return None;
        }
        self.heard.push(Heard {
            line: line.to_owned(),
            at,
        });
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
            (Some((state, own, _)), _) => {
                self.now = Some(*state);
                if fits(own, line) && !self.said.contains(state) {
                    self.said.push(*state);
                }
            }
            (None, Some((state, ..))) => self.wrong.push(format!(
                "after {:?} it went back to {state:?}: \"{line}\"",
                self.now
            )),
            (None, None) => self.wrong.push(format!(
                "a team would not know what this says, or the suite does not: \"{line}\""
            )),
        }
        Some(line.to_owned())
    }

    /// Whether the sentence of `state` was read, or that of a later one.
    pub fn reached(&self, state: State) -> bool {
        self.said.iter().any(|said| *said >= state)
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
            .filter(|(state, ..)| !self.said.contains(state))
            .map(|(state, own, _)| format!("nobody was told of {state:?}: \"{own}\""));
        self.wrong.iter().cloned().chain(missing).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE_WAY: [&str; 18] = [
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
        "placed on lab: its server is ready, and nobody may call it before it is proven",
        "no longer accepted: Tenir is taking it off lab in #8",
        "its file is gone from the record",
    ];

    fn read(lines: &[&str]) -> Words {
        let mut words = Words::default();
        for line in lines {
            words.hear(line);
        }
        words
    }

    #[test]
    fn the_whole_way_reads_as_it_should() {
        let words = read(&WHOLE_WAY);
        assert!(words.wrong().is_empty(), "{:#?}", words.wrong());
        assert!(words.reached(State::Gone));
        assert_eq!(words.told().len(), WHOLE_WAY.len());
        assert_eq!(words.now(), WHOLE_WAY[17]);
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
