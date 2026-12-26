// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What did not move: the objects and pods of two looks, compared by name.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// What is not in both looks as it was in the first, by its name after `what`.
pub fn changed<T: PartialEq + std::fmt::Debug>(
    what: &str,
    before: &BTreeMap<String, T>,
    now: &BTreeMap<String, T>,
) -> Vec<String> {
    let names: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
    let names = names.into_iter();
    names
        .filter_map(|name| match (before.get(name), now.get(name)) {
            (Some(was), Some(is)) if was == is => None,
            (None, Some(_)) => Some(format!("{what}{name} is new")),
            (Some(_), None) => Some(format!("{what}{name} is gone")),
            (was, is) => Some(format!("{what}{name} was {was:?} and is {is:?}")),
        })
        .collect()
}

/// Each object by its kind and name, with what changes when somebody makes it
/// anew or asks something else of it. Of a ConfigMap that is its data: others
/// than Tenir keep notes of their own there, in the namespaces of Kubernetes
/// and of the operators, and those are left out.
pub fn objects_of(list: &Value) -> BTreeMap<String, String> {
    let ours = |namespace: &str| namespace.starts_with("tenir-models");
    let items = list["items"].as_array().into_iter().flatten();
    items
        .filter_map(|object| {
            let word = |field: &str| object["metadata"][field].as_str().unwrap_or_default();
            let kind = object["kind"].as_str()?;
            let mut is = format!("{} {}", word("uid"), object["metadata"]["generation"]);
            if kind == "ConfigMap" {
                if !ours(word("namespace")) {
                    return None;
                }
                is = format!("{is} {}", object["data"]);
            }
            let name = format!("{kind} {}/{}", word("namespace"), word("name"));
            Some((name, is))
        })
        .collect()
}
