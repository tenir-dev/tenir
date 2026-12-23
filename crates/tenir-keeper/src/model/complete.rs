// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The workload file of a declared model with what Tenir fills in: the
//! commit, the name its callers send, the GPUs it may hold, and how many
//! runs of its scenarios must pass. All the rest is the team's, and stays as
//! they wrote it, comments included, wherever their text can take what is
//! filled in. Where it cannot, the card says that the file was written anew.

use tenir_record::parse::from_yaml;
use tenir_record::values::{ModelSource, WorkloadRef};
use tenir_record::workload::Workload;

use super::size::Choice;
use crate::draft;

/// What is filled in where the team wrote no GPUs.
pub const GPUS: &str = "the GPUs it may hold";
const HEADER: &str = "# Completed by Tenir from the model's files. Change what you know better; what you write stays.";
/// The same, of a file that does not hold the text the team wrote.
const ANEW: &str =
    "# Written by Tenir from your file and the model's files. Change what you know better.";
/// How the first line of a file begins that `tenir declare` wrote.
const DECLARED: &str = "# Declared with tenir declare.";
/// How each of Tenir's marks begins: none may be in a file that a card
/// carries.
const OURS: &str = "<!-- tenir:";

/// What the completed file keeps of the text that the team wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// All of it: nothing was missing.
    Whole,
    /// All of it, beside what Tenir filled in.
    Beside,
    /// What it says and not how, and none of its comments, if it had some.
    Anew { comments: bool },
}

/// The completed file, and what Tenir filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completed {
    pub workload: Workload,
    pub text: String,
    /// In a few words each, such as `the commit`.
    pub filled: Vec<&'static str>,
    pub kept: Kept,
    pub ends: Ends,
}

/// What changes at the ends of the lines that the team wrote: a card carries
/// only lines that end in LF, the last one too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ends {
    /// They ended in CRLF.
    pub crlf: bool,
    /// The last one had no end.
    pub last: bool,
}

/// Completes `declared`, the file of `workload` that reads as `text`, with
/// the commit of its checkpoint and the GPUs of `choice`.
pub fn complete(
    workload: &WorkloadRef,
    declared: &Workload,
    text: &str,
    scenarios: usize,
    commit: &str,
    choice: &Choice,
) -> Result<Completed, String> {
    let mut whole = declared.clone();
    let mut filled = Vec::new();
    let mut added = Vec::new();
    let Some(model) = &mut whole.model else {
        return Err(format!("{workload} is not a model"));
    };
    let before = model.source.as_str().to_owned();
    if model.source.unpinned().is_some() {
        let repository = match model.source.revision() {
            Some(revision) => before
                .strip_suffix(revision)
                .and_then(|s| s.strip_suffix(':'))
                .unwrap_or(&before),
            None => &before,
        };
        model.source = ModelSource::parse(&format!("{repository}:{commit}"))?;
        filled.push("the commit");
    }
    let after = model.source.as_str().to_owned();
    let mut name = None;
    if model.name.is_none() {
        model.name = Some(workload.name.clone());
        name = model.name.clone();
        filled.push("the name its callers send");
    }
    if model.gpus.is_empty() {
        model.gpus = [(choice.gpu.clone(), choice.hold)].into();
        added.push(format!(
            "allocation: {{ gpus: {{ {}: {} }} }}",
            choice.gpu, choice.hold
        ));
        filled.push(GPUS);
    }
    if scenarios > 0 && whole.pass.is_none() {
        draft::pass_for(&mut whole, scenarios, &draft::Labelled::default());
        if let Some(pass) = &whole.pass {
            added.push(format!("pass: {pass}"));
        }
        filled.push("how many runs of a scenario must pass");
    }

    // What a card can carry, and gives back as it was.
    let can_carry = |text: &str| !text.contains(OURS) && !text.contains('\r');
    let mut theirs = text.replace("\r\n", "\n");
    let mut ends = Ends {
        crlf: theirs != text,
        last: !theirs.ends_with('\n'),
    };
    if ends.last {
        theirs.push('\n');
    }
    if filled.is_empty() && can_carry(&theirs) {
        return Ok(Completed {
            workload: whole,
            kept: Kept::Whole,
            text: theirs,
            filled,
            ends,
        });
    }
    // What Tenir adds below it ends the last line anyway.
    ends.last &= added.is_empty();
    let edited = edit(
        &theirs,
        &before,
        &after,
        name.map(|n| n.to_string()),
        &added,
    );
    // The team's text is kept only while it says what is meant, whatever
    // way they wrote it.
    let edited = edited.filter(|text| {
        can_carry(text) && from_yaml::<Workload>(text).is_ok_and(|read| read == whole)
    });
    let (text, kept) = match edited {
        Some(text) => (text, Kept::Beside),
        None => {
            let body = serde_saphyr::to_string(&whole).map_err(|e| e.to_string())?;
            let comments = theirs
                .lines()
                .filter(|l| !l.starts_with(DECLARED))
                .any(|l| l.starts_with('#') || l.contains(" #"));
            (format!("{ANEW}\n{body}"), Kept::Anew { comments })
        }
    };
    Ok(Completed {
        workload: whole,
        text,
        filled,
        kept,
        ends,
    })
}

/// The team's text with these changes, when it is written in a way that
/// takes them: `source:` with its value on one line, by itself or between
/// braces. Whoever asks reads it back.
fn edit(
    text: &str,
    before: &str,
    after: &str,
    name: Option<String>,
    added: &[String],
) -> Option<String> {
    let mut out = String::new();
    let mut placed = false;
    for (n, line) in text.lines().enumerate() {
        if n == 0 && line.starts_with(DECLARED) {
            out.push_str(HEADER);
            out.push('\n');
            continue;
        }
        let value = line
            .find("source:")
            .filter(|_| !placed && !line.trim_start().starts_with('#'))
            .and_then(|key| Some((key, key + line[key..].find(before)?)));
        if let Some((key, at)) = value {
            placed = true;
            let (start, rest) = (&line[..at], &line[at + before.len()..]);
            let alone = line[..key].trim().is_empty();
            let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
            let (quote, rest) = rest.split_at(quote.map_or(0, char::len_utf8));
            out.push_str(&format!("{start}{after}{quote}"));
            match &name {
                Some(name) if alone => {
                    out.push_str(&format!("{rest}\n{}name: {name}\n", &line[..key]));
                }
                Some(name) => out.push_str(&format!(", name: {name}{rest}\n")),
                None => out.push_str(&format!("{rest}\n")),
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    for line in added {
        out.push_str(line);
        out.push('\n');
    }
    placed.then_some(out)
}
