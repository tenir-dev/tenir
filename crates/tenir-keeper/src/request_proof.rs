// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the proofs of an agent and of a service have in common: each sends
//! the requests of its scenarios, judges the answers, and leaves one line for
//! the keeper with a letter for each run of each scenario.
//!
//! Here is how an answer is judged ([`judge_answer`]), what the letters of a
//! scenario come to ([`share`]), and how the line is cut to what Kubernetes
//! keeps of it ([`fitted`]) and read back ([`last_line`]). How a request
//! reaches an agent's session is [`crate::agent_proof`]'s, and what a service
//! owes its callers is [`crate::service_proof`]'s.

use serde::Serialize;
use serde::de::DeserializeOwned;
use tenir_record::scenario::Method;

use crate::draft::shown_within;

/// The most bytes of a container's termination message that Kubernetes
/// keeps, where a proof's Job writes its line.
pub const TERMINATION_BYTES_MAX: usize = crate::agent_trial::TERMINATION_BYTES_MAX;

/// The most bytes of an answer's body that a Job keeps and matches a
/// scenario's pattern against.
pub const BODY_BYTES_MAX: usize = 64 << 10;

/// The longest line read as a proof's, in characters.
pub const LINE_CHARS_MAX: usize = 32 << 10;

/// The most runs of one scenario that are read from a line.
const RUNS_MAX: usize = 100;

/// What a scenario wants of an answer.
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'a> {
    pub status: u16,
    /// The expression that the body must match.
    pub pattern: Option<&'a str>,
    /// How long the whole answer may take, in milliseconds, where the time is
    /// part of what is promised.
    pub within_ms: Option<u64>,
}

/// What an answer came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judged {
    Passed,
    WrongStatus,
    NoMatch,
    /// All of it is as the scenario wants, and it took too long.
    Late,
    /// The scenario's pattern does not compile, which tells nothing of the
    /// answer: why.
    BadPattern(String),
}

/// How an answer of `status` with `body`, which took `took_ms` to its last
/// byte, is judged. What is wrong with the answer itself comes before how
/// long it took. Where the body goes `on` after what is given of it, only a
/// match that does not need the end of it counts.
pub fn judge_answer(wanted: Wanted<'_>, status: u16, body: &str, on: bool, took_ms: u64) -> Judged {
    if status != wanted.status {
        return Judged::WrongStatus;
    }
    if let Some(pattern) = wanted.pattern {
        match regex::RegexBuilder::new(pattern).multi_line(true).build() {
            Ok(re) if on && matches_before_the_end(&re, body) => {}
            Ok(re) if !on && re.is_match(body) => {}
            Ok(_) => return Judged::NoMatch,
            Err(e) => return Judged::BadPattern(e.to_string()),
        }
    }
    match wanted.within_ms {
        Some(within) if took_ms > within => Judged::Late,
        _ => Judged::Passed,
    }
}

/// Whether `re` matches in `text` before its end. A match that ends there may
/// need the end, as `total: 1$` does in the start of `total: 100`.
fn matches_before_the_end(re: &regex::Regex, text: &str) -> bool {
    // The first says yes to `a.*`, which a whole match carries to the end.
    re.shortest_match(text).is_some_and(|end| end < text.len())
        || re.find_iter(text).any(|m| m.end() < text.len())
}

/// How a request is said: its method and path.
pub fn request_words(method: Method, path: &str) -> String {
    format!("{} {}", method.as_str(), shown_within(path, 80))
}

/// The runs of one scenario, one letter for each in order: `p` passed, `f`
/// failed, `n` told nothing.
pub trait Runs {
    fn letters(&self) -> &str;

    fn count(&self, letter: char) -> u32 {
        self.letters().chars().filter(|c| *c == letter).count() as u32
    }

    fn passed(&self) -> u32 {
        self.count('p')
    }

    fn failed(&self) -> u32 {
        self.count('f')
    }

    /// The runs that told nothing.
    fn nothing(&self) -> u32 {
        self.count('n')
    }
}

/// The letters of a run in `text`, and nothing else of it.
pub fn letters_in(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, 'p' | 'f' | 'n'))
        .take(RUNS_MAX)
        .collect()
}

/// What one scenario's runs come to, against how many must pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share {
    Passed,
    Failed,
    /// Neither: with the runs that told nothing, it could still go either
    /// way.
    Undecided,
}

/// Whether a scenario of `runs` runs, `required` of which must pass, can no
/// longer pass, from the runs `seen` has so far: more of them failed than
/// the runs it may fail. The proof's Job runs no more of its runs then: the
/// scenario has failed whatever they would come to.
pub fn share_lost(seen: &impl Runs, runs: u32, required: u32) -> bool {
    seen.failed() > runs.saturating_sub(required)
}

/// Whether `seen`'s runs pass `required`: passed when that many passed,
/// failed when even every run that told nothing could not make up the
/// share, undecided otherwise.
pub fn share(seen: &impl Runs, required: u32) -> Share {
    if seen.passed() >= required {
        Share::Passed
    } else if seen.passed() + seen.nothing() < required {
        Share::Failed
    } else {
        Share::Undecided
    }
}

/// What a proof comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Every scenario passed its share, and nothing else that was checked
    /// failed.
    Kept,
    /// A scenario failed its share, or another check failed: why.
    Unmet(String),
    /// The proof decides nothing: too many runs told nothing for a scenario
    /// to pass or fail its share, or the Job's line could not be read. Why.
    TellsNothing(String),
}

/// What a proof comes to whose scenarios `failed` or stayed `undecided`, each
/// said in words: one that failed decides, whatever the others left open.
pub fn verdict_of(failed: &[String], undecided: &[String]) -> Verdict {
    if !failed.is_empty() {
        Verdict::Unmet(failed.join("; "))
    } else if !undecided.is_empty() {
        Verdict::TellsNothing(undecided.join("; "))
    } else {
        Verdict::Kept
    }
}

/// The line of `seen` after `prefix`.
pub fn line_of(prefix: &str, seen: &impl Serialize) -> String {
    format!(
        "{prefix}{}",
        serde_json::to_string(seen).unwrap_or_else(|e| unreachable!("a result is JSON: {e}"))
    )
}

/// The line of `seen` within [`TERMINATION_BYTES_MAX`], after as many of
/// `cuts` as it needs, in their order, or `None` when all of them are not
/// enough.
pub fn fitted<T: Serialize>(prefix: &str, seen: &mut T, cuts: &[fn(&mut T)]) -> Option<String> {
    let fits = |seen: &T| {
        let line = line_of(prefix, seen);
        (line.len() <= TERMINATION_BYTES_MAX).then_some(line)
    };
    if let Some(line) = fits(seen) {
        return Some(line);
    }
    cuts.iter().find_map(|cut| {
        cut(seen);
        fits(seen)
    })
}

/// The last line of `log` that reads as a result after `prefix`; bounded.
pub fn last_line<T: DeserializeOwned>(prefix: &str, log: &str) -> Option<T> {
    log.lines()
        .rev()
        .filter(|l| l.chars().count() <= LINE_CHARS_MAX)
        .find_map(|l| serde_json::from_str(l.trim().strip_prefix(prefix)?).ok())
}
