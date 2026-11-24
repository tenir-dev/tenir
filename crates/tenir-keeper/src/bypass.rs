// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A generated file on the main branch that is not what its sources render
//! to: someone changed it outside the gate. The keeper opens one decision for
//! ops: adopt the edit as a local patch, which then renders it, or revert it
//! by rendering the file from its sources again.

use serde_json::Value;
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption};
use tenir_record::patch::{LocalPatch, Op, PatchOp};
use tenir_record::values::Timestamp;
use tenir_record::{Name, Version};

/// The cause of the decision about a file.
pub fn cause(path: &str) -> String {
    format!("generated/{path}")
}

/// The decision about a generated file that was edited outside the gate.
pub fn decision(cluster: &Name, path: &str, why: &str, at: Timestamp) -> Decision {
    let option = |id: &str, summary: &str, cost: &str| DecisionOption {
        id: Name::new(id).unwrap_or_else(|e| unreachable!("{e}")),
        summary: summary.into(),
        cost: cost.into(),
    };
    Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Ops,
        cause: cause(path),
        about: None,
        question: format!(
            "{path} on main is not what its sources render to ({why}): it was changed outside the gate."
        ),
        options: vec![
            option(
                "adopt",
                "Keep the edit, as a local patch that renders it.",
                "Every later render keeps it; ops approve the patch.",
            ),
            option(
                "revert",
                "Render the file from its sources again.",
                "The edit is lost.",
            ),
        ],
        fallback: "Tenir leaves the file as it is and goes on.".into(),
        opened_at: at,
        answer: None,
        withdrawn: None,
    }
}

/// JSON Patch operations that make `from` into `to`.
pub fn diff(path: &str, from: &Value, to: &Value, ops: &mut Vec<PatchOp>) {
    let escape = |key: &str| key.replace('~', "~0").replace('/', "~1");
    match (from, to) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, old) in a {
                let at = format!("{path}/{}", escape(key));
                match b.get(key) {
                    Some(new) => diff(&at, old, new, ops),
                    None => ops.push(PatchOp {
                        op: Op::Remove,
                        path: at,
                        value: None,
                    }),
                }
            }
            for (key, new) in b.iter().filter(|(k, _)| !a.contains_key(*k)) {
                ops.push(PatchOp {
                    op: Op::Add,
                    path: format!("{path}/{}", escape(key)),
                    value: Some(new.clone()),
                });
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (old, new)) in a.iter().zip(b).enumerate() {
                diff(&format!("{path}/{i}"), old, new, ops);
            }
        }
        _ if from != to => ops.push(PatchOp {
            op: Op::Replace,
            path: path.into(),
            value: Some(to.clone()),
        }),
        _ => {}
    }
}

/// The local patches that make the rendered file into the edited one, one
/// for each object that differs, as `(<file under patches/>, patch)`.
pub fn patches(
    component: &str,
    rendered: &str,
    edited: &str,
) -> Result<Vec<(String, LocalPatch)>, String> {
    let read = |text: &str| -> Result<Vec<Value>, String> {
        let docs: Vec<Value> = serde_saphyr::from_multiple(text).map_err(|e| e.to_string())?;
        Ok(docs.into_iter().filter(|d| !d.is_null()).collect())
    };
    let (rendered, edited) = (read(rendered)?, read(edited)?);
    let key = |d: &Value| {
        (
            d["kind"].as_str().unwrap_or_default().to_owned(),
            d["metadata"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let mut out = Vec::new();
    for new in &edited {
        let (kind, name) = key(new);
        let Some(old) = rendered
            .iter()
            .find(|d| key(d) == (kind.clone(), name.clone()))
        else {
            return Err(format!(
                "{kind} {name} is not one its sources render; a patch cannot add it"
            ));
        };
        let mut ops = Vec::new();
        diff("", old, new, &mut ops);
        if ops.is_empty() {
            continue;
        }
        out.push((
            format!("{component}-{}-{name}.yaml", kind.to_lowercase()),
            LocalPatch {
                target: format!("{component}/{kind}/{name}"),
                reason: Some("an edit on main outside the gate, which ops adopted".into()),
                patch: ops,
            },
        ));
    }
    if rendered.len() > edited.len() {
        return Err("an object its sources render was removed; a patch cannot remove it".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_becomes_the_patch_that_renders_it() {
        let rendered = "apiVersion: apps/v1\nkind: Deployment\nmetadata: { name: ax-server, namespace: ax-system }\nspec:\n  replicas: 1\n  template: { spec: { containers: [{ name: server, image: ax:1 }] } }\n";
        let edited = "apiVersion: apps/v1\nkind: Deployment\nmetadata: { name: ax-server, namespace: ax-system, labels: { team: ops } }\nspec:\n  replicas: 2\n  template: { spec: { containers: [{ name: server, image: ax:1 }] } }\n";
        let found = patches("ax", rendered, edited).unwrap();
        assert_eq!(found.len(), 1);
        let (file, patch) = &found[0];
        assert_eq!(file, "ax-deployment-ax-server.yaml");
        assert_eq!(patch.target, "ax/Deployment/ax-server");
        let ops: Vec<(String, Option<Value>)> = patch
            .patch
            .iter()
            .map(|o| (o.path.clone(), o.value.clone()))
            .collect();
        assert_eq!(
            ops,
            [
                (
                    "/metadata/labels".to_owned(),
                    Some(serde_json::json!({ "team": "ops" }))
                ),
                ("/spec/replicas".to_owned(), Some(serde_json::json!(2))),
            ]
        );
        assert!(patches("ax", rendered, "kind: Secret\nmetadata: { name: extra }\n").is_err());
        let decision = decision(
            &Name::new("lab").unwrap(),
            "platform/lab/system/ax/server.yaml",
            "it differs",
            Timestamp::parse("2026-11-20T07:00:03Z").unwrap(),
        );
        assert_eq!(decision.owner, Crew::Ops);
        assert_eq!(
            decision.cause,
            "generated/platform/lab/system/ax/server.yaml"
        );
        assert!(!decision.fallback.is_empty());
    }
}
