// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The sentence about Tenir, from the keeper's last pass, as Home ends with
//! it and the Platform page begins with it.

use serde::Serialize;
use serde_json::Value;

/// The sentence, and the record's errors when the record has some.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Sentence {
    pub text: String,
    pub errors: Vec<String>,
}

fn field<'a>(last: &'a Value, name: &str) -> &'a str {
    last[name].as_str().unwrap_or("")
}

/// What the keeper's gate field, `{"result": …}`, says a change waits for.
fn waits_for(gate: &Value) -> String {
    match gate["result"].as_str() {
        Some("pending") => "for its checks".to_owned(),
        Some("passed") => "to merge".to_owned(),
        Some("failed") => gate["summary"]
            .as_str()
            .map_or("for the gate".to_owned(), |summary| {
                let first = summary.lines().next().unwrap_or(summary).trim();
                format!("because the gate says: {first}")
            }),
        _ => "for the gate".to_owned(),
    }
}

/// The sentence for the keeper's last pass.
pub fn sentence(last: &Value) -> Sentence {
    let text = match field(last, "status") {
        "idle" => "Tenir has nothing to do right now.".to_owned(),
        "waiting" => format!(
            "A change waits: #{}, {}, {}.",
            last["change"].as_u64().unwrap_or_default(),
            field(last, "title"),
            waits_for(&last["gate"])
        ),
        "opened" => format!(
            "Tenir opened a change: #{}, {}.",
            last["change"].as_u64().unwrap_or_default(),
            field(last, "title")
        ),
        "rebuilt" => format!(
            "Tenir built #{}, {}, again on the record's main branch. It waits for its approvals again.",
            last["change"].as_u64().unwrap_or_default(),
            field(last, "title")
        ),
        "merged" => format!(
            "Tenir merged a change: #{}.",
            last["change"].as_u64().unwrap_or_default()
        ),
        "applying" => format!("A merged change is being applied: {}.", field(last, "why")),
        "checking" => format!(
            "Tenir is checking {}'s step {}: {}.",
            field(last, "component"),
            field(last, "step"),
            field(last, "why")
        ),
        "materialising" => format!(
            "A workload is on its way onto the platform: {}, {}.",
            field(last, "workload"),
            field(last, "why")
        ),
        "proving" => format!(
            "The scenarios of a workload run: {}, {}.",
            field(last, "workload"),
            field(last, "why")
        ),
        "held" => "Ops hold Tenir. Runs continue, and changes wait.".to_owned(),
        "refused" => format!(
            "A commit on main did not pass the gate, so the cluster stays on {}, and changes wait: {}.",
            field(last, "applied").chars().take(12).collect::<String>(),
            field(last, "why").trim_end_matches('.')
        ),
        "awaitingSignIn" | "awaitingImages" => format!("Tenir waits: {}.", field(last, "why")),
        "unnamed" => format!(
            "The Git host does not say yet who brought commit {} onto main, so Tenir asks again, and the cluster stays on {}.",
            field(last, "revision").chars().take(12).collect::<String>(),
            field(last, "applied").chars().take(12).collect::<String>()
        ),
        "heldBack" => format!(
            "A decision about {}'s checks is open.",
            field(last, "component")
        ),
        "declined" => format!(
            "A change was closed without a merge: {}. {}",
            field(last, "title"),
            match field(last, "wayBack") {
                "" => "Tenir will not open it again.",
                back => back,
            }
        ),
        "foreign" => format!(
            "The cluster runs something Tenir may not take over: {}, {}. Tenir has stopped.",
            field(last, "component"),
            field(last, "difference")
        ),
        "invalid" => "The record has errors. Nothing moves until they are fixed.".to_owned(),
        "noCharter" => "This cluster has no charter yet. Ops write one first.".to_owned(),
        "standby" => {
            "Another copy of the keeper is at work. This one waits to take over.".to_owned()
        }
        "failed" => format!(
            "Tenir's last pass failed: {}.",
            field(last, "error").trim_end_matches('.')
        ),
        _ => "Tenir is starting.".to_owned(),
    };
    let errors = if field(last, "status") == "invalid" {
        last["errors"]
            .as_array()
            .map(|e| {
                e.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Sentence { text, errors }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_report_of_the_keeper_has_its_sentence() {
        let says = |last: Value| sentence(&last).text;
        assert_eq!(
            says(json!({ "status": "idle", "revision": "3f9c2e1" })),
            "Tenir has nothing to do right now."
        );
        assert_eq!(
            says(
                json!({ "status": "waiting", "change": 16, "title": "Place growth/weekly-digest on lab", "gate": { "result": "failed", "summary": "waits for approval from ops (avery)\nmore" } })
            ),
            "A change waits: #16, Place growth/weekly-digest on lab, because the gate says: waits for approval from ops (avery)."
        );
        assert_eq!(
            says(
                json!({ "status": "waiting", "change": 3, "title": "t", "gate": { "result": "pending" } })
            ),
            "A change waits: #3, t, for its checks."
        );
        assert_eq!(
            says(json!({ "status": "opened", "change": 17, "title": "Raise x" })),
            "Tenir opened a change: #17, Raise x."
        );
        assert_eq!(
            says(json!({ "status": "merged", "change": 17, "revision": "abc" })),
            "Tenir merged a change: #17."
        );
        assert_eq!(
            says(
                json!({ "status": "applying", "revision": "abc", "why": "Argo CD has not synced it" })
            ),
            "A merged change is being applied: Argo CD has not synced it."
        );
        assert_eq!(
            says(
                json!({ "status": "checking", "component": "ax", "step": "server", "why": "the canary did not answer" })
            ),
            "Tenir is checking ax's step server: the canary did not answer."
        );
        assert_eq!(
            says(
                json!({ "status": "materialising", "workload": "growth/x", "why": "its gateway waits" })
            ),
            "A workload is on its way onto the platform: growth/x, its gateway waits."
        );
        assert_eq!(
            says(
                json!({ "status": "proving", "workload": "growth/x", "why": "its scenario a runs" })
            ),
            "The scenarios of a workload run: growth/x, its scenario a runs."
        );
        assert_eq!(
            says(json!({ "status": "held", "cluster": "lab" })),
            "Ops hold Tenir. Runs continue, and changes wait."
        );
        assert_eq!(
            says(json!({ "status": "heldBack", "component": "ax" })),
            "A decision about ax's checks is open."
        );
        assert_eq!(
            says(json!({ "status": "declined", "title": "Upgrade ax" })),
            "A change was closed without a merge: Upgrade ax. Tenir will not open it again."
        );
        assert_eq!(
            says(
                json!({ "status": "declined", "title": "Upgrade ax", "change": 7, "wayBack": "To let Tenir go on, reopen it." })
            ),
            "A change was closed without a merge: Upgrade ax. To let Tenir go on, reopen it."
        );
        assert_eq!(
            says(
                json!({ "status": "foreign", "component": "argo-cd", "difference": "another version" })
            ),
            "The cluster runs something Tenir may not take over: argo-cd, another version. Tenir has stopped."
        );
        assert_eq!(
            says(json!({ "status": "noCharter", "cluster": "lab" })),
            "This cluster has no charter yet. Ops write one first."
        );
        assert_eq!(says(json!({ "status": "starting" })), "Tenir is starting.");
        assert_eq!(
            says(json!({ "status": "standby", "holder": "tenir-keeper-x" })),
            "Another copy of the keeper is at work. This one waits to take over."
        );
        assert_eq!(
            says(json!({ "status": "failed", "error": "the record could not be fetched." })),
            "Tenir's last pass failed: the record could not be fetched."
        );
        let invalid = sentence(
            &json!({ "status": "invalid", "revision": "abc", "errors": ["charter/lab.yaml: people.ops: at least one person must be ops"] }),
        );
        assert_eq!(
            invalid.text,
            "The record has errors. Nothing moves until they are fixed."
        );
        assert_eq!(invalid.errors.len(), 1);
    }
}
