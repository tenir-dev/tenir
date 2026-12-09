// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names of actors, as the door reads them (design 19.3).
//!
//! Every actor Tenir names is `<workload>--<suffix>`: the workload's name,
//! whole, two hyphens and a suffix that holds no `--` and does not begin with
//! `-`. A run is `--<run id>`, a scenario run `--s<hash>-<run id>`, a trial
//! run `--t<number>-<run id>` and an agent's session `--<hash>`. The workload
//! is the text before the **last** `--`: a task named `nightly--x` runs as
//! `nightly--x--<run id>`, and reading up to the first `--` would admit it as
//! `nightly`. An actor whose name has no `--` belongs to no workload.

use crate::name::Name;

/// What separates the workload's name from the suffix.
pub const SEPARATOR: &str = "--";

/// A run's id: its start time and four hexadecimal digits, as
/// `20261120t070003-7f3a`.
pub const RUN_ID_LEN: usize = 20;

/// The longest suffix Tenir gives a run that is not the workload's own: a
/// scenario's, `s`, six hexadecimal digits, a hyphen and the run id, and a
/// trial's, `t`, up to six digits of the pull request's number (a number of
/// seven digits is past what this holds: such a run's actor is named like one
/// whose name does not fit), a hyphen and the run id.
pub const LONGEST_RUN_SUFFIX: usize = 1 + 6 + 1 + RUN_ID_LEN;

/// The longest name a workload can have and still carry it whole in every
/// actor its runs have: 63, the most a Kubernetes name holds, less the
/// separator and the longest suffix. A task with a longer name still runs, as
/// on `main`: a plain run whose name with `--` would pass 63 is named with one
/// hyphen, and a scenario's or a trial's run with the workload's name cut.
/// Such an actor holds no `--` that Tenir put there, so the door reads it as
/// belonging to no workload, and it cannot call an agent: the gate refuses a
/// task with such a name only when it reaches agents.
pub const WORKLOAD_NAME_MAX_FOR_RUNS: usize = Name::MAX - SEPARATOR.len() - LONGEST_RUN_SUFFIX;

/// Whether `suffix` is one that Tenir names an actor with: it holds no `--`,
/// does not begin or end with `-`, and has only the characters of a name.
pub fn is_suffix(suffix: &str) -> bool {
    !suffix.is_empty()
        && !suffix.contains(SEPARATOR)
        && !suffix.starts_with('-')
        && !suffix.ends_with('-')
        && suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The workload's name and the suffix of an actor's name, split at the last
/// `--`. `None` when the name has none, or when what comes before it is not a
/// workload's name or what follows it is not a suffix: such an actor belongs
/// to no workload.
pub fn split(actor: &str) -> Option<(&str, &str)> {
    let at = actor.rfind(SEPARATOR)?;
    let (workload, suffix) = (&actor[..at], &actor[at + SEPARATOR.len()..]);
    (Name::new(workload).is_ok() && is_suffix(suffix)).then_some((workload, suffix))
}

/// The workload an actor belongs to: the text before the last `--` of its
/// name.
pub fn workload_of(actor: &str) -> Option<&str> {
    split(actor).map(|(workload, _)| workload)
}

/// An actor's name from the workload's, whole, and a suffix. `None` when the
/// suffix is not one or the name would be longer than 63: a name is never
/// cut.
pub fn name(workload: &str, suffix: &str) -> Option<String> {
    let actor = format!("{workload}{SEPARATOR}{suffix}");
    (is_suffix(suffix) && Name::new(workload).is_ok() && actor.len() <= Name::MAX).then_some(actor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "20261120t070003-7f3a";

    #[test]
    fn the_workload_is_the_text_before_the_last_double_hyphen() {
        for (actor, workload, suffix) in [
            ("nightly--20261120t070003-7f3a", "nightly", ID),
            ("nightly--x--20261120t070003-7f3a", "nightly--x", ID),
            (
                "my-nightly-job--s1f2e3d-20261120t070003-7f3a",
                "my-nightly-job",
                "s1f2e3d-20261120t070003-7f3a",
            ),
            ("digest-bot--4be1a3c5d7e9", "digest-bot", "4be1a3c5d7e9"),
        ] {
            assert_eq!(split(actor), Some((workload, suffix)), "{actor}");
            assert_eq!(workload_of(actor), Some(workload));
        }
    }

    #[test]
    fn a_name_without_a_workload_and_a_suffix_belongs_to_nobody() {
        for actor in [
            "nightly",
            "nightly-20261120t070003-7f3a",
            "--x",
            "nightly--",
            // The text before the last `--` ends in a hyphen: no workload's name.
            "nightly---x",
            "nightly--x-",
            "NIGHTLY--x",
            "",
        ] {
            assert_eq!(workload_of(actor), None, "{actor:?}");
        }
    }

    #[test]
    fn a_name_is_built_whole_or_not_at_all() {
        assert_eq!(
            name("nightly--x", ID).as_deref(),
            Some("nightly--x--20261120t070003-7f3a")
        );
        assert_eq!(name("nightly", "a--b"), None);
        assert_eq!(name("nightly", "-a"), None);
        let long = "w".repeat(WORKLOAD_NAME_MAX_FOR_RUNS);
        let longest = format!("s1f2e3d-{ID}");
        assert_eq!(longest.len(), LONGEST_RUN_SUFFIX);
        let actor = name(&long, &longest).unwrap();
        assert_eq!(actor.len(), 63);
        assert_eq!(workload_of(&actor), Some(long.as_str()));
        assert_eq!(name(&format!("{long}w"), &longest), None);
    }

    #[test]
    fn the_longest_workload_name_a_run_carries_whole_is_33() {
        assert_eq!(WORKLOAD_NAME_MAX_FOR_RUNS, 33);
    }
}
