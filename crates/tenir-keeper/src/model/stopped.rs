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
//! - `wait`, in place of `retry` where the same model server would end the same
//!   way: Tenir starts it once a release brings another one.
//! - `leave`: it stays stopped. The team takes that back by removing the file
//!   of the decision, as every `leave`, and Tenir starts the server again.
//! - A model's file that sets something else for the server: Tenir places the
//!   model anew, and withdraws the question in the same change.
//! - A model's file that is gone: Tenir takes the model off, and withdraws the
//!   question too.
//!
//! What the file set, and which model server it was, stand in the decision's
//! cause as hashes ([`Made`]). So only the team's own change of the file starts
//! a stopped model anew, and no change of the charter or of another model does,
//! whatever Tenir would choose by now.

use tenir_githost::Files;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption, Withdrawn};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;
use tenir_record::{Id, Name, RecordPath, Snapshot, Version};

use super::beside;
use super::card::Longest;
use super::inspect::LENGTH_STEP;
use super::last_words::Fetch;
use super::place::short;
use super::server::{Fails, Kind};

/// The options of the decision.
const RETRY: &str = "retry";
const WAIT: &str = "wait";
const LEAVE: &str = "leave";

/// What the record says of the server of a version that was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer<'a> {
    /// The team is asked, and has not said yet.
    Asked(&'a Id, &'a Decision),
    /// The team leaves it stopped.
    Left(&'a Id),
    /// The team waits for another model server than the one of this hash.
    Waits(&'a str),
    /// The team wants another try, or took back that it is left.
    Again,
}

/// What the decisions about `version` are about, up to the number of the try.
fn cause(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("start/{}/{}/{}/", model.team, model.name, version.id)
}

/// What a server was made from that did not come up, as hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Made {
    /// What the model's file set for it, or [`BY_AN_EARLIER_FILE`].
    pub set: String,
    /// The image of the model server.
    pub image: String,
}

/// In place of the hash, where the file has changed since the server was made:
/// no file gives this one, so the model is placed anew by the one that is there.
pub(super) const BY_AN_EARLIER_FILE: &str = "earlier";

/// The most tokens of prompt and answer together that a call of `file` has, as
/// a server is told of them.
fn longest(file: &Workload) -> u64 {
    let model = file.model.as_ref();
    let longest = model.and_then(|model| Longest::of(&model.traffic));
    longest.map_or(0, |l| {
        let tokens = l.traffic.prompt_tokens;
        let tokens = tokens.saturating_add(l.traffic.answer_tokens);
        let rounded = tokens.checked_next_multiple_of(LENGTH_STEP);
        rounded.unwrap_or(tokens)
    })
}

/// What `file` sets for the server of its model: the source, the longest call
/// and the GPUs that it may hold. Its callers and its classes are the door's
/// and the router's.
pub(super) fn set_by(file: &Workload) -> String {
    let model = file.model.as_ref();
    short(&model.map(|model| (&model.source, &model.gpus, longest(file))))
}

/// Whether the calls of `file` are shorter by now than `version` was made for.
pub(super) fn is_for_shorter(file: &Workload, version: &ModelVersion) -> bool {
    longest(file) < version.max_model_len.into()
}

/// A decision about one try.
struct Try<'a> {
    number: u32,
    set: &'a str,
    image: &'a str,
    id: &'a Id,
    decision: &'a Decision,
}

/// The decisions about the tries of `version`, in their order.
fn tries<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Vec<Try<'a>> {
    let cause = cause(model, version);
    let of = |(id, decision): (&'a Id, &'a Decision)| {
        let mut parts = decision.cause.strip_prefix(&cause)?.split('/');
        Some(Try {
            number: parts.next()?.parse().ok()?,
            set: parts.next().unwrap_or_default(),
            image: parts.next().unwrap_or_default(),
            id,
            decision,
        })
    };
    let decisions = record.decisions.iter();
    let mut tries: Vec<_> = decisions
        .filter(|(_, d)| d.cluster == *cluster)
        .filter_map(of)
        .collect();
    tries.sort_by_key(|t| t.number);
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
        Some(last) if last.decision.is_open() => last.number,
        Some(last) => last.number + 1,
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
    let Some(last) = tries(record, cluster, model, version).pop() else {
        return Answer::Again;
    };
    if last.decision.is_open() {
        return Answer::Asked(last.id, last.decision);
    }
    let answer = last.decision.answer.as_ref();
    match answer.map(|a| a.option.as_str()) {
        Some(LEAVE) => Answer::Left(last.id),
        Some(WAIT) => Answer::Waits(last.image),
        _ => Answer::Again,
    }
}

/// Whether `file` sets something else for the server than when the last one of
/// `version` was stopped. Nothing while no decision tells.
pub(super) fn has_moved(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    file: &Workload,
) -> Option<bool> {
    let last = tries(record, cluster, model, version).pop()?;
    Some(last.set != set_by(file))
}

/// The id of the decision with `cause`. Two models of two teams can give the
/// same (`a-b` with `c`, and `a` with `b-c`), and so can one model on two
/// clusters of a record: the second one's says whose it is.
fn id_of(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    number: u32,
) -> Result<Id, String> {
    let (team, name) = (&model.team, &model.name);
    let first = Id::new(format!("start-{team}-{name}-{}-{number}", version.id));
    let first = first.map_err(|e| e.to_string())?;
    let mine = |d: &Decision| d.cluster == *cluster && d.cause.starts_with(&cause(model, version));
    if record.decisions.get(&first).is_none_or(mine) {
        return Ok(first);
    }
    let whose = short(&(cluster, team, name));
    Id::new(format!("{first}-{}", &whose[..8])).map_err(|e| e.to_string())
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
/// `serves` is the version that serves, where this one was tried beside it.
#[allow(clippy::too_many_arguments)]
pub(super) fn asked(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
    fails: &Fails,
    made: &Made,
    serves: Option<&str>,
) -> Result<Option<(Id, Decision)>, String> {
    let tries = tries(record, cluster, model, version);
    if tries.last().is_some_and(|t| t.decision.is_open()) {
        return Ok(None);
    }
    let number = number(record, cluster, model, version);
    let (team, name) = (&model.team, &model.name);
    let fetched = charter.fetches(&version.source);
    let again = format!(
        "It takes {} `{}` {}",
        version.gpu.count,
        version.gpu.kind,
        if fetched || version.source.is_a_volume() {
            "again"
        } else {
            "while it downloads the model again"
        }
    );
    let (first, summary, cost) = match fails.kind {
        Kind::Architecture => (
            WAIT,
            "Start its server once Tenir brings another model server.",
            match serves {
                Some(serves) => format!("Version {serves} serves on until then, and Tenir does not know when that is. The same model server would end the same way."),
                None => "Nobody can call the model until then, and Tenir does not know when that is. The same model server would end the same way.".to_owned(),
            },
        ),
        Kind::GpuMemory | Kind::Memory => (
            RETRY,
            "Start its server again with the same settings.",
            format!("{again}, and most likely ends the same way."),
        ),
        Kind::Fetch(Fetch::Passes) => (
            RETRY,
            "Start its server again, once Hugging Face can be reached.",
            format!("{again}. If that fails for another hour, {team} is asked again."),
        ),
        Kind::Fetch(Fetch::Revision | Fetch::Closed) => (
            RETRY,
            "Start its server again, once Hugging Face has the model again.",
            format!("{again}, and ends the same way before that."),
        ),
        Kind::Emptied | Kind::Slow | Kind::Driver | Kind::PutAway | Kind::Fetch(_) => (
            RETRY,
            "Start its server again, once ops have done their part.",
            format!("{again}, and ends the same way before that."),
        ),
        Kind::Files | Kind::Unknown => (
            RETRY,
            "Start its server again with the same settings.",
            format!("{again} until it is ready or ends the same way."),
        ),
    };
    let option = |id: &str, summary: &str, cost: String| {
        Ok::<_, String>(DecisionOption {
            id: Name::new(id).map_err(|e| e.to_string())?,
            summary: summary.to_owned(),
            cost,
        })
    };
    let stays = if fetched {
        ", and what was fetched of it stays"
    } else {
        ""
    };
    let decision = Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Team(team.clone()),
        cause: format!(
            "{}{number}/{}/{}",
            cause(model, version),
            made.set,
            made.image
        ),
        about: Some(model.workload()),
        question: match serves {
            Some(serves) => format!(
                "The server of the new version {} of {name} does not come up, so its version {serves} serves on: {}. {}",
                version.id,
                fails.why,
                ways(charter, model, version, fails, true)
            ),
            None => format!(
                "The server of {name} does not come up: {}. {}",
                fails.why,
                ways(charter, model, version, fails, false)
            ),
        },
        options: vec![
            option(first, summary, cost)?,
            match serves {
                Some(_) => beside::leaves_it_out(LEAVE)?,
                None => option(
                    LEAVE,
                    "Leave its server stopped.",
                    format!("Nobody can call the model. Its file stays accepted{stays}."),
                )?,
            },
        ],
        fallback: match serves {
            Some(serves) => beside::serves_on(name, serves),
            None => format!("The server of {name} stays stopped and holds no GPU."),
        },
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    let id = id_of(record, cluster, model, version, number)?;
    Ok(Some((id, decision)))
}

/// The most tokens of a prompt and its answer together with which the server is
/// another one than that of `version`, and one that fits, as it said that it
/// has the memory for `holds` of them.
fn shorter(version: &ModelVersion, holds: u32) -> Option<u64> {
    let below = u64::from(version.max_model_len).checked_sub(1)?;
    let most = below.min(holds.into()) / LENGTH_STEP * LENGTH_STEP;
    (most > 0).then_some(most)
}

/// What the team can change of the model, where that is open to it by the
/// charter as it is, what ops can do, and how the team gives the model up, or
/// with `is_beside` the version that was tried beside the one that serves.
fn ways(
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
    fails: &Fails,
    is_beside: bool,
) -> String {
    let (team, now) = (&model.team, charter.gpus.get(&version.gpu.kind));
    let kind = fails.kind;
    // The GPUs of another type that the charter gives the team, and that have
    // more of what was too little, and never less memory. More of the same is
    // no way on: Tenir takes the fewest that hold the model by its files,
    // whatever the team allows.
    let helps = |of: &GpuType, now: &GpuType| match kind {
        Kind::GpuMemory => of.memory > now.memory,
        Kind::Memory | Kind::Fetch(Fetch::Memory) => {
            of.memory >= now.memory && of.memory_per_gpu > now.memory_per_gpu
        }
        Kind::Driver | Kind::PutAway | Kind::Unknown => of.memory >= now.memory,
        // The same files are read the same way on any GPU.
        _ => false,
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
    // Where the server does not say that its cache is what was too small, the
    // model itself may not fit, and no shorter call helps.
    if let Some(most) = fails.holds.and_then(|holds| shorter(version, holds)) {
        ways.push(format!(
            "a shorter prompt or answer in `traffic`, of {most} tokens at most together"
        ));
    }
    if let Some(others) = others.filter(|o| !o.is_empty()) {
        ways.push(format!("the GPU {others} instead, in `allocation.gpus`"));
    }
    match kind {
        Kind::Files | Kind::Emptied | Kind::Fetch(Fetch::Revision) => {
            ways.push("another commit of the model, or another model, in `model.source`".to_owned())
        }
        // Whatever the model is, those nodes do the same.
        Kind::Driver | Kind::PutAway | Kind::Fetch(Fetch::Disk) => {}
        Kind::Slow => ways.push("a smaller model in `model.source`".to_owned()),
        _ => ways.push("another model in `model.source`".to_owned()),
    }
    let folder = format!("workloads/{}/", model.workload());
    let otherwise = ways.pop().map(|last| {
        let ways = if ways.is_empty() {
            last
        } else {
            format!("{}, or {last}", ways.join(", "))
        };
        format!("change `{folder}workload.yaml`: {ways}")
    });
    let gives_up = if is_beside {
        beside::takes_it_back(model)
    } else {
        format!("To give the model up, remove `{folder}`.")
    };
    let who = if kind == Kind::Memory { "ops" } else { "Ops" };
    let ops = |ops: &String| format!("{who} {ops}, and `{RETRY}` starts it after that.");
    let ops = fails.ops.as_ref().map(ops);
    match (kind, ops, otherwise) {
        (Kind::Memory, Some(ops), Some(otherwise)) => {
            format!("To go on otherwise, {otherwise}. {gives_up} Or {ops}")
        }
        (_, Some(ops), Some(otherwise)) => {
            format!("{ops} To go on otherwise, {otherwise}. {gives_up}")
        }
        (_, Some(ops), None) => format!("{ops} {gives_up}"),
        (_, None, Some(otherwise)) => format!("To go on otherwise, {otherwise}. {gives_up}"),
        (_, None, None) => gives_up,
    }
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
    let as_decided = match answer {
        Answer::Left(_) | Answer::Waits(_) => format!(", as {team} decided"),
        _ => String::new(),
    };
    let mut stopped = format!("its server is stopped{as_decided}, and holds no GPU");
    if let Some(version) = model.versions.first() {
        let (count, kind) = (
            version.gpu.count * version.replicas.max(1),
            &version.gpu.kind,
        );
        let counts = if count == 1 { "counts" } else { "count" };
        stopped.push_str(&format!(
            ", though {count} `{kind}` still {counts} in the share of {team}, so that it can come back"
        ));
    }
    match answer {
        Answer::Asked(id, asked) => {
            let options = asked.options.iter().map(|option| {
                let does = match option.id.as_str() {
                    RETRY => ", which starts it again as it is",
                    WAIT => ", which starts it once Tenir brings another model server",
                    _ => "",
                };
                format!("`tenir decide {id} {}`{does}", option.id)
            });
            let options: Vec<String> = options.collect();
            format!(
                "{stopped}. {} Or {team} answers with {}",
                asked.question,
                options.join(", or ")
            )
        }
        Answer::Left(id) => format!(
            "{stopped}. It starts again once {team} changes the source, the calls or the GPUs in `{file}`, or removes `decisions/{id}.yaml`"
        ),
        Answer::Waits(_) => format!(
            "{stopped}. It starts by itself once Tenir brings another model server, or once {team} changes the source in `{file}`"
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
            let ops = |does: &str| Some(does.to_owned());
            for (kind, ops, holds) in [
                (Kind::Architecture, None),
                (Kind::GpuMemory, None),
                (Kind::Files, None),
                (Kind::Emptied, ops("put them back")),
                (Kind::Memory, ops("give it more memory")),
                (Kind::Slow, ops("make that faster")),
                (Kind::Driver, ops("look at the driver")),
                (Kind::PutAway, ops("look at the node")),
                (Kind::Fetch(Fetch::Access), ops("put the token there")),
                (Kind::Fetch(Fetch::Memory), ops("give it more memory")),
                (Kind::Fetch(Fetch::Revision), None),
                (Kind::Fetch(Fetch::Passes), None),
                (Kind::Unknown, None),
            ]
            .map(|(kind, ops)| (kind, ops, None))
            .into_iter()
            .chain([(Kind::GpuMemory, None, Some(2500))])
            {
                let fails = Fails {
                    kind,
                    why: "why".into(),
                    ops,
                    holds,
                };
                let made = Made {
                    set: "set".into(),
                    image: "image".into(),
                };
                let asked = asked(&record, &lab, charter, model, version, &fails, &made, None);
                let (_, asked) = asked.unwrap().unwrap();
                let first = &asked.options[0];
                said.push(format!(
                    "{kind:?}: {}\n{}: {} {}",
                    asked.question, first.id, first.summary, first.cost
                ));
            }
        }
        insta::assert_snapshot!(said.join("\n\n"));
    }

    /// The number of tokens is one with which the server is another one.
    #[test]
    fn a_shorter_call_is_one_that_makes_a_difference() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
        let (record, _) = Snapshot::from_dir(&root).unwrap();
        let platform = &record.platforms[&Name::new("lab").unwrap()];
        let mut version = platform.models[0].versions[0].clone();
        for (len, holds, most) in [
            (3072, 3071, Some(2048)),
            // The longest that the model reads need be no multiple.
            (40_000, 50_000, Some(39_936)),
            (40_960, 28_480, Some(27_648)),
            (1024, 1023, None),
            (3072, 900, None),
        ] {
            version.max_model_len = len;
            assert_eq!(shorter(&version, holds), most, "{len}");
        }
    }

    /// Two models can give one id, and a record can have two clusters.
    #[test]
    fn a_decision_never_takes_the_id_of_another() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
        let (mut record, _) = Snapshot::from_dir(&root).unwrap();
        let lab = Name::new("lab").unwrap();
        let charter = record.charters[&lab].clone();
        let mut model = record.platforms[&lab].models[0].clone();
        let version = model.versions[0].clone();
        let fails = Fails {
            kind: Kind::Unknown,
            why: "why".into(),
            ops: None,
            holds: None,
        };
        let made = Made {
            set: "set".into(),
            image: "image".into(),
        };
        let mut ids = std::collections::BTreeSet::new();
        for (cluster, team, name) in [
            ("lab", "a-b", "c"),
            ("lab", "a", "b-c"),
            ("other", "a", "b-c"),
        ] {
            let cluster = Name::new(cluster).unwrap();
            (model.team, model.name) = (Name::new(team).unwrap(), Name::new(name).unwrap());
            let ask = |record: &Snapshot| {
                let made = &made;
                asked(
                    record, &cluster, &charter, &model, &version, &fails, made, None,
                )
                .unwrap()
            };
            let (id, mut decision) = ask(&record).unwrap();
            assert!(ids.insert(id.clone()), "{id}");
            record.decisions.insert(id.clone(), decision.clone());
            assert_eq!(ask(&record), None, "it is asked once");
            decision.withdrawn = Some(Withdrawn {
                at: crate::now(),
                why: "why".into(),
            });
            record.decisions.insert(id, decision);
            assert_eq!(number(&record, &cluster, &model, &version), 2);
        }
    }
}
