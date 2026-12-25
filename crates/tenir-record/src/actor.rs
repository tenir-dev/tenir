// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names of actors, as the door reads them.
//!
//! Every actor Tenir names is `<workload>--<suffix>`: the workload's name,
//! whole, two hyphens and a suffix that holds no `--` and does not begin with
//! `-`. A run is `--<run id>`, a scenario run `--s<hash>-<run id>`, a trial
//! run `--t<number>-<run id>` and an agent's session `--<hash>`. The workload
//! is the text before the **last** `--`: a task named `nightly--x` runs as
//! `nightly--x--<run id>`, and reading up to the first `--` would admit it as
//! `nightly`. An actor whose name has no `--` belongs to no workload.
//!
//! The session driver admits an actor as a caller only when its suffix also
//! has one of the shapes Tenir makes ([`made_by_tenir`]). The keeper's run ids
//! and the driver's session hashes are checked here, beside the shapes, so
//! that the names Tenir makes and the driver's reading of them cannot drift.

use crate::name::Name;

/// What separates the workload's name from the suffix.
pub const SEPARATOR: &str = "--";

/// The atespace where every team's trial runs live: the keeper's trials put
/// their tasks, gateways and workspaces there.
pub const TRIAL_ATESPACE: &str = "tenir-trial";

/// How long a lifetime, in seconds, the token Agent Substrate's egress mints
/// for an actor that calls the door asks for: the door's render writes it in
/// the egress rule, and the session driver refuses an actor's token that
/// lives longer. One constant for both.
pub const ACTOR_TOKEN_SECONDS: u32 = 900;

/// The atespace where the keeper's canary task runs: Agent Substrate's own
/// `default`.
pub const CANARY_ATESPACE: &str = "default";

/// Every atespace that Tenir names itself rather than after a team, with what
/// lives there. A team that has an agent gets an atespace named after it, and
/// its session driver edits that atespace and reads each actor there as its
/// team's workload; so the gate refuses an agent of a team named like one of
/// these. The packs that write such an atespace's access
/// policy name it in their templates too.
pub const TENIR_ATESPACES: &[(&str, &str)] = &[
    (TRIAL_ATESPACE, "where every team's trial runs live"),
    (CANARY_ATESPACE, "where the keeper's canary task runs"),
];

/// What lives in `atespace` if Tenir names it itself
/// ([`TENIR_ATESPACES`]), or `None` for an atespace Tenir does not name.
pub fn tenir_atespace(atespace: &str) -> Option<&'static str> {
    TENIR_ATESPACES
        .iter()
        .find(|(name, _)| *name == atespace)
        .map(|(_, holds)| *holds)
}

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
/// Such an actor holds no `--` that Tenir put there. Mostly the door then
/// reads it as belonging to no workload, but not always: a task whose own
/// name ends in one of Tenir's suffix shapes reads as a run of the shorter
/// name before its own `--` ([`Made`]). What keeps such a task from calling
/// an agent is the gate, which refuses a task with such a name when it
/// reaches agents, and the egress rule that carries a token to the door,
/// which only a task that reaches agents gets.
pub const WORKLOAD_NAME_MAX_FOR_RUNS: usize = Name::MAX - SEPARATOR.len() - LONGEST_RUN_SUFFIX;

/// Hex digits of the hash that names an agent's session: 80 bits. A session
/// of the serving route is `<agent>--<hash>`, a candidate session
/// `<agent>--p<hash>`.
///
/// **The hash is what makes a session its caller's, so it is long, and it
/// must never shrink**. A session's actor is found by its name
/// alone, since Substrate's actors carry no labels, and the name is a hash of
/// things a caller knows or chooses: the agent, the caller's own identity,
/// which the agent's file lists, and the session's name. With a short hash,
/// a listed caller that knows another caller's session name could search for
/// a session name of its own that gives the same actor, and get that
/// caller's files: at 48 bits that search is about 2^48 tries, a few
/// GPU-hours. At 80 bits it is out of reach. `<agent>--p<20 hex>` is 63
/// characters for an agent's longest name, 40 ([`SESSION_SUFFIX_MAX`]).
pub const SESSION_HASH_LEN: usize = 20;

/// The longest suffix of a session's actor: a candidate's, `p` and the hash.
pub const SESSION_SUFFIX_MAX: usize = 1 + SESSION_HASH_LEN;

// The longest agent's candidate session fits in a Kubernetes name: 40, `--`,
// `p` and 20 hexadecimal digits are 63.
const _: () =
    assert!(crate::agent::AGENT_NAME_MAX + SEPARATOR.len() + SESSION_SUFFIX_MAX <= Name::MAX);

/// What begins the suffix of a candidate session, before its
/// hash: `<agent>--p<hash>`. It is no hex digit, so a candidate session and a
/// serving one never share a name, and the driver tells them apart by the
/// name alone: Substrate's actors carry no labels.
pub const CANDIDATE_MARK: char = 'p';

/// The digits of a trial's pull request number that a trial's suffix
/// carries at most: `t` and six digits ([`LONGEST_RUN_SUFFIX`]).
pub const TRIAL_NUMBER_DIGITS_MAX: usize = 6;

/// The shapes of suffix that Tenir names actors with. The
/// session driver admits an actor as a workload only when its suffix has one
/// of them: a task whose own name holds `--` and runs under the one-hyphen
/// name of `main` is then mostly read as nobody.
///
/// Not always. A task whose own name ends in one of these shapes and is too
/// long to run under `--`, such as `<30 characters>--s1a2b3c`, runs as
/// `<30 characters>--s1a2b3c-<run id>`, which reads as a scenario run of the
/// task named by its first 30 characters. The shape cannot tell them apart.
/// What stops that task is not this reading but the gate and the token: only
/// a workload that names `reach.agents` gets the egress rule that puts an
/// actor's token into calls to the door (a task in its gateway, which AX
/// copies into each run's egress policy, an agent in its sessions' egress
/// policy), and the gate caps the name of such a task, so that it always runs
/// under `--`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    /// A run of a task: `<run id>`.
    Run,
    /// A scenario's run: `s<6 hex>-<run id>`.
    ScenarioRun,
    /// A trial's run: `t<number>-<run id>`.
    TrialRun,
    /// A session of an agent, on its serving route: `<20 hex>`.
    Session,
    /// A candidate session of an agent: `p<20 hex>`.
    CandidateSession,
}

/// A run's id as the keeper makes it: `yyyymmddthhmmss-` and four
/// lowercase hexadecimal digits, as `20261120t070003-7f3a`.
pub fn is_run_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == RUN_ID_LEN
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b't'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'-'
        && b[16..].iter().all(is_lower_hex)
}

fn is_lower_hex(b: &u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(b)
}

/// Whether `hash` is a session's: [`SESSION_HASH_LEN`] lowercase hex digits.
pub fn is_session_hash(hash: &str) -> bool {
    hash.len() == SESSION_HASH_LEN && hash.bytes().all(|b| is_lower_hex(&b))
}

/// Which of the shapes Tenir makes `suffix` has, if any.
pub fn made(suffix: &str) -> Option<Made> {
    if is_run_id(suffix) {
        return Some(Made::Run);
    }
    if is_session_hash(suffix) {
        return Some(Made::Session);
    }
    if let Some(hash) = suffix.strip_prefix(CANDIDATE_MARK)
        && is_session_hash(hash)
    {
        return Some(Made::CandidateSession);
    }
    let (head, id) = suffix.split_once('-')?;
    if !is_run_id(id) {
        return None;
    }
    let (kind, rest) = head.split_at_checked(1)?;
    match kind {
        "s" if rest.len() == 6 && rest.bytes().all(|b| is_lower_hex(&b)) => Some(Made::ScenarioRun),
        "t" if (1..=TRIAL_NUMBER_DIGITS_MAX).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_digit())
            && !rest.starts_with('0') =>
        {
            Some(Made::TrialRun)
        }
        _ => None,
    }
}

/// The suffixes of the actors that call a model, as one expression in RE2's
/// words: a run, a scenario's run, and an agent's session of either kind. A
/// trial's run ([`Made::TrialRun`]) is not among them, since a trial calls no
/// model.
pub const CALLS_MODELS: &str = "((s[0-9a-f]{6}-)?[0-9]{8}t[0-9]{6}-[0-9a-f]{4}|p?[0-9a-f]{20})";

/// The workload of an actor that Tenir named: the text before the last `--`
/// ([`workload_of`]), when the suffix has one of the shapes Tenir makes
/// ([`made`]), with that shape. Any other actor is nobody.
pub fn made_by_tenir(actor: &str) -> Option<(&str, Made)> {
    let (workload, suffix) = split(actor)?;
    Some((workload, made(suffix)?))
}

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
            (
                "digest-bot--4be1a3c5d7e90f1a2b3c",
                "digest-bot",
                "4be1a3c5d7e90f1a2b3c",
            ),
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
    fn tenir_s_own_shapes_of_suffix_are_admitted_and_nothing_else() {
        for (suffix, kind) in [
            (ID, Made::Run),
            ("s1f2e3d-20261120t070003-7f3a", Made::ScenarioRun),
            ("t214-20261120t070003-7f3a", Made::TrialRun),
            ("t123456-20261120t070003-7f3a", Made::TrialRun),
            ("4be1a3c5d7e90f1a2b3c", Made::Session),
            ("p4be1a3c5d7e90f1a2b3c", Made::CandidateSession),
        ] {
            assert_eq!(made(suffix), Some(kind), "{suffix}");
            let actor = name("nightly", suffix).unwrap();
            assert_eq!(made_by_tenir(&actor), Some(("nightly", kind)), "{actor}");
        }
        for suffix in [
            // What a task's own name could put after a `--` of its own.
            "x",
            "yyy",
            "x-20261120t070003-7f3a",
            // A run id that is not one.
            "20261120t070003-7F3A",
            "20261120t070003-7f3",
            "20261120x070003-7f3a",
            // A scenario's or a trial's head of another shape.
            "s1f2e3-20261120t070003-7f3a",
            "s1f2e3g-20261120t070003-7f3a",
            "t-20261120t070003-7f3a",
            "t0214-20261120t070003-7f3a",
            "t1234567-20261120t070003-7f3a",
            "u214-20261120t070003-7f3a",
            // A session's hash of another length, or a mark of another letter.
            // The 12 digits of the first build's hash are no session's.
            "4be1a3c5d7e9",
            "p4be1a3c5d7e9",
            "4be1a3c5d7e90f1a2b3",
            "4be1a3c5d7e90f1a2b3c4",
            "q4be1a3c5d7e90f1a2b3c",
            "p4be1a3c5d7e90f1a2b3",
            "4BE1A3C5D7E90F1A2B3C",
        ] {
            assert_eq!(made(suffix), None, "{suffix}");
        }
    }

    #[test]
    fn a_task_whose_name_holds_a_double_hyphen_and_runs_under_one_hyphen_is_nobody() {
        // A task of 42 characters whose own name holds `--` runs under
        // main's one-hyphen name. Its last `--` is its own, and what follows
        // it is no suffix Tenir makes.
        let task = format!("nightly--{}", "y".repeat(33));
        assert_eq!(task.len(), 42);
        let actor = format!("{task}-{ID}");
        assert_eq!(workload_of(&actor), Some("nightly"));
        assert_eq!(made_by_tenir(&actor), None);
    }

    #[test]
    fn a_long_task_named_in_a_scenario_s_shape_reads_as_a_scenario_run_of_a_shorter_name() {
        // A task of 39 characters, too long to run under `--` (33 at most),
        // whose own name ends in a scenario run's shape. It runs under main's
        // one-hyphen name, and the shape alone reads that as a scenario run of
        // the task named by its first 30 characters: the shape cannot tell
        // them apart. What stops it is not this reading but the
        // gate, which caps the name of a task that reaches agents so that it
        // runs under `--`, and the egress rule that carries a token to the
        // door, which only such a task gets. This task cannot be one.
        let shorter = "a".repeat(30);
        let task = format!("{shorter}--s1a2b3c");
        assert_eq!(task.len(), 39);
        assert!(task.len() > WORKLOAD_NAME_MAX_FOR_RUNS);
        let actor = format!("{task}-{ID}");
        assert!(actor.len() <= Name::MAX);
        assert_eq!(
            made_by_tenir(&actor),
            Some((shorter.as_str(), Made::ScenarioRun))
        );
    }

    #[test]
    fn a_session_s_hash_is_80_bits_and_the_longest_candidate_name_fits() {
        // The hash is what makes a session its caller's: it
        // must never shrink, whatever a shorter name would look like.
        assert_eq!(SESSION_HASH_LEN, 20);
        let agent = "a".repeat(crate::agent::AGENT_NAME_MAX);
        let hash = "0".repeat(SESSION_HASH_LEN);
        let candidate = name(&agent, &format!("{CANDIDATE_MARK}{hash}")).unwrap();
        assert_eq!(candidate.len(), 63);
        assert_eq!(
            made_by_tenir(&candidate),
            Some((agent.as_str(), Made::CandidateSession))
        );
        let serving = name(&agent, &hash).unwrap();
        assert_eq!(
            made_by_tenir(&serving),
            Some((agent.as_str(), Made::Session))
        );
        // A session's suffix is shorter than a run's longest, so the limit of
        // a workload's name for runs is not the agents' limit.
        const { assert!(SESSION_SUFFIX_MAX < LONGEST_RUN_SUFFIX) };
    }

    #[test]
    fn the_longest_workload_name_a_run_carries_whole_is_33() {
        assert_eq!(WORKLOAD_NAME_MAX_FOR_RUNS, 33);
    }
}
