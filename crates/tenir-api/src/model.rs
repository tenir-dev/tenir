// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What is said of a model wherever it is told of: who may call it, where and
//! how, and what each class of its calls is promised. The card on its pull
//! request, its status and the console say it in these words.

use tenir_packs::render::model_door;
use tenir_record::Name;
use tenir_record::agent::Caller;
use tenir_record::traffic::Promise;
use tenir_record::values::{ModelSource, WorkloadRef};

/// What Tenir asks a model's team before it does it.
pub const ASKS_FIRST: &str =
    "before it changes the model, its revision, a promise or who may call it";

/// The words before the last of `items`, such as `a, b or c`.
pub fn listed(items: &[&str], last: &str) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [before @ .., end] => format!("{} {last} {end}", before.join(", ")),
    }
}

/// Where the model's files come from.
pub fn source(source: &ModelSource) -> String {
    let text = source.as_str();
    match (text.strip_prefix("hf://"), source.revision()) {
        (Some(model), Some(commit)) => {
            let model = model.strip_suffix(commit).unwrap_or(model);
            let model = model.trim_end_matches(':');
            format!("{model} from Hugging Face, at commit {commit}")
        }
        (Some(model), None) => format!("{model} from Hugging Face"),
        (None, _) => text.to_owned(),
    }
}

/// One that may call it.
pub fn caller(caller: &Caller) -> String {
    match caller {
        Caller::Workload(w) => w.to_string(),
        Caller::Pod { namespace, account } => format!("pods of {namespace}/{account}"),
        Caller::Namespace(namespace) => format!("every pod of {namespace}"),
    }
}

/// All that may.
pub fn called_by(callers: &[Caller]) -> String {
    let mut all: Vec<String> = callers.iter().map(caller).collect();
    all.push("nobody else".to_owned());
    all.join(" · ")
}

/// Where its callers find it, in marks, with whose each address is where they
/// have two.
pub fn address(workload: &WorkloadRef, callers: &[Caller]) -> String {
    let pods = model_door::address(workload);
    match model_door::workloads_address(callers, workload) {
        Some(theirs) => format!(
            "`{pods}` from a pod and at `{theirs}` {}",
            model_door::WHOSE_WORKLOADS
        ),
        None => format!("`{pods}`"),
    }
}

/// What a call names: `served` is what it sends as `model`.
pub fn sends(served: &Name, classes: &[&str]) -> String {
    format!(
        "the model name {served} and the header Tenir-Class: {}",
        listed(classes, "or")
    )
}

/// Where it is called and what a call names, a line for each.
pub fn called_at(
    workload: &WorkloadRef,
    callers: &[Caller],
    served: &Name,
    classes: &[&str],
) -> Vec<String> {
    let mut lines = vec![model_door::address(workload)];
    if let Some(theirs) = model_door::workloads_address(callers, workload) {
        lines[0].push_str(" from a pod");
        lines.push(format!("{theirs} {}", model_door::WHOSE_WORKLOADS));
    }
    lines.push(format!("with {}", sends(served, classes)));
    lines
}

/// How a pod among `callers` proves who it is. The gateway does so for a task
/// or an agent.
pub fn known_by(callers: &[Caller]) -> Option<String> {
    let is_pod = |caller: &Caller| matches!(caller, Caller::Pod { .. });
    callers.iter().any(is_pod).then(|| {
        format!(
            "a pod sends a token of its service account made for {}, and trusts the certificate in the ConfigMap {} of {}",
            model_door::AUDIENCE,
            model_door::CA_CONFIG_MAP,
            model_door::NAMESPACE
        )
    })
}

/// `50ms` as `50 ms`.
fn spaced(time: &str) -> String {
    let unit = time
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(time.len());
    format!("{} {}", &time[..unit], &time[unit..])
}

/// What the calls of a class are promised.
pub fn promised(promise: &Promise) -> String {
    match promise {
        Promise::Slo(slo) => format!(
            "the first token within {}, then one every {}, for {} of calls",
            spaced(&slo.ttft.to_string()),
            spaced(&slo.tpot.to_string()),
            slo.goodput
        ),
        Promise::Sheddable => {
            "answered when there is room, refused first when there is not".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_reads_as_the_model_and_where_it_is() {
        let said = |text: &str| source(&ModelSource::parse(text).unwrap());
        assert_eq!(
            said("hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5"),
            "Qwen/Qwen3-8B from Hugging Face, at commit 9c925d64d72725edaf899c6cb9c377fd0709d9c5"
        );
        assert_eq!(
            said("hf://Qwen/Qwen3-8B"),
            "Qwen/Qwen3-8B from Hugging Face"
        );
        assert_eq!(said("s3://acme/triage"), "s3://acme/triage");
    }
}
