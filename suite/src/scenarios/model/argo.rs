// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether Argo CD applied the record, for a record with models and no tasks.

use std::time::Duration;

use serde_json::Value;

use crate::cluster::{Cluster, wait_until};

/// Argo CD's applications once what models need is in the record: that of the
/// tasks and agents too, which has nothing to apply in a record of models
/// alone, and is no fault there.
pub const APPLICATIONS: [&str; 4] = [
    "tenir-system",
    "tenir-serving",
    "tenir-models",
    "tenir-apps",
];

/// Waits until Argo CD holds each of `applications` at `revision`, applied
/// and healthy.
pub async fn settled(
    cluster: &Cluster,
    revision: &str,
    applications: &[&str],
    limit: Duration,
) -> anyhow::Result<()> {
    let what = format!("Argo CD settled at {}", &revision[..8.min(revision.len())]);
    wait_until(&what, limit, || async {
        let read = cluster
            .kubectl(&["-n", "argocd", "get", "applications", "-o", "json"])
            .and_then(|text| Ok(serde_json::from_str::<Value>(&text)?));
        Ok(match read {
            Ok(list) => settled_in(&list, revision, applications),
            Err(e) => Err(format!("{e:#}")),
        })
    })
    .await
}

/// What Argo CD holds against any application now: each error it shows on one,
/// in its own words.
pub fn errors(cluster: &Cluster) -> anyhow::Result<Vec<String>> {
    let list = cluster.kubectl(&["-n", "argocd", "get", "applications", "-o", "json"])?;
    Ok(errors_in(&serde_json::from_str(&list)?))
}

fn errors_in(list: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    for application in list["items"].as_array().into_iter().flatten() {
        let name = application["metadata"]["name"].as_str().unwrap_or("-");
        let conditions = application["status"]["conditions"].as_array();
        for condition in conditions.into_iter().flatten() {
            let word = |field: &str| condition[field].as_str().unwrap_or("-").to_owned();
            if word("type").ends_with("Error") {
                errors.push(format!("{name}: {}: {}", word("type"), word("message")));
            }
        }
    }
    errors
}

/// Whether the applications are settled, or what keeps them from it, in Argo
/// CD's own words.
fn settled_in(list: &Value, revision: &str, applications: &[&str]) -> Result<(), String> {
    let mut why = Vec::new();
    for name in applications {
        let Some(status) = list["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["metadata"]["name"] == *name)
            .map(|a| &a["status"])
        else {
            why.push(format!("{name} is not there"));
            continue;
        };
        let (sync, health) = (&status["sync"], &status["health"]);
        let operation = &status["operationState"];
        if sync["status"] == "Synced"
            && sync["revision"] == revision
            && health["status"] == "Healthy"
            // Argo CD applies nothing, and has no operation, for an
            // application that was as it should be from the start.
            && (operation.is_null() || operation["phase"] == "Succeeded")
        {
            continue;
        }
        let word = |v: &Value| v.as_str().unwrap_or("-").to_owned();
        let mut line = format!(
            "{name} is {} at {}, {}, its sync {}: {}",
            word(&sync["status"]),
            word(&sync["revision"]),
            word(&health["status"]),
            word(&operation["phase"]),
            word(&operation["message"]),
        );
        for condition in status["conditions"].as_array().into_iter().flatten() {
            line.push_str(&format!("; {}", word(&condition["message"])));
        }
        why.push(line);
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(why.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_settled_application_is_applied_and_healthy_at_the_commit() {
        let one = |sync: &str, revision: &str, health: &str, phase: &str| {
            json!({ "items": [{ "metadata": { "name": "tenir-system" }, "status": {
                "sync": { "status": sync, "revision": revision },
                "health": { "status": health },
                "operationState": { "phase": phase, "message": "one or more objects failed" },
            } }] })
        };
        let apps = ["tenir-system"];
        let done = one("Synced", "abc", "Healthy", "Succeeded");
        assert_eq!(settled_in(&done, "abc", &apps), Ok(()));
        for not_yet in [
            one("Synced", "before", "Healthy", "Succeeded"),
            one("OutOfSync", "abc", "Healthy", "Succeeded"),
            one("Synced", "abc", "Progressing", "Succeeded"),
            one("Synced", "abc", "Healthy", "Running"),
        ] {
            assert!(settled_in(&not_yet, "abc", &apps).is_err(), "{not_yet}");
        }
        assert_eq!(
            settled_in(&one("OutOfSync", "abc", "Missing", "Failed"), "abc", &apps).unwrap_err(),
            "tenir-system is OutOfSync at abc, Missing, its sync Failed: one or more objects failed"
        );
        assert_eq!(
            settled_in(&done, "abc", &["tenir-models"]).unwrap_err(),
            "tenir-models is not there"
        );
    }

    /// An application that Argo CD cannot compare is not settled, whichever it
    /// is, and its error is told in Argo CD's words.
    #[test]
    fn what_argo_cd_cannot_compare_is_an_error_of_the_application() {
        let message = "Failed to load target state: platform/lab/apps: app path does not exist";
        let list = json!({ "items": [
            { "metadata": { "name": "tenir-apps" }, "status": {
                "sync": { "status": "Unknown" },
                "health": { "status": "Healthy" },
                "conditions": [
                    { "type": "ComparisonError", "message": message },
                    { "type": "OrphanedResourceWarning", "message": "2 orphaned resources" },
                ],
            } },
            { "metadata": { "name": "tenir-system" }, "status": {} },
        ] });
        let why = settled_in(&list, "abc", &["tenir-apps"]).unwrap_err();
        assert!(why.contains(message), "{why}");
        assert_eq!(
            errors_in(&list),
            [format!("tenir-apps: ComparisonError: {message}")]
        );
    }
}
