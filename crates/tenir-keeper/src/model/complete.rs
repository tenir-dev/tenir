// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The workload file of a declared model with what Tenir fills in: the
//! commit, the name its callers send, the GPUs it may hold, and how many
//! runs of its scenarios must pass. All the rest is the team's, and stays as
//! they wrote it, comments included.

use tenir_record::parse::from_yaml;
use tenir_record::values::{ModelSource, WorkloadRef};
use tenir_record::workload::Workload;

use super::size::Choice;
use crate::draft;

const HEADER: &str = "# Completed by Tenir from the model's files. Change what you know better; what you write stays.";

/// The completed file, and what Tenir filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completed {
    pub workload: Workload,
    pub text: String,
    /// In a few words each, such as `the commit`.
    pub filled: Vec<&'static str>,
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
        filled.push("the GPUs it may hold");
    }
    if scenarios > 0 && whole.pass.is_none() {
        draft::pass_for(&mut whole, scenarios, &draft::Labelled::default());
        if let Some(pass) = &whole.pass {
            added.push(format!("pass: {pass}"));
        }
        filled.push("how many runs of a scenario must pass");
    }

    let edited = edit(text, &before, &after, name.map(|n| n.to_string()), &added);
    // The team's text is kept only while it says what is meant, whatever
    // way they wrote it.
    let text = edited
        .filter(|text| {
            from_yaml::<Workload>(text).is_ok_and(|read| read == whole)
                && !text.contains("<!-- tenir:")
                && !text.contains('\r')
        })
        .unwrap_or_else(|| {
            let body = serde_saphyr::to_string(&whole).unwrap_or_default();
            format!("{HEADER}\n{body}")
        });
    Ok(Completed {
        workload: whole,
        text,
        filled,
    })
}

/// The team's text with these changes, when it is written the way they need:
/// `source:` on a line of its own.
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
        if n == 0 && line.starts_with("# Declared with tenir declare.") {
            out.push_str(HEADER);
            out.push('\n');
            continue;
        }
        let key = line.trim_start();
        if !placed && key.starts_with("source:") && key.contains(before) {
            let indent = &line[..line.len() - key.len()];
            out.push_str(&line.replacen(before, after, 1));
            out.push('\n');
            if let Some(name) = &name {
                out.push_str(&format!("{indent}name: {name}\n"));
            }
            placed = true;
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
