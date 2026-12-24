// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A server that does not come up is taken down, and its team is asked once.
//!
//! One change of Tenir's does both: it sets `stopped` in the model's entry, so
//! that nothing of the version runs and its GPUs are free, and it opens a
//! decision of the team's. Only a model that answers no caller is ever stopped:
//! the record holds no other.
//!
//! # Which try it is
//!
//! A version keeps its id when it is tried again, since its settings are the
//! same. The record tells the tries apart by their decisions: the first server
//! of a version that did not come up opens
//! `decisions/start-<team>-<model>-<version>-1.yaml`, the second `-2`, and so
//! on. The number is one more than the highest that is there, so a decision is
//! asked once whatever becomes of the keeper.
//!
//! # What ends it
//!
//! - `retry`: Tenir starts the server again.
//! - `leave`: it stays stopped. The team takes that back by removing the file
//!   of the decision, as every `leave`, and Tenir starts the server again.
//! - A model's file with other settings: Tenir places the model anew, and
//!   withdraws the question in the same change.
//! - A model's file that is gone: Tenir takes the model off, and withdraws the
//!   question too.

use tenir_githost::Files;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption, Withdrawn};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::WorkloadRef;
use tenir_record::{Id, Name, RecordPath, Snapshot, Version};

use super::server::{Fails, Kind};

/// The options of the decision.
const RETRY: &str = "retry";
const LEAVE: &str = "leave";

/// What the record says of the server of a version that was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer<'a> {
    /// The team is asked, and has not said yet.
    Asked(&'a Id, &'a Decision),
    /// The team leaves it stopped.
    Left(&'a Id),
    /// The team wants another try, or took back that it is left.
    Again,
}

/// What the decisions about `version` are about, up to the number of the try.
fn cause(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("start/{}/{}/{}/", model.team, model.name, version.id)
}

/// The decisions about the tries of `version`, each with the try's number, in
/// that order.
fn tries<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Vec<(u32, &'a Id, &'a Decision)> {
    let cause = cause(model, version);
    let mut tries: Vec<_> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster == *cluster)
        .filter_map(|(id, d)| Some((d.cause.strip_prefix(&cause)?.parse().ok()?, id, d)))
        .collect();
    tries.sort_by_key(|(number, ..)| *number);
    tries
}

/// The number of the try that the open decision about `version` is about, or of
/// the next one.
pub(super) fn number(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> u32 {
    match tries(record, cluster, model, version).last() {
        Some((number, _, d)) if d.is_open() => *number,
        Some((number, ..)) => number + 1,
        None => 1,
    }
}

/// How it goes on with the stopped server of `version`.
pub(super) fn answer<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Answer<'a> {
    match tries(record, cluster, model, version).pop() {
        Some((_, id, asked)) if asked.is_open() => Answer::Asked(id, asked),
        Some((_, id, d))
            if d.answer
                .as_ref()
                .is_some_and(|a| a.option.as_str() == LEAVE) =>
        {
            Answer::Left(id)
        }
        _ => Answer::Again,
    }
}

/// The question that no longer stands once `workload` is placed otherwise or
/// taken off: every open one about a server of it, withdrawn because of `why`.
pub(super) fn withdrawn(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    why: &str,
) -> Vec<(Id, Decision)> {
    let of = format!("start/{}/{}/", workload.team, workload.name);
    record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster == *cluster && d.is_open() && d.cause.starts_with(&of))
        .map(|(id, d)| {
            let withdrawn = Some(Withdrawn {
                at: crate::now(),
                why: why.to_owned(),
            });
            let d = d.clone();
            (id.clone(), Decision { withdrawn, ..d })
        })
        .collect()
}

/// A stopped server's question to its team, or nothing when one is open.
pub(super) fn asked(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
    fails: &Fails,
) -> Result<Option<(Id, Decision)>, String> {
    let tries = tries(record, cluster, model, version);
    if tries.last().is_some_and(|(.., d)| d.is_open()) {
        return Ok(None);
    }
    let number = number(record, cluster, model, version);
    let (team, name) = (&model.team, &model.name);
    let id = Id::new(format!("start-{team}-{name}-{}-{number}", version.id));
    let gpus = format!("{} `{}`", version.gpu.count, version.gpu.kind);
    let again = match fails.kind {
        Kind::Architecture => {
            format!(
                "It takes {gpus} again, and ends the same way until Tenir brings a newer model server."
            )
        }
        Kind::GpuMemory | Kind::Memory => {
            format!(
                "It takes {gpus} again, and with the same settings it most likely ends the same way."
            )
        }
        Kind::Files | Kind::Slow | Kind::Unknown => {
            format!("It takes {gpus} again until it is ready or ends the same way.")
        }
    };
    let option = |id: &str, summary: &str, cost: String| {
        Ok::<_, String>(DecisionOption {
            id: Name::new(id).map_err(|e| e.to_string())?,
            summary: summary.to_owned(),
            cost,
        })
    };
    let decision = Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Team(team.clone()),
        cause: format!("{}{number}", cause(model, version)),
        about: Some(model.workload()),
        question: format!(
            "The server of {name} does not come up: {}. {}",
            fails.why,
            ways(charter, model, version, fails.kind)
        ),
        options: vec![
            option(RETRY, "Start its server again with the same settings.", again)?,
            option(
                LEAVE,
                "Leave its server stopped.",
                "Nobody can call the model. Its file stays accepted, and what was fetched of it stays.".into(),
            )?,
        ],
        fallback: format!("The server of {name} stays stopped and holds no GPU."),
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    Ok(Some((id.map_err(|e| e.to_string())?, decision)))
}

/// What the team can change of the model, where that is open to it by the
/// charter as it is, and how it gives the model up.
fn ways(charter: &Charter, model: &PlacedModel, version: &ModelVersion, kind: Kind) -> String {
    let (team, now) = (&model.team, charter.gpus.get(&version.gpu.kind));
    // The GPUs of another type that the charter gives the team, and that have
    // more of what was too little, and never less memory. More of the same is
    // no way on: Tenir takes the fewest that hold the model by its files,
    // whatever the team allows.
    let helps = |of: &GpuType, now: &GpuType| match kind {
        Kind::GpuMemory => of.memory > now.memory,
        Kind::Memory => of.memory >= now.memory && of.memory_per_gpu > now.memory_per_gpu,
        _ => of.memory >= now.memory,
    };
    let others = charter.team_allocation(team).map(|share| {
        let others = share.gpus.iter().filter(|(gpu, count)| {
            let of = charter.gpus.get(*gpu).zip(now);
            **count > 0 && **gpu != version.gpu.kind && of.is_some_and(|(of, now)| helps(of, now))
        });
        let others: Vec<String> = others.map(|(gpu, _)| format!("`{gpu}`")).collect();
        others.join(" or ")
    });
    let mut ways = Vec::new();
    if matches!(kind, Kind::GpuMemory | Kind::Unknown) {
        ways.push("a shorter prompt or answer in `traffic`".to_owned());
    }
    if let Some(others) = others.filter(|o| !o.is_empty())
        && !matches!(kind, Kind::Architecture | Kind::Files)
    {
        ways.push(format!("the GPU {others} instead, in `allocation.gpus`"));
    }
    ways.push(match kind {
        Kind::Files => "another commit of the model, or another model, in `model.source`".into(),
        _ => "another model in `model.source`".to_owned(),
    });
    let last = ways.pop().unwrap_or_default();
    let ways = if ways.is_empty() {
        last
    } else {
        format!("{}, or {last}", ways.join(", "))
    };
    let folder = format!("workloads/{}/", model.workload());
    let ops = match kind {
        Kind::Memory => format!(
            " Or ops give it more memory with `gpus.{}.memoryPerGpu` in the charter, and `{RETRY}` starts it after that.",
            version.gpu.kind
        ),
        _ => String::new(),
    };
    format!(
        "To go on otherwise, change `{folder}workload.yaml`: {ways}. To give the model up, remove `{folder}`.{ops}"
    )
}

/// The decisions as files of the record.
pub(super) fn files(decisions: &[(Id, Decision)]) -> Result<Files, String> {
    let mut files = Files::new();
    for (id, decision) in decisions {
        let text = serde_saphyr::to_string(decision).map_err(|e| e.to_string())?;
        let path = RecordPath::Decision { id: id.clone() }.to_string();
        files.insert(path, Some(text.into_bytes()));
    }
    Ok(files)
}

/// What a team reads of a server that is stopped, after `placed on <cluster>: `.
pub(super) fn words(model: &PlacedModel, answer: Answer<'_>) -> String {
    let (team, file) = (
        &model.team,
        format!("workloads/{}/workload.yaml", model.workload()),
    );
    match answer {
        Answer::Asked(id, asked) => format!(
            "its server is stopped, and holds no GPU. {} Or {team} answers with `tenir decide {id} {RETRY}`, which starts it again as it is, or `tenir decide {id} {LEAVE}`",
            asked.question
        ),
        Answer::Left(id) => format!(
            "its server is stopped, and holds no GPU, as {team} decided. It starts again once {team} changes `{file}`, or removes `decisions/{id}.yaml`"
        ),
        Answer::Again => "its server was stopped, and Tenir starts it again".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// The question offers what can help, for each way a server ends, and only
    /// what the charter lets the team do by itself.
    #[test]
    fn a_question_offers_what_can_help() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
        let (record, _) = Snapshot::from_dir(&root).unwrap();
        let lab = Name::new("lab").unwrap();
        let (charter, platform) = (&record.charters[&lab], &record.platforms[&lab]);
        let mut said = Vec::new();
        // One on the small GPU, and one on the largest there is.
        for model in platform.models.iter().rev() {
            let version = &model.versions[0];
            for kind in [
                Kind::Architecture,
                Kind::GpuMemory,
                Kind::Files,
                Kind::Memory,
                Kind::Slow,
                Kind::Unknown,
            ] {
                let fails = Fails {
                    kind,
                    why: "why".into(),
                };
                let asked = asked(&record, &lab, charter, model, version, &fails);
                let (_, asked) = asked.unwrap().unwrap();
                let retry = &asked.options[0].cost;
                said.push(format!("{kind:?}: {}\nretry: {retry}", asked.question));
            }
        }
        insta::assert_snapshot!(said.join("\n\n"));
    }
}
