// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The sentence about Tenir, from the keeper's last pass, as Home ends with
//! it and the Platform page begins with it.

use crate::keeper::{Closed, DecisionItem, Status};
use serde::Serialize;
use serde_json::Value;
use tenir_chat::open::Open;
use tenir_chat::words;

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
fn waits(gate: &Value) -> String {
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

/// What Tenir waits for when it has nothing to do but what people closed
/// without a merge: each change, and how to let Tenir go on with it.
fn waits_on_people(closed: &[Closed]) -> Option<String> {
    let each = |line: &Closed| format!("{}: {}", line.title, line.way_back);
    match closed {
        [] => None,
        [one] => Some(format!(
            "Tenir waits on a person for a change: {}. {}",
            one.title, one.way_back
        )),
        several => Some(format!(
            "Tenir waits on people for {} changes. {}",
            several.len(),
            several.iter().map(each).collect::<Vec<_>>().join(" ")
        )),
    }
}

/// The sentence for the keeper's last pass, and what is open beside it:
/// decisions, workloads that are unmet, and changes that people closed
/// without a merge. A keeper with nothing to do says so only when nothing
/// waits for anyone.
pub fn sentence(status: &Status) -> Sentence {
    let last = &status.last;
    let pass = brief(status, &said_of(last, status));
    let mut open = open(status).beside(field(last, "status"), last["change"].as_u64(), &pass);
    let text = if field(last, "status") == "idle" {
        // What people closed is named with the way on, not only counted.
        open.closed.clear();
        match (open.words(), waits_on_people(&status.closed)) {
            (None, None) => pass,
            (None, Some(closed)) => closed,
            (Some(open), None) => format!("{open}. Tenir has nothing to do on its own."),
            (Some(open), Some(closed)) => format!("{open}. {closed}"),
        }
    } else {
        match open.words() {
            Some(open) => format!("{pass} {open}."),
            None => pass,
        }
    };
    let text = [text]
        .into_iter()
        .chain(not_judged(status))
        .collect::<Vec<_>>()
        .join(" ");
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

/// What is open on the cluster, as the keeper's report lists it.
pub fn open(status: &Status) -> Open<'_> {
    let mut decisions = 0;
    let mut approvals = Vec::new();
    for item in &status.decisions {
        match item {
            DecisionItem::Choice { .. } => decisions += 1,
            // Until the gate has judged it, nobody's approval is known to
            // lack.
            DecisionItem::Change {
                change, waits_for, ..
            } => {
                if waits_for != words::THE_VERDICT {
                    approvals.push(*change);
                }
            }
        }
    }
    Open::new(
        decisions,
        approvals,
        status
            .workloads
            .iter()
            .filter(|w| w.state == "unmet")
            .map(|w| w.workload.as_str())
            .collect(),
        status.closed.iter().map(|c| c.title.as_str()).collect(),
    )
}

/// The pull requests that no verdict of the gate is coming for, a sentence
/// for each reason. After a pass that read nothing, what the report says of
/// them is old, and is left out.
fn not_judged(status: &Status) -> Vec<String> {
    if matches!(
        field(&status.last, "status"),
        "starting" | "standby" | "failed"
    ) {
        return Vec::new();
    }
    let mut each: Vec<(bool, &str, Vec<u64>)> = Vec::new();
    for change in &status.changes {
        let Some(why) = &change.gate_run else {
            continue;
        };
        let again = change.gate != "pending";
        match each.iter_mut().find(|(a, w, _)| *a == again && w == why) {
            Some((_, _, numbers)) => numbers.push(change.number),
            None => each.push((again, why, vec![change.number])),
        }
    }
    each.into_iter()
        .map(|(again, why, numbers)| words::not_judged(&numbers, again, why))
        .collect()
}

/// `said` on a page that says why a pull request is not judged elsewhere.
pub fn brief(status: &Status, said: &str) -> String {
    status
        .changes
        .iter()
        .filter_map(|c| c.gate_run.as_deref())
        .fold(said.to_owned(), |said, why| words::without_why(&said, why))
}

/// The keeper's last pass, in a sentence.
fn said_of(last: &Value, status: &Status) -> String {
    let change = last["change"].as_u64();
    let unjudged = status
        .changes
        .iter()
        .any(|c| Some(c.number) == change && c.gate_run.is_some());
    match field(last, "status") {
        // Why has a sentence of its own.
        "waiting" if unjudged => format!(
            "A change waits: #{}, {}.",
            change.unwrap_or_default(),
            field(last, "title")
        ),
        "idle" => "Tenir has nothing to do right now.".to_owned(),
        "waiting" => format!(
            "A change waits: #{}, {}, {}.",
            last["change"].as_u64().unwrap_or_default(),
            field(last, "title"),
            waits(&last["gate"])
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
        "held" => "Ops hold Tenir: it changes nothing until they release it. Scheduled runs go on."
            .to_owned(),
        "refused" => format!(
            "A commit on main did not pass the gate, so the cluster stays on {}, and changes wait: {}.",
            field(last, "applied").chars().take(12).collect::<String>(),
            field(last, "why").trim_end_matches('.')
        ),
        "awaitingSignIn" | "awaitingImages" | "awaitingIssuer" => {
            format!("Tenir waits: {}.", field(last, "why"))
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn after(last: &Value, closed: &[Closed]) -> Sentence {
        sentence(&Status {
            last: last.clone(),
            closed: closed.to_vec(),
            ..Status::default()
        })
    }

    #[test]
    fn each_report_of_the_keeper_has_its_sentence() {
        let says = |last: Value| after(&last, &[]).text;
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
            "Ops hold Tenir: it changes nothing until they release it. Scheduled runs go on."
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
        let invalid = after(
            &json!({ "status": "invalid", "revision": "abc", "errors": ["charter/lab.yaml: people.ops: at least one person must be ops"] }),
            &[],
        );
        assert_eq!(
            invalid.text,
            "The record has errors. Nothing moves until they are fixed."
        );
        assert_eq!(invalid.errors.len(), 1);
    }

    /// A keeper with nothing to do but what people closed without a merge
    /// waits on them: the sentence names each change and how to let Tenir go
    /// on, in the keeper's words. After any other pass it counts them.
    #[test]
    fn an_idle_keeper_waits_on_whoever_closed_its_changes() {
        let idle = json!({ "status": "idle", "revision": "aa5236b" });
        let line = |line: Value| -> Closed { serde_json::from_value(line).unwrap() };
        let placement = line(json!({
            "number": 79,
            "title": "Place iota/echo on lab",
            "wayBack": tenir_keeper::branch::way_back(79),
        }));
        let recorded = line(json!({
            "title": "ax v1: the server step",
            "wayBack": tenir_keeper::branch::way_back_from_record(
                "changelog/lab/install-ax-v1.yaml",
                None,
            ),
        }));
        assert_eq!(
            after(&idle, std::slice::from_ref(&placement)).text,
            "Tenir waits on a person for a change: Place iota/echo on lab. #79 was closed without a merge. To let Tenir go on, reopen it. If GitHub cannot, because its branch was deleted, use \"Restore branch\" on the pull request first."
        );
        assert_eq!(
            after(&idle, &[placement.clone(), recorded]).text,
            "Tenir waits on people for 2 changes. Place iota/echo on lab: #79 was closed without a merge. To let Tenir go on, reopen it. If GitHub cannot, because its branch was deleted, use \"Restore branch\" on the pull request first. ax v1: the server step: The record holds that decline, in changelog/lab/install-ax-v1.yaml. To let Tenir go on, remove that file from main in a pull request, then reopen the change's pull request. If GitHub cannot reopen it, because its branch was deleted, use \"Restore branch\" on the pull request first."
        );
        assert_eq!(
            after(
                &json!({ "status": "waiting", "change": 80, "title": "t", "gate": { "result": "pending" } }),
                &[placement],
            )
            .text,
            "A change waits: #80, t, for its checks. 1 change was closed without a merge."
        );
    }

    /// "Nothing to do" never stands above what waits for someone, in any
    /// state of the keeper, and what a sentence says already is not counted
    /// again.
    #[test]
    fn what_waits_for_people_is_counted_after_every_pass() {
        let choice = |id: &str| DecisionItem::Choice {
            id: id.into(),
            owner: "ops".into(),
            question: "Raise it?".into(),
            options: Vec::new(),
            fallback: String::new(),
            opened_at: String::new(),
        };
        let unmet = |name: &str| crate::keeper::Workload {
            workload: name.into(),
            state: "unmet".into(),
            ..Default::default()
        };
        let says = |last: Value, decisions: Vec<DecisionItem>, workloads: Vec<_>| {
            sentence(&Status {
                last,
                decisions,
                workloads,
                ..Status::default()
            })
            .text
        };
        let idle = || json!({ "status": "idle", "revision": "aa5236b" });
        assert_eq!(
            says(idle(), vec![choice("a")], vec![]),
            "1 decision waits for an answer. Tenir has nothing to do on its own."
        );
        assert_eq!(
            says(
                idle(),
                vec![choice("a"), choice("b"), choice("c")],
                vec![unmet("growth/x")]
            ),
            "3 decisions wait for an answer and 1 workload is unmet. Tenir has nothing to do on its own."
        );
        assert_eq!(
            says(idle(), vec![], vec![unmet("growth/x")]),
            "1 workload is unmet. Tenir has nothing to do on its own."
        );
        let kept = crate::keeper::Workload {
            state: "kept".into(),
            ..unmet("growth/x")
        };
        assert_eq!(
            says(idle(), vec![], vec![kept]),
            "Tenir has nothing to do right now."
        );
        assert_eq!(
            says(json!({ "status": "held" }), vec![choice("a")], vec![]),
            "Ops hold Tenir: it changes nothing until they release it. Scheduled runs go on. 1 decision waits for an answer."
        );
        assert_eq!(
            says(
                json!({ "status": "merged", "change": 17 }),
                vec![choice("a")],
                vec![unmet("growth/x")]
            ),
            "Tenir merged a change: #17. 1 decision waits for an answer and 1 workload is unmet."
        );
        assert_eq!(
            says(
                json!({ "status": "materialising", "workload": "growth/x", "why": "its gateway waits" }),
                vec![],
                vec![unmet("growth/x")]
            ),
            "A workload is on its way onto the platform: growth/x, its gateway waits."
        );
        let closed = Closed {
            number: Some(79),
            title: "Place growth/x on lab".into(),
            way_back: "To let Tenir go on, reopen it.".into(),
        };
        assert_eq!(
            sentence(&Status {
                last: idle(),
                workloads: vec![unmet("growth/x")],
                closed: vec![closed],
                ..Status::default()
            })
            .text,
            "1 workload is unmet. Tenir waits on a person for a change: Place growth/x on lab. To let Tenir go on, reopen it."
        );
    }

    /// A change that the gate does not judge is said to wait for what stands
    /// in the way, not for its checks, and those of people are named too.
    #[test]
    fn a_gate_that_never_ran_is_told_with_what_waits() {
        let why = "the gate's run never started. GitHub says: \"The spending limit is reached\"";
        let change = |number| crate::keeper::Change {
            number,
            title: "Prove growth/x".into(),
            author: "tenir[bot]".into(),
            gate: "pending".into(),
            gate_run: Some(why.into()),
        };
        let says = |last: Value| {
            sentence(&Status {
                last,
                changes: vec![change(12), change(14)],
                ..Status::default()
            })
            .text
        };
        assert_eq!(
            says(
                json!({ "status": "waiting", "change": 12, "title": "Prove growth/x", "gate": { "result": "pending" } })
            ),
            format!("A change waits: #12, Prove growth/x. #12 and #14 are not judged yet: {why}.")
        );
        assert_eq!(
            says(
                json!({ "status": "proving", "workload": "growth/x", "why": format!("its proof waits in #12, and {why}") })
            ),
            format!(
                "The scenarios of a workload run: growth/x, its proof waits in #12, which is not judged yet. #12 and #14 are not judged yet: {why}."
            )
        );
        assert_eq!(
            says(json!({ "status": "failed", "error": "no route to host" })),
            "Tenir's last pass failed: no route to host."
        );
    }
}
