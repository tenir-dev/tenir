// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! JSON Patch (RFC 6902) on one object: add, remove and replace, at JSON
//! pointers (RFC 6901).

use serde_json::{Map, Value};
use tenir_record::patch::{Op, PatchOp};

/// Applies the operations in order. On an error the object keeps the
/// operations before it.
pub(super) fn apply(object: &mut Map<String, Value>, ops: &[PatchOp]) -> Result<(), String> {
    let mut root = Value::Object(std::mem::take(object));
    let result = ops.iter().enumerate().try_for_each(|(i, op)| {
        one(&mut root, op).map_err(|e| format!("patch[{i}]: {}: {e}", op.path))
    });
    if let Value::Object(patched) = root {
        *object = patched;
    }
    result
}

fn one(root: &mut Value, op: &PatchOp) -> Result<(), String> {
    let tokens = tokens(&op.path)?;
    let (last, parents) = tokens
        .split_last()
        .ok_or("the pointer names the whole object")?;
    let mut parent = root;
    for token in parents {
        parent = child(parent, token)?;
    }
    let value = || op.value.clone().unwrap_or(Value::Null);
    match (op.op, parent) {
        (Op::Add, Value::Object(members)) => {
            members.insert(last.clone(), value());
        }
        (Op::Add, Value::Array(items)) => {
            let at = if last == "-" {
                items.len()
            } else {
                index(last, items.len() + 1)?
            };
            items.insert(at, value());
        }
        (Op::Replace, Value::Object(members)) => {
            *members.get_mut(last).ok_or("no such member")? = value();
        }
        (Op::Replace, Value::Array(items)) => {
            let at = index(last, items.len())?;
            items[at] = value();
        }
        (Op::Remove, Value::Object(members)) => {
            members.remove(last).ok_or("no such member")?;
        }
        (Op::Remove, Value::Array(items)) => {
            let at = index(last, items.len())?;
            items.remove(at);
        }
        _ => return Err("the parent is neither an object nor a list".into()),
    }
    Ok(())
}

fn tokens(pointer: &str) -> Result<Vec<String>, String> {
    let rest = pointer.strip_prefix('/').ok_or("a pointer starts with /")?;
    Ok(rest
        .split('/')
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn child<'v>(value: &'v mut Value, token: &str) -> Result<&'v mut Value, String> {
    match value {
        Value::Object(members) => members
            .get_mut(token)
            .ok_or_else(|| format!("no member {token}")),
        Value::Array(items) => {
            let at = index(token, items.len())?;
            Ok(&mut items[at])
        }
        _ => Err(format!(
            "{token} is below a value that is neither an object nor a list"
        )),
    }
}

/// A list index below `bound`, without leading zeros.
fn index(token: &str, bound: usize) -> Result<usize, String> {
    let valid =
        token == "0" || (!token.starts_with('0') && token.bytes().all(|b| b.is_ascii_digit()));
    match token.parse::<usize>() {
        Ok(at) if valid && at < bound => Ok(at),
        _ => Err(format!("{token} is not an index of the list")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn op(op: Op, path: &str, value: Option<Value>) -> PatchOp {
        PatchOp {
            op,
            path: path.into(),
            value,
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(m) => m,
            _ => unreachable!(),
        }
    }

    #[test]
    fn adds_replaces_and_removes() {
        let mut o = object(
            json!({ "spec": { "replicas": 1, "args": ["a", "c"] }, "metadata": { "a/b": 1 } }),
        );
        apply(
            &mut o,
            &[
                op(Op::Replace, "/spec/replicas", Some(json!(3))),
                op(Op::Add, "/spec/args/1", Some(json!("b"))),
                op(Op::Add, "/spec/args/-", Some(json!("d"))),
                op(Op::Remove, "/metadata/a~1b", None),
                op(Op::Add, "/spec/paused", Some(json!(true))),
            ],
        )
        .unwrap();
        assert_eq!(
            Value::Object(o),
            json!({ "spec": { "replicas": 3, "args": ["a", "b", "c", "d"], "paused": true }, "metadata": {} })
        );
    }

    #[test]
    fn a_missing_path_is_an_error_that_names_the_operation() {
        let mut o = object(json!({ "spec": { "args": ["a"] } }));
        assert_eq!(
            apply(&mut o, &[op(Op::Replace, "/spec/replicas", Some(json!(1)))]).unwrap_err(),
            "patch[0]: /spec/replicas: no such member"
        );
        assert_eq!(
            apply(&mut o, &[op(Op::Remove, "/spec/args/01", None)]).unwrap_err(),
            "patch[0]: /spec/args/01: 01 is not an index of the list"
        );
        assert_eq!(
            apply(&mut o, &[op(Op::Add, "/status/x", Some(json!(1)))]).unwrap_err(),
            "patch[0]: /status/x: no member status"
        );
    }
}
