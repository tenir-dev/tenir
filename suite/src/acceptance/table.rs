// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The acceptance's table: every check, how it ended, and why it is not a
//! pass. The last word is the verdict.
//!
//! It reads what it finds under a directory: `results-<group>.json` from each
//! machine that ran a group, `machine-*.json` from each kind of machine that
//! was looked at before anything ran, and `jobs.json`, GitHub's list of the
//! workflow run's jobs. It misses none of them quietly: a check with no
//! result is not run.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use serde::Deserialize;

use super::{
    Check, Group, LOGS, Machine, Outcome, Plan, Results, Tried, asked_for, every_check, says,
};
use crate::scenarios::NOT_BUILT;

struct Row {
    name: String,
    outcome: Outcome,
    why: String,
}

/// What the table is made from.
#[derive(Default)]
struct Found {
    results: Vec<Results>,
    machines: Vec<Machine>,
    jobs: Vec<Job>,
    /// Why nothing ran on the machines that left no result, when one thing
    /// kept them all from it (TENIR_ACCEPTANCE_TROUBLE).
    trouble: Option<String>,
}

/// A job of the workflow's run, as GitHub lists it.
#[derive(Deserialize)]
struct Job {
    started_at: Option<jiff::Timestamp>,
    completed_at: Option<jiff::Timestamp>,
    conclusion: Option<String>,
}

pub fn print(dir: &Path) -> anyhow::Result<ExitCode> {
    let found = Found::under(dir)?;
    let mut tried = Tried::from_env();
    // The machine that writes the table may have run no image itself.
    if tried.image.is_empty()
        && let Some(ran) = found.results.iter().find(|r| !r.tried.image.is_empty())
    {
        tried.image.clone_from(&ran.tried.image);
    }
    let rows = rows(&Plan::read()?, &found, &tried, asked_for().is_some());
    println!("{}", text(&rows, &found, &tried));
    if let Some(file) = std::env::var_os("TENIR_ACCEPTANCE_TABLE") {
        std::fs::write(&file, markdown(&rows, &found, &tried))
            .with_context(|| format!("{}", PathBuf::from(file).display()))?;
    }
    let any = |outcome| rows.iter().any(|r| r.outcome == outcome);
    Ok(ExitCode::from(if any(Outcome::Failed) {
        1
    } else if any(Outcome::NotRun) {
        3
    } else {
        0
    }))
}

impl Found {
    fn under(dir: &Path) -> anyhow::Result<Self> {
        let mut found = Self {
            trouble: std::env::var("TENIR_ACCEPTANCE_TROUBLE")
                .ok()
                .filter(|t| !t.is_empty()),
            ..Self::default()
        };
        let mut dirs = vec![dir.to_owned()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).with_context(|| format!("{}", dir.display()))? {
                let path = entry?.path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if !name.ends_with(".json") {
                    continue;
                }
                let read = || std::fs::read(&path).with_context(|| format!("{}", path.display()));
                let whole = || format!("{} is not whole", path.display());
                if name.starts_with("results-") {
                    let results = serde_json::from_slice(&read()?).with_context(whole)?;
                    found.results.push(results);
                } else if name.starts_with("machine-") {
                    let machine = serde_json::from_slice(&read()?).with_context(whole)?;
                    found.machines.push(machine);
                } else if name == "jobs.json" {
                    found.jobs = serde_json::from_slice(&read()?).with_context(whole)?;
                }
            }
        }
        Ok(found)
    }
}

/// Every check in the order of the groups, whatever was found of it.
fn rows(plan: &Plan, found: &Found, tried: &Tried, some_asked: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for group in &plan.groups {
        for name in &group.checks {
            rows.push(row(plan, group, name, found, tried, some_asked));
        }
    }
    for name in every_check() {
        if !rows.iter().any(|r| r.name == name) {
            rows.push(Row {
                name: name.to_owned(),
                outcome: Outcome::NotRun,
                why: "no group of suite/acceptance/groups.yaml names it".to_owned(),
            });
        }
    }
    rows.push(logs(found, tried));
    one_broken_build_once(&mut rows);
    rows
}

fn row(
    plan: &Plan,
    group: &Group,
    name: &str,
    found: &Found,
    tried: &Tried,
    some_asked: bool,
) -> Row {
    // The worst of what was found: a pass elsewhere hides no failure.
    let worst = |outcome| match outcome {
        Outcome::Failed => 0,
        Outcome::Passed => 1,
        Outcome::NotRun => 2,
    };
    let best: Option<(&Results, &Check)> = found
        .results
        .iter()
        .filter(|r| r.tried.same(tried))
        .flat_map(|r| r.checks.iter().map(move |c| (r, c)))
        .filter(|(_, c)| c.name == name)
        .min_by_key(|(_, c)| worst(c.outcome));
    let (outcome, why) = if let Some((results, check)) = best {
        let why = match check.outcome {
            Outcome::Passed if results.attempt > 1 => format!("on try {}", results.attempt),
            _ => check.why.clone(),
        };
        (check.outcome, why)
    } else {
        (
            Outcome::NotRun,
            no_result(plan, group, name, found, some_asked),
        )
    };
    Row {
        name: name.to_owned(),
        outcome,
        why,
    }
}

/// Why a check has no result.
fn no_result(plan: &Plan, group: &Group, name: &str, found: &Found, some_asked: bool) -> String {
    let too_small = || {
        let runner = plan.runner(group);
        let machine = found.machines.iter().find(|m| m.name == runner)?;
        plan.too_small(group, machine)
    };
    if found
        .results
        .iter()
        .any(|r| r.checks.iter().any(|c| c.name == name))
    {
        return "its result is of another candidate".to_owned();
    }
    if let Some(keys) = &group.keys {
        return format!("it needs {keys}, which this run does not have");
    }
    if some_asked {
        return "this run was not asked for it".to_owned();
    }
    too_small()
        .or_else(|| found.trouble.clone())
        .unwrap_or_else(|| format!("the machine of the group {} left no result", group.name))
}

fn logs(found: &Found, tried: &Tried) -> Row {
    let of_this: Vec<&Results> = found
        .results
        .iter()
        .filter(|r| r.tried.same(tried))
        .collect();
    let leaks: Vec<&str> = of_this
        .iter()
        .flat_map(|r| r.leaks.iter().map(String::as_str))
        .collect();
    let (outcome, why) = match leaks.as_slice() {
        [] if of_this.is_empty() => (Outcome::NotRun, "there are no logs".to_owned()),
        [] => (Outcome::Passed, String::new()),
        [first] => (Outcome::Failed, format!("a log is not kept: {first}")),
        [first, more @ ..] => (
            Outcome::Failed,
            format!("logs are not kept: {first}, and {} more places", more.len()),
        ),
    };
    Row {
        name: LOGS.0.to_owned(),
        outcome,
        why,
    }
}

/// A build that breaks breaks on every machine. The first check that met it
/// is the one that failed; another that met the same never came to what it is
/// there to show, so it was not run. One that broke in another way stays a
/// failure of its own.
fn one_broken_build_once(rows: &mut [Row]) {
    let mut broken: Vec<(String, String)> = Vec::new();
    for row in rows {
        if row.outcome != Outcome::Failed || !row.why.starts_with(NOT_BUILT) {
            continue;
        }
        let shape = shape(&row.why);
        if let Some((_, first)) = broken.iter().find(|(s, _)| *s == shape) {
            row.outcome = Outcome::NotRun;
            row.why = format!("{NOT_BUILT}, as {first} found");
        } else {
            broken.push((shape, row.name.clone()));
        }
    }
}

/// A reason without what differs from one machine to the next: numbers,
/// commits and the random ends of pods' names, which Kubernetes writes
/// without vowels.
fn shape(why: &str) -> String {
    why.split(|c: char| !c.is_alphanumeric())
        .filter(|word| {
            !word.contains(|c: char| c.is_ascii_digit())
                && (word.len() < 4 || word.contains(['a', 'e', 'i', 'o', 'u', 'y']))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many ended each way, and the verdict.
fn counted(rows: &[Row]) -> (String, &'static str) {
    let count = |outcome| rows.iter().filter(|r| r.outcome == outcome).count();
    let (passed, failed, not_run) = (
        count(Outcome::Passed),
        count(Outcome::Failed),
        count(Outcome::NotRun),
    );
    let verdict = if passed == rows.len() && passed > 0 {
        "Accepted"
    } else {
        "Not accepted"
    };
    (
        format!("{passed} passed, {failed} failed, {not_run} not run."),
        verdict,
    )
}

/// What stands beside a row: its reason, or a word for the one above.
fn reasons(rows: &[Row]) -> Vec<String> {
    let mut before: Option<&Row> = None;
    rows.iter()
        .map(|row| {
            let same = before.is_some_and(|b| {
                !row.why.is_empty() && b.outcome == row.outcome && b.why == row.why
            });
            before = Some(row);
            if same {
                "the same".to_owned()
            } else {
                row.why.clone()
            }
        })
        .collect()
}

fn word(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Failed => "FAILED",
        Outcome::NotRun => "NOT RUN",
    }
}

fn of_what(tried: &Tried) -> String {
    let mut parts = Vec::new();
    if tried.candidate.is_empty() {
        parts.push("the release".to_owned());
    } else {
        parts.push(format!("candidate {}", tried.candidate));
    }
    if let Some(commit) = tried.commit.get(..7) {
        parts.push(format!("commit {commit}"));
    }
    if let Some(digest) = tried.image.get(..19) {
        parts.push(format!("image {digest}"));
    }
    parts.join(", ")
}

/// What `suite/acceptance.sh` calls a machine that is none of GitHub's.
const THIS_MACHINE: &str = "this machine";

/// What the run took: GitHub's minutes when it lists the jobs, each counted
/// up to a whole minute as it bills them.
fn cost(found: &Found) -> Option<String> {
    let mut spans = Vec::new();
    for job in &found.jobs {
        if job.conclusion.as_deref() == Some("skipped") {
            continue;
        }
        if let (Some(from), Some(to)) = (job.started_at, job.completed_at) {
            spans.push((from.as_second(), to.as_second()));
        }
    }
    let first = spans.iter().map(|(from, _)| *from).min()?;
    let last = spans.iter().map(|(_, to)| *to).max()?;
    let minutes: i64 = spans.iter().map(|(from, to)| (to - from + 59) / 60).sum();
    let mut sizes: BTreeSet<String> = BTreeSet::new();
    let machines = found.results.iter().filter_map(|r| r.machine.as_ref());
    for machine in machines.filter(|m| m.name != THIS_MACHINE) {
        sizes.insert(format!(
            "{} and {:.0} GiB",
            super::some_cpus(machine.cpus),
            machine.memory.ceil()
        ));
    }
    let peak = found
        .results
        .iter()
        .filter_map(|r| r.peak_memory)
        .fold(0.0, f64::max);
    let mut said = format!(
        "It took {} from start to end, and {minutes} minutes of {} machines",
        hours(last - first),
        spans.len()
    );
    if !sizes.is_empty() {
        let sizes: Vec<String> = sizes.into_iter().collect();
        let _ = write!(said, ", the groups' with {}", sizes.join(", or "));
    }
    if peak > 0.0 {
        let _ = write!(said, "; the fullest used {peak:.0} GiB");
    }
    said.push('.');
    Some(said)
}

fn hours(seconds: i64) -> String {
    let minutes = (seconds + 59) / 60;
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, minutes) => format!("{hours} h {minutes:02} min"),
    }
}

/// The table for a terminal and for the job's log.
fn text(rows: &[Row], found: &Found, tried: &Tried) -> String {
    let wide = rows.iter().map(|r| r.name.len()).max().unwrap_or(0);
    let mut out = format!("\nTenir {}: {}\n\n", tried.version, of_what(tried));
    for (row, why) in rows.iter().zip(reasons(rows)) {
        let line = format!("  {:<8} {:<wide$}  {why}", word(row.outcome), row.name);
        let _ = writeln!(out, "{}", line.trim_end());
    }
    let (count, verdict) = counted(rows);
    let _ = writeln!(out, "\n{count}");
    if let Some(cost) = cost(found) {
        let _ = writeln!(out, "{cost}");
    }
    let _ = write!(out, "\n{}", verdict.to_uppercase());
    out
}

/// The table for the workflow run's page.
fn markdown(rows: &[Row], found: &Found, tried: &Tried) -> String {
    let mut out = format!("# Tenir {}\n\n{}\n\n", tried.version, of_what(tried));
    out.push_str("| | Scenario | What it shows | Why not |\n| --- | --- | --- | --- |\n");
    for (row, why) in rows.iter().zip(reasons(rows)) {
        let mark = match row.outcome {
            Outcome::Passed => "✅ passed",
            Outcome::Failed => "❌ **failed**",
            Outcome::NotRun => "⬜ **not run**",
        };
        let _ = writeln!(
            out,
            "| {mark} | {} | {} | {} |",
            row.name,
            says(&row.name),
            cell(&why)
        );
    }
    let (count, verdict) = counted(rows);
    let _ = write!(out, "\n{count}");
    if let Some(cost) = cost(found) {
        let _ = write!(out, " {cost}");
    }
    let _ = write!(out, "\n\n# {verdict}\n");
    out
}

/// A reason as the text of a table's cell: what the cluster printed is no
/// markup of ours.
fn cell(why: &str) -> String {
    let mut out = String::new();
    for c in why.chars() {
        match c {
            '|' | '*' | '_' | '`' | '[' | ']' | '<' | '>' | '\\' | '#' | '@' => {
                let _ = write!(out, "&#{};", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tried() -> Tried {
        Tried {
            version: "1.2.3".into(),
            commit: "0123456789abcdef".into(),
            candidate: "42".into(),
            image: format!("sha256:{}", "a".repeat(64)),
        }
    }

    fn results(group: &str, checks: &[(&str, Outcome, &str)]) -> Results {
        Results {
            group: group.into(),
            tried: tried(),
            attempt: 1,
            machine: None,
            peak_memory: None,
            busy_cpus: None,
            seconds: 1,
            checks: checks
                .iter()
                .map(|(name, outcome, why)| Check {
                    name: (*name).into(),
                    outcome: *outcome,
                    why: (*why).into(),
                    seconds: 1,
                })
                .collect(),
            leaks: Vec::new(),
        }
    }

    /// Every check of the plan passed.
    fn all_passed(plan: &Plan) -> Found {
        Found {
            results: plan
                .groups
                .iter()
                .map(|g| {
                    let checks: Vec<(&str, Outcome, &str)> = g
                        .checks
                        .iter()
                        .map(|c| (c.as_str(), Outcome::Passed, ""))
                        .collect();
                    results(&g.name, &checks)
                })
                .collect(),
            ..Found::default()
        }
    }

    fn verdict(rows: &[Row]) -> &'static str {
        counted(rows).1
    }

    fn find<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter().find(|r| r.name == name).unwrap()
    }

    #[test]
    fn a_release_is_accepted_only_when_every_check_passed() {
        let plan = Plan::read().unwrap();
        let all = rows(&plan, &all_passed(&plan), &tried(), false);
        assert_eq!(verdict(&all), "Accepted");
        assert_eq!(all.len(), every_check().count() + 1);
        // Take away any one of them, and it is not.
        for name in every_check() {
            let mut found = all_passed(&plan);
            for results in &mut found.results {
                results.checks.retain(|c| c.name != name);
            }
            let rows = rows(&plan, &found, &tried(), false);
            assert_eq!(find(&rows, name).outcome, Outcome::NotRun, "{name}");
            assert_eq!(verdict(&rows), "Not accepted", "{name}");
            assert!(!find(&rows, name).why.is_empty(), "{name}");
        }
        assert_eq!(
            verdict(&rows(&plan, &Found::default(), &tried(), false)),
            "Not accepted"
        );
    }

    #[test]
    fn a_result_of_another_candidate_does_not_count() {
        let plan = Plan::read().unwrap();
        let mut found = all_passed(&plan);
        found.results[0].tried.candidate = "41".into();
        let rows = rows(&plan, &found, &tried(), false);
        assert_eq!(
            find(&rows, "hold").why,
            "its result is of another candidate"
        );
        assert_eq!(verdict(&rows), "Not accepted");
    }

    #[test]
    fn a_pass_elsewhere_hides_no_failure() {
        let plan = Plan::read().unwrap();
        let mut found = all_passed(&plan);
        found
            .results
            .push(results("build", &[("hold", Outcome::Failed, "it moved")]));
        let rows = rows(&plan, &found, &tried(), false);
        assert_eq!(find(&rows, "hold").outcome, Outcome::Failed);
    }

    #[test]
    fn one_broken_build_fails_once_and_another_fails_too() {
        let why = |pod: &str, after: u32| {
            format!(
                "the platform was not built: no end within {after}s. On the cluster, the pod ate-system/{pod} finds no node"
            )
        };
        let plan = Plan::read().unwrap();
        let mut found = Found::default();
        for (group, check, why) in [
            (
                "build",
                "build-from-empty",
                why("ate-api-5fbd9c-x2x4z", 900),
            ),
            ("tasks", "first-task", why("ate-api-77c4bd-qwrtz", 903)),
            (
                "faults",
                "fault-version",
                "the platform was not built: the installer's image is gone".into(),
            ),
        ] {
            found
                .results
                .push(results(group, &[(check, Outcome::Failed, &why)]));
        }
        let rows = rows(&plan, &found, &tried(), false);
        assert_eq!(find(&rows, "build-from-empty").outcome, Outcome::Failed);
        let second = find(&rows, "first-task");
        assert_eq!(second.outcome, Outcome::NotRun);
        assert_eq!(
            second.why,
            "the platform was not built, as build-from-empty found"
        );
        assert_eq!(find(&rows, "fault-version").outcome, Outcome::Failed);
    }

    #[test]
    fn a_group_with_no_result_says_what_kept_it() {
        let plan = Plan::read().unwrap();
        let mut found = Found {
            machines: vec![Machine {
                name: "ubuntu-latest".into(),
                cpus: 2,
                memory: 7.7,
            }],
            trouble: Some("the suite did not build".into()),
            ..Found::default()
        };
        let small = rows(&plan, &found, &tried(), false);
        assert!(
            find(&small, "hold")
                .why
                .starts_with("the machine is too small")
        );
        assert_eq!(find(&small, "gate-cases").why, "the suite did not build");
        assert!(
            find(&small, "contract")
                .why
                .starts_with("it needs the gate's app key")
        );
        // The reason stands once, and the rows under it point up.
        let said = reasons(&small);
        assert!(said[0].starts_with("the machine is too small"));
        assert_eq!(said[1], "the same");
        found.trouble = None;
        found.machines.clear();
        let gone = rows(&plan, &found, &tried(), false);
        assert_eq!(
            find(&gone, "hold").why,
            "the machine of the group build left no result"
        );
    }

    #[test]
    fn a_secret_in_the_logs_is_a_failure() {
        let plan = Plan::read().unwrap();
        let mut found = all_passed(&plan);
        found.results[2].leaks = vec!["console.log:7: github-pat".into()];
        let rows = rows(&plan, &found, &tried(), false);
        assert_eq!(
            find(&rows, LOGS.0).why,
            "a log is not kept: console.log:7: github-pat"
        );
        assert_eq!(verdict(&rows), "Not accepted");
    }

    #[test]
    fn the_verdict_is_the_last_word() {
        let plan = Plan::read().unwrap();
        let mut found = all_passed(&plan);
        found.results[0].checks[1] = Check {
            name: "hold".into(),
            outcome: Outcome::Failed,
            why: "a | in `why`".into(),
            seconds: 1,
        };
        let job = |from: &str, to: &str| Job {
            started_at: Some(from.parse().unwrap()),
            completed_at: Some(to.parse().unwrap()),
            conclusion: Some("success".into()),
        };
        found.jobs = vec![
            job("2026-01-01T00:00:00Z", "2026-01-01T00:10:01Z"),
            job("2026-01-01T00:00:00Z", "2026-01-01T01:05:00Z"),
        ];
        let rows = rows(&plan, &found, &tried(), false);
        let text = text(&rows, &found, &tried());
        assert!(text.ends_with("\nNOT ACCEPTED"), "{text}");
        assert!(text.contains("  FAILED   hold"), "{text}");
        assert!(
            text.contains("Tenir 1.2.3: candidate 42, commit 0123456, image sha256:aaaaaaaaaaaa")
        );
        assert!(
            text.contains("It took 1 h 05 min from start to end, and 76 minutes of 2 machines.")
        );
        let page = markdown(&rows, &found, &tried());
        assert!(page.ends_with("\n# Not accepted\n"), "{page}");
        assert!(
            page.contains("| ❌ **failed** | hold | Ops hold a build, and nothing moves until they let go | a &#124; in &#96;why&#96; |"),
            "{page}"
        );
    }
}
