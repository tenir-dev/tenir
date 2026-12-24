// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The blanks that are left of the lines that Tenir gave to paste. A file
//! with one does not read as a workload, so they are found in its YAML, and
//! named in the words of the question.

use serde_json::Value;

/// A field that is written, and has no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blank {
    /// Such as `traffic.chat.shape.prompt`.
    pub field: String,
    /// What it holds, as the question says it, or why it goes.
    pub what: &'static str,
    /// It is to be taken out, and not to be filled in.
    pub out: bool,
}

/// Why an `slo` with blanks goes.
const SHEDDABLE: &str = "since `sheddable: true` stands in its place";

const WHAT_CALLS: &str = "what its calls look like and what they are promised";
const SHAPE: [(&str, &str); 5] = [
    ("prompt", "tokens in the prompt"),
    ("output", "tokens in the answer"),
    (
        "sharedPrefix",
        "how many tokens at the start of the prompt are the same in every call",
    ),
    ("turns", "how many turns the conversation has"),
    ("gap", "how long is between its turns"),
];
const SLO: [(&str, &str); 3] = [
    ("ttft", "the longest wait for the first token"),
    ("tpot", "the longest wait for each token after it"),
    ("goodput", "how many of the calls get both"),
];

fn document(text: &str) -> Option<Value> {
    serde_saphyr::from_str(text).ok()
}

/// The blanks of a model's file, in the order of the question.
pub fn blanks(text: &str) -> Vec<Blank> {
    let mut found = Vec::new();
    let Some(doc) = document(text) else {
        return found;
    };
    let mut push = |field: String, what| {
        let out = what == SHEDDABLE;
        found.push(Blank { field, what, out });
    };
    let empty = |of: &Value, key: &str| of.get(key).is_some_and(Value::is_null);
    let callers = &doc["serve"]["callers"];
    let left_out = callers
        .as_array()
        .is_some_and(|list| list.iter().any(Value::is_null));
    if empty(&doc, "serve") || empty(&doc["serve"], "callers") || left_out {
        push("serve.callers".to_owned(), "who may call it");
    }
    if empty(&doc, "traffic") {
        push("traffic".to_owned(), WHAT_CALLS);
    }
    for (class, of) in doc["traffic"].as_object().into_iter().flatten() {
        if of.is_null() {
            push(format!("traffic.{class}"), WHAT_CALLS);
        }
        for (part, fields) in [("shape", &SHAPE[..]), ("slo", &SLO[..])] {
            // A whole part left blank lacks each field that it must have.
            let whole = empty(of, part);
            let needed = if part == "shape" { 2 } else { fields.len() };
            let blank = whole || fields.iter().any(|(field, _)| empty(&of[part], field));
            if part == "slo" && blank && of["sheddable"] == true {
                push(format!("traffic.{class}.slo"), SHEDDABLE);
                continue;
            }
            for (n, (field, what)) in fields.iter().enumerate() {
                if (whole && n < needed) || empty(&of[part], field) {
                    push(format!("traffic.{class}.{part}.{field}"), what);
                }
            }
        }
    }
    found
}
