// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The GPU time that proofs of a team's models may take in a week
//! (`allocations.<team>.proofs.gpuHoursPerWeek`), and what they took in the last
//! seven days by the changelog. A charter without that field sets no limit
//! here: ops approved the proof with the version, which the gate asks them for.

use jiff::SignedDuration;
use tenir_record::charter::Charter;
use tenir_record::values::Timestamp;
use tenir_record::{Name, Snapshot};

use super::super::proof::gpu_seconds_of;

const WEEK: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Seconds of GPU time as hours, rounded up to a tenth.
pub(super) fn hours(seconds: u64) -> String {
    let tenths = seconds.div_ceil(360);
    match tenths % 10 {
        0 => (tenths / 10).to_string(),
        part => format!("{}.{part}", tenths / 10),
    }
}

/// Why the next part of a proof has no room in the week, in seconds of GPU
/// time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Room {
    limit: u64,
    spent: u64,
    needs: u64,
    /// When it has room by itself, if it ever does.
    at: Option<Timestamp>,
}

impl Room {
    /// Nothing where `needs` more seconds fit, or where there is no limit.
    /// `open` is what the proofs of the team took that no entry has yet.
    pub(super) fn lacks(
        record: &Snapshot,
        cluster: &Name,
        charter: &Charter,
        team: &Name,
        open: u64,
        needs: u64,
        now: Timestamp,
    ) -> Option<Self> {
        let proofs = charter.team_allocation(team)?.proofs.as_ref()?;
        let limit = u64::from(proofs.gpu_hours_per_week) * 3_600;
        let mut took: Vec<(jiff::Timestamp, u64)> = record
            .changelog
            .iter()
            .filter(|((of, _), entry)| {
                of == cluster && entry.workloads.iter().any(|w| w.team == *team)
            })
            .filter_map(|(_, entry)| {
                let finished = entry.steps.iter().filter_map(|s| s.finished_at);
                let finished = finished.map(|at| at.as_jiff()).max()?;
                Some((finished.checked_add(WEEK).ok()?, gpu_seconds_of(entry)?))
            })
            .filter(|(until, _)| *until > now.as_jiff())
            .collect();
        took.sort_unstable();
        let spent = took.iter().map(|(_, seconds)| seconds).sum::<u64>() + open;
        let fits = |spent: u64| spent.saturating_add(needs) <= limit;
        if fits(spent) {
            return None;
        }
        let mut left = spent;
        let mut at = took.iter().filter_map(|(until, seconds)| {
            left -= seconds;
            fits(left).then(|| Timestamp::from_jiff(*until))
        });
        Some(Self {
            limit,
            spent,
            needs,
            at: at.next(),
        })
    }

    pub(super) fn words(&self, team: &Name) -> String {
        format!(
            "the charter gives {team} {} GPU-hours a week for proofs, those of the last seven days took {}, and the next part of this one takes up to {}",
            hours(self.limit),
            hours(self.spent),
            hours(self.needs)
        )
    }

    /// When it goes on by itself, as a sentence.
    pub(super) fn when(&self, team: &Name) -> String {
        let field = format!("`allocations.{team}.proofs.gpuHoursPerWeek`");
        match self.at {
            Some(at) => format!(
                "The week has room for it from {at} on when no other proof goes first, or once ops raise {field}."
            ),
            None => format!(
                "That part alone takes more than what a week has, so it has room only once ops raise {field}."
            ),
        }
    }
}
