// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether Argo CD applied the record, for a record with models and no tasks.

use std::time::Duration;

use serde_json::Value;

use crate::cluster::{Cluster, wait_until};

/// Argo CD's applications once what models need is in the record.
pub const APPLICATIONS: [&str; 4] = ["tenir-system", "tenir-serving", "tenir-models", TASKS];

/// The application of the tasks, and the one error that is taken from it. A
/// record without tasks has no folder for them, and Argo CD says so for as
/// long as there is none. When Tenir no longer leaves it that way, this goes,
/// with [`has_no_tasks`] and [`Tasks`].
pub const TASKS: &str = "tenir-apps";
pub const NO_TASKS: &str = "platform/lab/apps: app path does not exist";

/// How the application of the tasks is once the others settled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tasks {
    Settled,
    HaveNoFolder,
}

/// Waits until Argo CD holds each of `applications` at `revision`, applied
/// and healthy, but for the one exception of [`has_no_tasks`].
pub async fn settled(
    cluster: &Cluster,
    revision: &str,
    applications: &[&str],
    limit: Duration,
) -> anyhow::Result<Tasks> {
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

/// Whether the applications are settled, or what keeps them from it, in Argo
/// CD's own words.
fn settled_in(list: &Value, revision: &str, applications: &[&str]) -> Result<Tasks, String> {
    let mut why = Vec::new();
    let mut tasks = Tasks::Settled;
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
        if *name == TASKS && has_no_tasks(status) {
            tasks = Tasks::HaveNoFolder;
            continue;
        }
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
        Ok(tasks)
    } else {
        Err(why.join("; "))
    }
}

/// Whether all that Argo CD holds against the application is that the record
/// has no folder of tasks ([`NO_TASKS`]).
fn has_no_tasks(status: &Value) -> bool {
    let Some([only]) = status["conditions"].as_array().map(Vec::as_slice) else {
        return false;
    };
    only["type"] == "ComparisonError"
        && only["message"]
            .as_str()
            .is_some_and(|message| message.trim_end().ends_with(NO_TASKS))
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
        assert_eq!(settled_in(&done, "abc", &apps), Ok(Tasks::Settled));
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

    /// The tasks' application may lack its folder, and nothing else; no other
    /// application may.
    #[test]
    fn only_the_tasks_may_have_no_folder() {
        let list = |name: &str, conditions: Value| {
            json!({ "items": [{ "metadata": { "name": name }, "status": {
                "sync": { "status": "Unknown" },
                "health": { "status": "Healthy" },
                "conditions": conditions,
            } }] })
        };
        let error = |message: &str| json!({ "type": "ComparisonError", "message": message });
        let missing = error(
            "Failed to load target state: rpc error: code = Unknown desc = platform/lab/apps: app path does not exist",
        );
        let no_folder = json!([missing.clone()]);
        assert_eq!(
            settled_in(&list(TASKS, no_folder.clone()), "abc", &[TASKS]),
            Ok(Tasks::HaveNoFolder)
        );
        for other in [
            json!([]),
            json!([error("platform/lab/models: app path does not exist")]),
            json!([error("the repository does not answer")]),
            json!([missing.clone(), { "type": "SyncError", "message": "failed" }]),
            json!([{ "type": "SyncError", "message": NO_TASKS }]),
        ] {
            let list = list(TASKS, other);
            assert!(settled_in(&list, "abc", &[TASKS]).is_err(), "{list}");
        }
        let system = list("tenir-system", no_folder);
        let why = settled_in(&system, "abc", &["tenir-system"]).unwrap_err();
        assert!(why.ends_with(NO_TASKS), "{why}");
    }
}
