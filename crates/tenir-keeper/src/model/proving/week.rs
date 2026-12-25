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

/// The same with their unit: `1 GPU-hour`, `2.5 GPU-hours`.
pub(super) fn gpu_hours(seconds: u64) -> String {
    match hours(seconds).as_str() {
        "1" => "1 GPU-hour".to_owned(),
        hours => format!("{hours} GPU-hours"),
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
    /// `open` is what the parts of the team's proofs took that no entry has yet,
    /// each with when it was over. They leave the week as those of an entry do.
    pub(super) fn lacks(
        record: &Snapshot,
        cluster: &Name,
        charter: &Charter,
        team: &Name,
        open: &[(Timestamp, u64)],
        needs: u64,
        now: Timestamp,
    ) -> Option<Self> {
        let proofs = charter.team_allocation(team)?.proofs.as_ref()?;
        let limit = u64::from(proofs.gpu_hours_per_week) * 3_600;
        let mut took: Vec<(jiff::Timestamp, u64)> =
            record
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
                .chain(open.iter().filter_map(|(at, seconds)| {
                    Some((at.as_jiff().checked_add(WEEK).ok()?, *seconds))
                }))
                .filter(|(until, _)| *until > now.as_jiff())
                .collect();
        took.sort_unstable();
        let spent = took.iter().map(|(_, seconds)| seconds).sum::<u64>();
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
            "the charter gives {team} {} a week for proofs, those of the last seven days took {}, and the next part of this one takes about {}",
            gpu_hours(self.limit),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// What a proof itself took leaves the week as anything else does, and only
    /// a part that is larger than a week has never has room by itself.
    #[test]
    fn the_week_forgets_the_parts_of_an_open_proof_too() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-with-volumes");
        let (record, _) = Snapshot::from_dir(&root).unwrap();
        let name = |name: &str| Name::new(name).unwrap();
        let (lab, growth) = (name("lab"), name("growth"));
        let now = Timestamp::parse("2026-12-20T12:00:00Z").unwrap();
        let days_ago = |days: i64| {
            let ago = SignedDuration::from_hours(days * 24);
            Timestamp::from_jiff(now.as_jiff() - ago)
        };
        // The charter gives 40 hours a week.
        let hour = 3_600;
        let lacks = |open: &[(Timestamp, u64)], needs: u64| {
            let charter = &record.charters[&lab];
            Room::lacks(&record, &lab, charter, &growth, open, needs * hour, now)
        };
        assert_eq!(lacks(&[(days_ago(8), 39 * hour)], 10), None);
        let room = lacks(&[(days_ago(8), 39 * hour), (days_ago(5), 35 * hour)], 10).unwrap();
        assert_eq!(room.spent, 35 * hour);
        let at = Timestamp::parse("2026-12-22T12:00:00Z").unwrap();
        assert_eq!(room.at, Some(at));
        assert!(!room.when(&growth).contains("alone"));
        assert!(lacks(&[], 41).unwrap().when(&growth).contains("alone"));
        assert_eq!(
            (gpu_hours(hour), gpu_hours(9_000)),
            ("1 GPU-hour".into(), "2.5 GPU-hours".into())
        );
    }
}
