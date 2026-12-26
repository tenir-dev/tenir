// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the pages read from the record, as the keeper's last tick read it:
//! where a workload is placed, when it runs next, what is on its way, its
//! proofs and the versions that ran.

use jiff::Timestamp;
use tenir_api::leaving;
use tenir_record::changelog::{ChangelogEntry, Outcome};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::platform::{Placed, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

/// The record, for one cluster.
pub struct Facts<'a> {
    pub record: &'a Snapshot,
    pub cluster: Option<Name>,
    pub now: Timestamp,
}

/// The record's facts for `cluster`.
pub fn record_facts<'a>(record: &'a Snapshot, cluster: &str) -> Facts<'a> {
    Facts {
        record,
        cluster: Name::new(cluster).ok(),
        now: Timestamp::now(),
    }
}

/// A moment of the record, in UTC: `Mon 30 Nov, 07:00 UTC`.
pub fn day(at: Timestamp) -> String {
    at.strftime("%a %-d %b, %H:%M UTC").to_string()
}

impl<'a> Facts<'a> {
    pub fn charter(&self) -> Option<&'a Charter> {
        match &self.cluster {
            Some(cluster) => self.record.charters.get(cluster),
            None => None,
        }
    }

    pub fn platform(&self) -> Option<&'a Platform> {
        match &self.cluster {
            Some(cluster) => self.record.platforms.get(cluster),
            None => None,
        }
    }

    /// The workload's files on the record's main branch.
    pub fn file(&self, workload: &str) -> Option<&'a WorkloadDir> {
        let w = WorkloadRef::parse(workload).ok()?;
        self.record.workloads.get(&w)
    }

    /// What the workload is: by its file, and before that is on main, by what
    /// the keeper says of it.
    pub fn kind(&self, view: &crate::keeper::Workload) -> Option<WorkloadType> {
        let file = self.file(&view.workload);
        file.map(|dir| dir.workload.workload_type)
            .or_else(|| serde_json::from_value(view.kind.clone().into()).ok())
    }

    /// Where the workload is placed on this cluster.
    pub fn placed(&self, workload: &str) -> Option<&'a Placed> {
        let w = WorkloadRef::parse(workload).ok()?;
        self.platform()?.workloads.iter().find(|p| p.workload == w)
    }

    /// When the workload's schedule starts its next run, while it is
    /// placed and not paused.
    pub fn next_run(&self, workload: &str) -> Option<Timestamp> {
        let placed = self.placed(workload)?;
        if placed.paused {
            return None;
        }
        let schedule = placed.schedule.as_ref()?;
        let next = schedule.next_after(self.now.as_second())?;
        Timestamp::from_second(next).ok()
    }

    /// When a draft's period ends.
    pub fn draft_ends(&self, workload: &str) -> Option<Timestamp> {
        let placed = self.placed(workload)?;
        let at = placed.placed_at.as_ref()?.as_jiff();
        let lasts = self.charter()?.draft_allocation()?.expires_after.as_ref()?;
        let seconds = i64::try_from(lasts.seconds()).ok()?;
        at.checked_add(jiff::SignedDuration::from_secs(seconds))
            .ok()
    }

    /// The changelog's entries of this cluster, the latest first.
    pub fn entries(&self) -> Vec<(&'a str, &'a ChangelogEntry)> {
        let mut entries: Vec<(&str, &ChangelogEntry)> = self
            .record
            .changelog
            .iter()
            .filter(|((c, _), _)| Some(c) == self.cluster.as_ref())
            .map(|((_, id), entry)| (id.as_str(), entry))
            .collect();
        entries.sort_by(|a, b| b.1.opened_at.cmp(&a.1.opened_at).then(b.0.cmp(a.0)));
        entries
    }

    /// The workload's proofs, the latest first: one entry for each wrapped
    /// image that its scenarios proved, or are proving.
    pub fn proofs(&self, workload: &str) -> Vec<(&'a str, &'a ChangelogEntry)> {
        let prefix = workload.replace('/', "-");
        self.entries()
            .into_iter()
            .filter(|(id, entry)| {
                entry.summary.starts_with("Prove ")
                    && entry.workloads.iter().any(|w| w.to_string() == workload)
                    && id.contains(&format!("prove-{prefix}-"))
            })
            .collect()
    }

    /// The open changes that touch the workload: the changelog's entries
    /// still under way that name it.
    pub fn changing(&self, workload: &str) -> Vec<(&'a str, &'a ChangelogEntry)> {
        self.entries()
            .into_iter()
            .filter(|(_, entry)| {
                entry.outcome.is_none()
                    && !entry.summary.starts_with("Prove ")
                    && entry.workloads.iter().any(|w| w.to_string() == workload)
            })
            .collect()
    }

    /// What is on its way for a workload, in a few words each: a new
    /// version proven beside this one, a draft's end, paused runs, the next
    /// run.
    pub fn on_its_way(&self, workload: &str, state: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let Some(placed) = self.placed(workload) else {
            return lines;
        };
        if let Some(next) = &placed.next {
            let progress = self
                .proofs(workload)
                .into_iter()
                .find(|(_, e)| e.outcome.is_none() && e.reason.contains(&next.image.to_string()))
                .map(|(_, e)| {
                    e.steps
                        .iter()
                        .map(|s| s.summary.clone())
                        .collect::<Vec<_>>()
                        .join("; ")
                });
            lines.push(match progress {
                Some(steps) if !steps.is_empty() => {
                    format!("a new version is being proven beside this one: {steps}")
                }
                _ => "a new version is being proven beside this one".to_owned(),
            });
        }
        if state == "draft"
            && let Some(ends) = self.draft_ends(workload)
        {
            lines.push(format!("its draft period ends on {}", day(ends)));
        }
        if placed.paused {
            lines.push("its runs are paused while a decision about it is open".to_owned());
        } else if let Some(next) = self.next_run(workload) {
            lines.push(format!("next run {}", day(next)));
        }
        lines
    }
}

/// Whether `workload` is a model, or was one: by its file, by its entry on the
/// platform, or by the note that is left of it.
pub fn is_model(record: &Snapshot, workload: &WorkloadRef) -> bool {
    let mut notes = record.platforms.values().flat_map(|p| &p.retired_models);
    leaving::is_model(record, workload)
        || leaving::placed(record, workload).is_some()
        || notes.any(|note| note.workload() == *workload)
}

/// Whether a proof entry kept its promise, in a word.
pub fn proof_word(entry: &ChangelogEntry) -> &'static str {
    match entry.outcome {
        None => "being proven",
        Some(Outcome::Done) => "kept",
        Some(_) => "not kept",
    }
}
