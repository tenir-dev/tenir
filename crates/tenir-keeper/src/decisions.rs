// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Decisions, in two forms shown as one list. A change that needs a crew is
//! a pull request that waits for that crew. A choice between options is a
//! file under `decisions/` that the crew answers. Each decision has one
//! owner, is opened once for the same cause, and names the fallback that
//! applies meanwhile.

use serde::{Deserialize, Serialize};
use tenir_githost::{ChangeStatus, Gate};
use tenir_record::charter::Charter;
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption};
use tenir_record::platform::Placed;
use tenir_record::values::Timestamp;
use tenir_record::workload::WhileOpen;
use tenir_record::{ChangeClass, Name, Snapshot, Version};

use crate::checks::run::{Cause, RunCheck};

/// One item of the list: a change that waits for a crew, or a choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "form")]
pub enum Item {
    Change {
        change: u64,
        title: String,
        /// Who it waits for, as the gate says.
        waits_for: String,
        /// Its kind in words, such as "a new team": [`kinds`].
        #[serde(default)]
        kind: String,
    },
    Choice {
        id: String,
        owner: String,
        question: String,
        options: Vec<String>,
        fallback: String,
        opened_at: String,
        /// The open pull requests that hold an answer to it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answered_in: Vec<u64>,
    },
}

/// Every open decision for `cluster`: Tenir's changes that wait for a crew,
/// and the unanswered choices.
pub fn list(record: &Snapshot, cluster: &Name, changes: &[ChangeStatus]) -> Vec<Item> {
    let mut items: Vec<Item> = changes
        .iter()
        .filter_map(|c| match &c.gate {
            // Whether it needs an approval, and whose, only the gate says.
            Gate::Pending => Some(Item::Change {
                change: c.change.number,
                title: c.title.clone(),
                waits_for: tenir_chat::words::THE_VERDICT.into(),
                kind: String::new(),
            }),
            Gate::Failed { summary } if summary.contains("approval from") => Some(Item::Change {
                change: c.change.number,
                title: c.title.clone(),
                waits_for: summary
                    .lines()
                    .filter(|l| l.contains("approval from"))
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("; "),
                kind: kinds(summary),
            }),
            _ => None,
        })
        .collect();
    items.extend(
        record
            .decisions
            .iter()
            .filter(|(_, d)| &d.cluster == cluster && d.is_open())
            .map(|(id, d)| Item::Choice {
                id: id.to_string(),
                owner: d.owner.to_string(),
                question: d.question.clone(),
                options: d
                    .options
                    .iter()
                    .map(|o| format!("{}: {} ({})", o.id, o.summary, o.cost))
                    .collect(),
                fallback: d.fallback.clone(),
                opened_at: d.opened_at.to_string(),
                answered_in: Vec::new(),
            }),
    );
    items
}

/// Names, on each open decision, the pull requests that hold an answer to
/// it, by the branch a person's answer comes from. `open` is every open
/// pull request's branch and number.
pub fn name_answers(items: &mut [Item], open: &[(String, u64)]) {
    for item in items {
        if let Item::Choice {
            id, answered_in, ..
        } = item
        {
            let branch = format!("decide/{id}/");
            answered_in.extend(
                open.iter()
                    .filter(|(from, _)| from.starts_with(&branch))
                    .map(|(_, number)| number),
            );
            answered_in.sort_unstable();
        }
    }
}

/// The kinds of a change that waits, in words, from the gate's report on
/// it: the class of each part that waits for an approval, such as "a new
/// team", never the charter's key. Empty when the report names no class.
pub fn kinds(summary: &str) -> String {
    let mut kinds: Vec<&'static str> = Vec::new();
    for line in summary.lines().map(str::trim) {
        // "waiting  platform/lab/platform.yaml [team, undo revert]:", or the
        // reason of an approval it waits for, "authority.team is ask".
        let key = if let Some(rest) = line.strip_prefix("waiting") {
            rest.rsplit_once('[')
                .and_then(|(_, class)| class.split([',', ']']).next())
        } else if line.contains("approval from") {
            line.split_once("authority.")
                .and_then(|(_, class)| class.split(' ').next())
        } else {
            None
        };
        if let Some(class) = key.and_then(|k| k.trim().parse::<ChangeClass>().ok()) {
            let words = class.in_words();
            if !kinds.contains(&words) {
                kinds.push(words);
            }
        }
    }
    kinds.join("; ")
}

/// Whether a decision for `cause` is open on `cluster`.
pub fn is_open(record: &Snapshot, cluster: &Name, cause: &str) -> bool {
    record
        .decisions
        .values()
        .any(|d| &d.cluster == cluster && d.cause == cause && d.is_open())
}

/// Whether a decision settles `cause` on `cluster`: one is open, or one
/// was answered after `since`, when the workload it is about was placed as
/// it is now. An answer settles its cause; a new version asks afresh. A
/// withdrawal settles nothing: a cause that comes back asks again.
pub fn settled(record: &Snapshot, cluster: &Name, cause: &str, since: Option<Timestamp>) -> bool {
    record.decisions.values().any(|d| {
        &d.cluster == cluster
            && d.cause == cause
            && (d.is_open() || (d.answer.is_some() && since.is_none_or(|at| d.opened_at >= at)))
    })
}

/// Why a decision about a refused host no longer stands, if it does not:
/// the workload's last judged run started after the decision was opened,
/// and nothing refused it at its reach. Ops may have added the host to the
/// reach, or its team shipped an image that no longer calls it.
pub fn reach_gone(decision: &Decision, runs: &[RunCheck]) -> Option<String> {
    if !decision.is_open() || !decision.cause.starts_with("reach/") {
        return None;
    }
    let workload = decision.about.as_ref()?;
    let run = runs.iter().find(|r| &r.workload == workload)?;
    let started = Timestamp::parse(run.started.as_deref()?).ok()?;
    (started > decision.opened_at && !refused_at_reach(run))
        .then(|| format!("The run {} of {workload} was not refused a host.", run.job))
}

/// Whether a run was refused at its reach: the egress gateway refused it a
/// host, or the sandbox did not resolve one that its reach does not name.
fn refused_at_reach(run: &RunCheck) -> bool {
    !run.result.refused_hosts.is_empty()
        || run.findings.iter().any(|f| f.cause == Cause::Refused)
        || matches!(
            run.diagnosis.as_ref().map(|d| &d.origin),
            Some(crate::diagnose::Origin::Reach { .. })
        )
}

/// Whether a placed workload is to be paused: its crew answered the last
/// decision about it since it was placed with `pause`, or one is open and
/// its `whileOpen` is `pause`.
pub fn pausing(record: &Snapshot, cluster: &Name, placed: &Placed, while_open: WhileOpen) -> bool {
    let mut about: Vec<&Decision> = record
        .decisions
        .values()
        .filter(|d| {
            &d.cluster == cluster
                && d.about.as_ref() == Some(&placed.workload)
                && placed.placed_at.is_none_or(|at| d.opened_at >= at)
        })
        .collect();
    about.sort_by_key(|d| d.opened_at);
    let open = about.iter().any(|d| d.is_open());
    let answered_pause = about
        .iter()
        .rev()
        .find_map(|d| d.answer.as_ref())
        .is_some_and(|a| a.option.as_str() == PAUSE);
    answered_pause || (open && while_open == WhileOpen::Pause)
}

/// The option that pauses the workload a decision is about.
pub const PAUSE: &str = "pause";

/// The option to pause `name` until its team changes it.
fn pause(name: &str) -> DecisionOption {
    option(
        PAUSE,
        format!("Pause {name}'s schedule until its team changes it."),
        "It does not run until a new version is placed.".into(),
    )
}

/// What applies while a decision about `name` is open: `otherwise`, unless
/// its `whileOpen` pauses it.
fn meanwhile(name: &str, while_open: WhileOpen, otherwise: String) -> String {
    match while_open {
        WhileOpen::KeepLastVersion => otherwise,
        WhileOpen::Pause => format!("{name} runs no more until this is answered."),
    }
}

/// The option chosen in the answered decision for a cause.
pub fn answer(record: &Snapshot, cluster: &Name, cause: &str) -> Option<String> {
    record
        .decisions
        .values()
        .filter(|d| &d.cluster == cluster && d.cause == cause)
        .find_map(|d| d.answer.as_ref().map(|a| a.option.to_string()))
}

/// The decision a new version that fails its scenarios needs, with the stem
/// of its id: the team's, while the running version keeps running.
pub fn for_version(
    running: &Placed,
    candidate: &Placed,
    failed: &[String],
    cluster: &Name,
    at: Timestamp,
) -> (String, Decision) {
    let w = &running.workload;
    let old = crate::checks::scenario::short(&running.image);
    let new = crate::checks::scenario::short(&candidate.image);
    (
        format!("{}-{}-version", w.team, w.name),
        Decision {
            kind: DecisionKind::Decision,
            version: Version::V1alpha1,
            cluster: cluster.clone(),
            owner: Crew::Team(w.team.clone()),
            cause: version_cause(candidate),
            about: Some(w.clone()),
            question: format!(
                "The new version of {} ({new}) fails its scenarios: {}.",
                w.name,
                failed.join("; ")
            ),
            options: vec![
                option(
                    "keep-last-version",
                    format!("Keep running {old}."),
                    "The new version waits until the workload changes again.".into(),
                ),
                option(
                    "use-new-version",
                    format!("Switch to {new} anyway."),
                    "Runs may fail as its scenarios did.".into(),
                ),
            ],
            fallback: format!("{} keeps running {old}.", w.name),
            opened_at: at,
            answer: None,
            withdrawn: None,
        },
    )
}

/// What a decision about a new version is about.
pub fn version_cause(candidate: &Placed) -> String {
    let w = &candidate.workload;
    format!(
        "version/{}/{}/{}",
        w.team,
        w.name,
        crate::checks::scenario::short(&candidate.image)
    )
}

fn option(id: &str, summary: String, cost: String) -> DecisionOption {
    DecisionOption {
        id: Name::new(id).unwrap_or_else(|e| unreachable!("{e}")),
        summary,
        cost,
    }
}

const MIB: u64 = 1 << 20;

fn mebibytes(q: &tenir_record::values::Quantity) -> u64 {
    u64::try_from(q.millis() / 1000).unwrap_or(u64::MAX) / MIB
}

/// The decision a failing run needs when Tenir may not repair it, with the
/// stem of its id: a refused host is ops' reach; more memory than the team
/// has left is the team's; runs that keep failing after the retries are the
/// team's.
#[allow(clippy::too_many_arguments)]
pub fn for_run(
    check: &RunCheck,
    placed: &Placed,
    platform: &[Placed],
    while_open: WhileOpen,
    charter: &Charter,
    cluster: &Name,
    attempts: u32,
    at: Timestamp,
) -> Option<(String, Decision)> {
    let w = &check.workload;
    let causes = check.causes();
    if causes.is_empty() {
        return None;
    }
    let decision = |owner, cause: String, question: String, options, fallback: String| Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner,
        cause,
        about: Some(w.clone()),
        question,
        options,
        fallback,
        opened_at: at,
        answer: None,
        withdrawn: None,
    };
    // The hosts the gateway refused, or else the one the sandbox did not
    // resolve because the reach does not name it.
    let unnamed: Vec<String> = if check.result.refused_hosts.is_empty() {
        match check.diagnosis.as_ref().map(|d| &d.origin) {
            Some(crate::diagnose::Origin::Reach { host }) if !host.is_empty() => vec![host.clone()],
            _ => Vec::new(),
        }
    } else {
        check.result.refused_hosts.clone()
    };
    if !unnamed.is_empty() {
        let hosts = tenir_secrets::filter(&unnamed.join(", ")).text;
        return Some((
            format!("{}-{}-reach", w.team, w.name),
            decision(
                Crew::Ops,
                // One cause for the workload's reach, whichever host a run
                // was refused: a new host on each run asks nothing new.
                format!("reach/{}/{}", w.team, w.name),
                // Tenir never changes a charter: adding a host to the
                // reach is ops' own change, not an option Tenir carries out.
                format!(
                    "{} calls {hosts}, which {}'s reach does not list. Ops can add it to the reach in the charter.",
                    w.name, w.team
                ),
                // What the runs show is that they fail where they call the
                // host; that the reach refused it is not always recorded.
                vec![
                    option(
                        "refuse",
                        "Keep the reach as it is.".into(),
                        format!("Its runs keep failing if they still call {hosts}."),
                    ),
                    pause(w.name.as_str()),
                ],
                meanwhile(
                    w.name.as_str(),
                    while_open,
                    format!("Runs continue, and the reach still does not name {hosts}."),
                ),
            ),
        ));
    }
    if causes.contains(&Cause::Memory) {
        let limit = mebibytes(&placed.allocation.memory);
        let wanted =
            (crate::checks::run::used_mebibytes(&check.result, placed) as f64 * 1.5).ceil() as u64;
        let share = charter
            .allocations
            .get(&w.team)
            .map_or(0, |a| mebibytes(&a.memory));
        let taken: u64 = platform
            .iter()
            .filter(|p| p.workload.team == w.team)
            .map(|p| mebibytes(&p.allocation.memory) * u64::from(p.allocation.at_once))
            .sum();
        let left = share.saturating_sub(taken);
        return Some((
            format!("{}-{}-memory", w.team, w.name),
            decision(
                Crew::Team(w.team.clone()),
                format!("allocation/{}/{}/memory", w.team, w.name),
                format!(
                    "{} needs {wanted}Mi per run, and {} has {left}Mi of its {share}Mi left. Ops can raise {}'s allocation by {}Mi in the charter.",
                    w.name,
                    w.team,
                    w.team,
                    wanted.saturating_sub(limit + left)
                ),
                vec![
                    option(
                        "keep-limit",
                        format!("Keep {limit}Mi per run."),
                        "Runs end at the limit and may fail.".into(),
                    ),
                    pause(w.name.as_str()),
                ],
                meanwhile(
                    w.name.as_str(),
                    while_open,
                    format!("Runs continue at {limit}Mi."),
                ),
            ),
        ));
    }
    if attempts >= crate::repair::RUNS_AGAIN {
        let found: Vec<&str> = check.findings.iter().map(|f| f.evidence.as_str()).collect();
        let started = check
            .diagnosis
            .as_ref()
            .map(|d| format!(" Where it started: {}.", d.because))
            .unwrap_or_default();
        let fallback = meanwhile(
            w.name.as_str(),
            while_open,
            format!("{} keeps running as it is.", w.name),
        );
        return Some((
            format!("{}-{}-failing", w.team, w.name),
            decision(
                Crew::Team(w.team.clone()),
                format!("run/{}/{}/failing", w.team, w.name),
                format!(
                    "The runs of {} keep failing after {} more tries: {}.{started}",
                    w.name,
                    crate::repair::RUNS_AGAIN,
                    found.join("; ")
                ),
                vec![
                    option(
                        "keep",
                        "Keep it as it is.".into(),
                        "Its runs may keep failing.".into(),
                    ),
                    pause(w.name.as_str()),
                ],
                fallback,
            ),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_that_waits_is_named_by_its_kind_in_words() {
        // The gate's report, as tenir verify writes it.
        let report = "tenir verify: failed: 1 of 2 changes are not allowed yet\n\
                      author: tenir[bot]; approvals: none\n\
                      \n\
                      changes:\n  \
                      allowed  workloads/growth/weekly-digest.yaml [workload-same-version]: authority.workload-same-version is alone\n  \
                      waiting  platform/lab/platform.yaml [team, undo revert]:\n             \
                      approval from ops (avery): authority.team is ask\n";
        assert_eq!(kinds(report), "a new team");
        // The reason alone, as an older report says it.
        assert_eq!(
            kinds(
                "tenir verify\n  waits for approval from ops (a-login): authority.reach is ask\n"
            ),
            "a new host or credential"
        );
        // Two parts that wait, each said once.
        assert_eq!(
            kinds(
                "  waiting  platform/lab/platform.yaml [platform-install, undo backup]:\n    \
                 approval from ops (avery): it cannot be undone, so it always goes to ops\n  \
                 waiting  workloads/growth/x.yaml [workload-new-version]:\n    \
                 approval from team growth (alice): a new version of a workload is its owner's to accept\n"
            ),
            "the first install of a component; a new version of a workload"
        );
        assert_eq!(kinds("the charter is not Tenir's to change"), "");
    }
}
