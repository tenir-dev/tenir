// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The file of a model with other shapes, and all the rest as its team wrote it:
//! its order, its comments, the way that a map or a number is written.
//!
//! Each number is looked for as text, and what comes of putting another in its
//! place is read back. The one is taken that changes that one field and no
//! other. Where there is none, as where two classes share one shape by an
//! anchor, the file is not changed.

use serde_json::Value;
use tenir_record::Name;
use tenir_record::parse::{from_yaml, yaml_value};
use tenir_record::traffic::Shape;
use tenir_record::workload::Workload;

/// The fields of `shape` that numbers can change, each as it is written.
fn fields(shape: &Shape) -> [(&'static str, Option<String>); 3] {
    [
        ("prompt", Some(shape.prompt.to_string())),
        ("sharedPrefix", shape.shared_prefix.map(|n| n.to_string())),
        ("output", Some(shape.output.to_string())),
    ]
}

/// What the file writes of a field, without its quotes.
fn written(value: &Value) -> String {
    let text = value.as_str().map(str::to_owned);
    text.unwrap_or_else(|| value.to_string())
}

/// Where in `text` the field `key` has the value `was`.
fn places(text: &str, key: &str, was: &str) -> Vec<usize> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let after = |at: usize| {
        let rest = &text[at..];
        let rest = rest.trim_start_matches(['"', '\'']);
        let rest = rest.trim_start_matches([' ', '\t']).strip_prefix(':')?;
        let rest = rest.trim_start_matches([' ', '\t', '\r', '\n']);
        let rest = rest.trim_start_matches(['"', '\'']);
        let end = rest.strip_prefix(was)?;
        (!end.starts_with(is_word)).then_some(text.len() - rest.len())
    };
    let keys = text.match_indices(key);
    let keys = keys.filter(|(at, _)| !text[..*at].ends_with(is_word));
    keys.filter_map(|(at, _)| after(at + key.len())).collect()
}

/// `text` with `to` as the `key` of the shape of `class`, and nothing else
/// changed.
fn with(text: &str, class: &str, key: &str, was: &str, to: &str) -> Option<String> {
    let before = yaml_value(text).ok()?;
    let field = format!("/traffic/{class}/shape/{key}");
    places(text, key, was).into_iter().find_map(|at| {
        let next = format!("{}{to}{}", &text[..at], &text[at + was.len()..]);
        let mut read = yaml_value(&next).ok()?;
        let now = read.pointer_mut(&field)?;
        if written(now) != to {
            return None;
        }
        *now = before.pointer(&field)?.clone();
        (read == before).then_some(next)
    })
}

/// `text`, which says `now` of each class, with the shapes of `next`. Nothing
/// when it is written in a way that does not take them.
pub fn with_shapes(text: &str, next: &[(&Name, &Shape, &Shape)]) -> Option<String> {
    let mut text = text.to_owned();
    for (class, now, next) in next {
        for ((key, now), (_, next)) in fields(now).into_iter().zip(fields(next)) {
            if let (Some(now), Some(next)) = (now, next)
                && now != next
            {
                text = with(&text, class.as_str(), key, &now, &next)?;
            }
        }
    }
    let read: Workload = from_yaml(&text).ok()?;
    let traffic = &read.model?.traffic;
    let is = |(class, _, next): &(&Name, &Shape, &Shape)| {
        traffic.get(class.as_str()).map(|class| &class.shape) == Some(*next)
    };
    next.iter().all(is).then_some(text)
}
