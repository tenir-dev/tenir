// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The changelog entry of a change: opened with its first step, a step
//! finished with its checks' evidence and the next one started, and an
//! outcome when the change is done, undone or declined.

use tenir_record::changelog::{ChangelogKind, CheckRecord, Outcome, Rule, Step, StepResult};
use tenir_record::charter::Authority;
use tenir_record::platform::Phase;
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, ChangelogEntry, Charter, Name, UndoKind, Version};

use crate::plan::{Planned, PlannedStep, Settings};

/// The class of a whole change: an install, or the strictest of its steps.
pub fn class_of(planned: &Planned) -> ChangeClass {
    match planned.phase {
        Phase::Install => ChangeClass::PlatformInstall,
        Phase::Remove => ChangeClass::PlatformRemove,
        Phase::Upgrade => planned
            .steps
            .iter()
            .map(|s| s.class)
            .max()
            .unwrap_or(ChangeClass::PlatformUpgrade),
    }
}

pub fn undo_of(planned: &Planned) -> UndoKind {
    planned
        .steps
        .iter()
        .map(|s| s.undo)
        .max()
        .unwrap_or(UndoKind::Revert)
}

pub fn opened(
    planned: &Planned,
    charter: &Charter,
    first: &PlannedStep,
    now: Timestamp,
) -> ChangelogEntry {
    let class = class_of(planned);
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    let verb = match planned.phase {
        Phase::Install => "Install",
        Phase::Upgrade => "Move",
        Phase::Remove => "Remove",
    };
    ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!(
            "{verb} {} {}",
            planned.component.name, planned.component.version
        ),
        reason: planned.component.reason.clone(),
        class,
        undo: undo_of(planned),
        rule: Rule {
            field: format!(
                "authority.{}",
                serde_json::to_value(class)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            ),
            authority,
        },
        workloads: planned.component.workloads.clone(),
        opened_at: now,
        steps: vec![started(first, now)],
        approvals: Vec::new(),
        outcome: None,
    }
}

/// The entry of a settings change, opened at `first`. Its class is the
/// last, in `ChangeClass`'s declaration order, of its parameters' and of the
/// pack's step it goes through when it pauses the schedules: a label for the
/// entry, not a judgement of which is stricter, since no order of classes
/// exists; the gate judges each parameter and the step by its own class.
/// Its undo is a revert of the parameters, as each parameter's change
/// says, whatever the pack's upgrade step it goes through undoes by: the
/// version does not move, and nothing is restored.
pub fn settings_opened(
    settings: &Settings,
    charter: &Charter,
    first: &PlannedStep,
    now: Timestamp,
) -> ChangelogEntry {
    let class = settings.class().max(first.class);
    let undo = settings.undo();
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Change {}'s settings", settings.component.name),
        reason: settings.component.reason.clone(),
        class,
        undo,
        rule: Rule {
            field: format!(
                "authority.{}",
                serde_json::to_value(class)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            ),
            authority,
        },
        workloads: settings.component.workloads.clone(),
        opened_at: now,
        steps: vec![started(first, now)],
        approvals: Vec::new(),
        outcome: None,
    }
}

pub fn started(step: &PlannedStep, now: Timestamp) -> Step {
    Step {
        id: Name::new(step.id.as_str()).expect("a step id is a name"),
        summary: format!("The {} step", step.id),
        change: None,
        revision: None,
        started_at: now,
        finished_at: None,
        result: None,
        checks: Vec::new(),
    }
}

/// Finishes the step under way with its result and evidence.
pub fn finish(
    entry: &mut ChangelogEntry,
    step: &str,
    result: StepResult,
    checks: Vec<CheckRecord>,
    revision: &str,
    now: Timestamp,
) {
    if let Some(found) = entry
        .steps
        .iter_mut()
        .rev()
        .find(|s| s.id.as_str() == step && s.finished_at.is_none())
    {
        found.finished_at = Some(now);
        found.result = Some(result);
        found.checks = checks;
        found.revision = Some(revision.to_owned());
    }
}

pub fn close(entry: &mut ChangelogEntry, outcome: Outcome) {
    entry.outcome = Some(outcome);
}
