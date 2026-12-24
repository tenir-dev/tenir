// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One group of the acceptance, on this machine: its kind cluster, then its
//! checks one after another, each in a process and a log of its own.
//!
//! Nothing here waits longer than it must. A check has a limit, and so has
//! the group, which ends in time to say what it saw. Once a check fails,
//! those that could only repeat its failure are not run, and say so: the ones
//! that go on from what it leaves, and, when no platform could be built, every
//! one that would build a platform on what is left of it.

use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;

use super::story::{self, Recorder};
use super::{Check, Group, Machine, Outcome, Plan, Results, Tried, asked_for, root};
use crate::cluster::Cluster;
use crate::logs;
use crate::scenarios::{self, NOT_BUILT};

/// How long the keeper's status may stay the same while a platform is built,
/// in seconds. The longest a passing run held one was six minutes.
const STALL: &str = "900";

/// The check whose platform, or whose run, `check` goes on from.
pub fn goes_on_from(check: &str) -> Option<&'static str> {
    match check {
        "remove-keeper" => Some("build-from-empty"),
        "agent-remove-tenir" => Some("agent-first"),
        "agent-fault-worker" => Some("agent-tried-once"),
        "agent-sessions" => Some("agent-calls-agent"),
        "onboarding-agent" => Some("onboarding"),
        _ => None,
    }
}

/// Why a check would say nothing new, after how the ones before it ended.
fn pointless(check: &str, before: &[Check]) -> Option<String> {
    if let Some(first) = goes_on_from(check)
        && let Some(first) = before
            .iter()
            .find(|c| c.name == first && c.outcome != Outcome::Passed)
    {
        return Some(format!(
            "it goes on from {}, which {}",
            first.name,
            if first.outcome == Outcome::Failed {
                "failed"
            } else {
                "was not run"
            }
        ));
    }
    before
        .iter()
        .find(|c| c.outcome == Outcome::Failed && c.why.starts_with(NOT_BUILT))
        .map(|c| format!("{NOT_BUILT}, as {} found", c.name))
}

/// The group's checks this run takes: all of them, or those asked for, with
/// what they go on from.
fn taken(group: &Group, asked: Option<&[String]>) -> Vec<bool> {
    let mut take: Vec<bool> = group
        .checks
        .iter()
        .map(|c| asked.is_none_or(|asked| asked.contains(c)))
        .collect();
    for at in (0..take.len()).rev() {
        if !take[at] {
            continue;
        }
        let check = group.checks[at].as_str();
        // The live tests need a platform, which any scenario before leaves.
        let first = match goes_on_from(check) {
            Some(first) => group.checks.iter().position(|c| c == first),
            None if check == "live-tests" && !take[..at].contains(&true) => at.checked_sub(1),
            None => None,
        };
        if let Some(first) = first {
            take[first] = true;
        }
    }
    take
}

struct Run<'a> {
    group: &'a Group,
    logs: &'a Path,
    file: PathBuf,
    results: Results,
    began: Instant,
    cluster: Option<Cluster>,
}

pub fn group(name: &str, logs: &Path) -> anyhow::Result<ExitCode> {
    let plan = Plan::read()?;
    let group = plan.group(name)?;
    std::fs::create_dir_all(logs)?;
    let _ = std::fs::remove_file(logs.join("CLEAN"));
    let machine: Option<Machine> = std::env::var("TENIR_ACCEPTANCE_MACHINE")
        .ok()
        .and_then(|m| serde_json::from_str(&m).ok());
    let not_run = |why: &str| Check {
        name: String::new(),
        outcome: Outcome::NotRun,
        why: why.to_owned(),
        seconds: 0,
    };
    let asked = asked_for();
    let take = taken(group, asked.as_deref());
    let checks = group
        .checks
        .iter()
        .zip(&take)
        .map(|(name, take)| Check {
            name: name.clone(),
            ..not_run(if *take {
                "the machine stopped before its turn"
            } else {
                "this run was not asked for it"
            })
        })
        .collect();
    let mut run = Run {
        group,
        logs,
        file: logs.join(format!("results-{name}.json")),
        results: Results {
            group: name.to_owned(),
            tried: Tried::from_env(),
            attempt: std::env::var("GITHUB_RUN_ATTEMPT")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1),
            machine: machine.clone(),
            peak_memory: None,
            busy_cpus: None,
            seconds: 0,
            checks,
            leaks: Vec::new(),
        },
        began: Instant::now(),
        cluster: None,
    };
    run.save()?;
    let taken: Vec<usize> = (0..take.len()).filter(|i| take[*i]).collect();
    println!("== {name}");
    if let Some(why) = machine.and_then(|m| plan.too_small(group, &m)) {
        run.none_runs(&taken, &why)?;
    } else if let Some(why) = run.bring_up()? {
        run.none_runs(&taken, &why)?;
    } else {
        let recorder = Recorder::start(run.cluster.as_ref(), &logs.join("cluster"))?;
        for at in &taken {
            run.check(*at)?;
        }
        let used = recorder.stop();
        run.results.peak_memory = used.peak_memory;
        run.results.busy_cpus = used.busy_cpus;
    }
    run.results.leaks = clean(logs)?;
    run.save()?;
    // The checks nobody asked for are for the table to count.
    let ended = |outcome| {
        taken
            .iter()
            .any(|at| run.results.checks[*at].outcome == outcome)
    };
    Ok(ExitCode::from(
        if ended(Outcome::Failed) || !run.results.leaks.is_empty() {
            1
        } else if ended(Outcome::NotRun) {
            3
        } else {
            0
        },
    ))
}

impl Run<'_> {
    fn save(&mut self) -> anyhow::Result<()> {
        self.results.seconds = self.began.elapsed().as_secs();
        // Written beside and moved, so that a machine that stops leaves the
        // last whole file.
        let beside = self.file.with_extension("new");
        std::fs::write(&beside, serde_json::to_vec_pretty(&self.results)?)?;
        std::fs::rename(&beside, &self.file)?;
        Ok(())
    }

    fn none_runs(&mut self, taken: &[usize], why: &str) -> anyhow::Result<()> {
        println!("NOT RUN {}: {why}", self.group.name);
        for at in taken {
            why.clone_into(&mut self.results.checks[*at].why);
        }
        self.save()
    }

    /// The time the group has left, in which a check may run.
    fn left(&self) -> Duration {
        Duration::from_secs(self.group.minutes * 60).saturating_sub(self.began.elapsed())
    }

    /// Makes the group's kind cluster and loads the images into its
    /// registry; gives why it could not.
    fn bring_up(&mut self) -> anyhow::Result<Option<String>> {
        if self.group.nodes.is_none() {
            return Ok(None);
        }
        let command = Command::new(root().join("suite/acceptance/cluster.sh"));
        let ran = self.process("cluster-up", command, Duration::from_secs(20 * 60), None)?;
        if ran.ended.is_none_or(|status| !status.success()) {
            let last = ran.lines.last().cloned().unwrap_or_default();
            return Ok(Some(short(&format!(
                "its cluster could not be made: {last}"
            ))));
        }
        self.cluster = Some(Cluster::from_env()?);
        println!("  its cluster is up, {}", took(ran.took));
        Ok(None)
    }

    fn check(&mut self, at: usize) -> anyhow::Result<()> {
        let name = self.group.checks[at].clone();
        let (before, _) = self.results.checks.split_at(at);
        let given = std::env::var("TENIR_ACCEPTANCE_SAMPLES").is_ok_and(|dir| !dir.is_empty());
        let why = pointless(&name, before)
            .or_else(|| self.cluster_gone())
            .or_else(|| (name == "live-tests").then(|| self.no_platform()).flatten())
            .or_else(|| {
                (self.left() < Duration::from_secs(60))
                    .then(|| format!("the group's {} minutes were over", self.group.minutes))
            })
            .or_else(|| {
                (name == "onboarding-agent" && !given)
                    .then(|| "it was not given the sample images".to_owned())
            });
        if let Some(why) = why {
            return self.ended(at, Outcome::NotRun, why, Duration::ZERO);
        }
        // The onboarding test goes on to the agent by itself: its one log
        // says how both parts ended.
        if name == "onboarding-agent" {
            let log = std::fs::read_to_string(self.logs.join("onboarding.log"))?;
            let lines: Vec<String> = log.lines().map(str::to_owned).collect();
            let (outcome, why) = judge(&name, None, &lines);
            return self.ended(at, outcome, why, Duration::ZERO);
        }
        "it was running when its machine stopped".clone_into(&mut self.results.checks[at].why);
        self.save()?;
        let longest = Duration::from_secs(self.group.longest * 60);
        let limit = longest.min(self.left());
        let ran = self.process(&name, command(&name)?, limit, Some(&name))?;
        let (outcome, why) = match ran.ended {
            Some(status) => judge(&name, status.code(), &ran.lines),
            None if limit < longest => (
                Outcome::NotRun,
                format!(
                    "the group's {} minutes ran out while it ran",
                    self.group.minutes
                ),
            ),
            None => (
                Outcome::Failed,
                format!(
                    "no end within {} minutes; it last said: {}",
                    self.group.longest,
                    ran.lines.last().map_or("nothing", |l| l.trim())
                ),
            ),
        };
        let why = match ran.cause {
            Some(cause) if outcome == Outcome::Failed && !why.contains(&cause) => {
                // The keeper's words are what it waits for, the cluster's why.
                format!(
                    "{}. On the cluster, {}",
                    cut(&short(&why), 160),
                    cut(&cause, 240)
                )
            }
            _ => cut(&short(&why), 300),
        };
        self.ended(at, outcome, why, ran.took)
    }

    fn ended(
        &mut self,
        at: usize,
        outcome: Outcome,
        why: String,
        spent: Duration,
    ) -> anyhow::Result<()> {
        let check = &mut self.results.checks[at];
        check.outcome = outcome;
        // Two parts at most, each cut to what a row of the table can hold.
        check.why = cut(&short(&tenir_secrets::filter(&why).text), 420);
        check.seconds = spent.as_secs();
        let name = &check.name;
        match outcome {
            Outcome::Passed => println!("PASS {name}, {}", took(spent)),
            Outcome::Failed => println!("FAIL {name}, {}: {}", took(spent), check.why),
            Outcome::NotRun => println!("NOT RUN {name}: {}", check.why),
        }
        self.save()
    }

    fn cluster_gone(&self) -> Option<String> {
        let cluster = self.cluster.as_ref()?;
        let answers = || {
            cluster
                .kubectl(&["get", "--raw", "/readyz", "--request-timeout=20s"])
                .is_ok()
        };
        for _ in 0..3 {
            if answers() {
                return None;
            }
            std::thread::sleep(Duration::from_secs(10));
        }
        Some("the cluster no longer answers".to_owned())
    }

    fn no_platform(&self) -> Option<String> {
        let cluster = self.cluster.as_ref()?;
        cluster
            .kubectl(&["get", "namespace", "ax-system", "tenir-system"])
            .is_err()
            .then(|| "the scenarios before it left no platform".to_owned())
    }

    /// Runs a command into `<logs>/<name>.log`, each line with the time it
    /// was printed. One that has not ended within `limit` is stopped, with
    /// everything it started. When it does not succeed, the cluster's state is
    /// kept under `cluster/`, by the name `story`, before anything else
    /// touches it.
    fn process(
        &self,
        name: &str,
        mut command: Command,
        limit: Duration,
        story: Option<&str>,
    ) -> anyhow::Result<Ran> {
        let began = Instant::now();
        // The group's cluster, and any other that a scenario makes beside it.
        if let Some(nodes) = self.group.nodes {
            command.env("TENIR_SUITE_NODES", nodes.to_string());
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("TENIR_SUITE_STALL", STALL)
            .env("TENIR_LIVE_LOGS", self.logs.join("live"))
            .process_group(0)
            .spawn()
            .with_context(|| format!("starting {name}"))?;
        let log = std::fs::File::create(self.logs.join(format!("{name}.log")))?;
        let (lines, ends) = copy_out(&mut child, log);
        let ended = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if began.elapsed() > limit {
                break None;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let took = began.elapsed();
        let mut cause = None;
        if let (Some(cluster), Some(name)) = (&self.cluster, story)
            && ended.is_none_or(|status| !matches!(status.code(), Some(0 | 3)))
        {
            cause = story::cause(cluster);
            story::keep(cluster, &self.logs.join(format!("cluster/{name}.txt")));
        }
        // What it started may still hold its output open, such as a
        // port-forward: that goes too.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stderr(Stdio::null())
            .status();
        let _ = child.wait();
        for _ in 0..2 {
            let _ = ends.recv_timeout(Duration::from_secs(10));
        }
        let lines = std::mem::take(&mut *lines.lock().unwrap_or_else(|p| p.into_inner()));
        Ok(Ran {
            ended,
            lines,
            took,
            cause,
        })
    }
}

/// The logs are kept only as far as Tenir's secret filter finds nothing in
/// them. What the cluster itself printed, and the agents' traces, are masked
/// first: they show values the suite did not write. A file it still finds
/// something in is taken out. Gives where that was; a file `CLEAN` beside the
/// logs says that this was done.
pub fn clean(logs: &Path) -> anyhow::Result<Vec<String>> {
    let mut raw = vec![logs.join("cluster")];
    let work = std::env::var("TENIR_SUITE_WORK")
        .map_or_else(|_| root().join("suite/.tmp-acceptance"), PathBuf::from);
    // Each scenario that builds a platform with an agent keeps its own, and in
    // it those of the scenario that goes on from it.
    for traces in scenarios::ALL.iter().filter(|n| n.starts_with("agent-")) {
        let (from, to) = (work.join(traces), logs.join(traces));
        if from.is_dir() {
            let copied = Command::new("cp").arg("-R").args([&from, &to]).status()?;
            anyhow::ensure!(copied.success(), "copying {}", from.display());
            raw.push(to);
        }
    }
    for path in raw.iter().filter(|p| p.exists()) {
        logs::mask(path)?;
    }
    let mut leaks = Vec::new();
    for finding in logs::check_traces(logs)? {
        // `<file>:<line>: <rule>: <the line, masked>`
        let mut parts = finding.splitn(4, ':');
        let file = PathBuf::from(parts.next().unwrap_or_default());
        let (line, rule) = (parts.next().unwrap_or("?"), parts.next().unwrap_or("?"));
        let inside = file.strip_prefix(logs).unwrap_or(&file).display();
        leaks.push(format!("{inside}, line {line}:{rule}"));
        println!("SECRET {finding}");
        if file.is_file() {
            std::fs::remove_file(&file)?;
        }
    }
    std::fs::write(logs.join("CLEAN"), "")?;
    Ok(leaks)
}

struct Ran {
    /// None when it was stopped at its limit.
    ended: Option<ExitStatus>,
    lines: Vec<String>,
    took: Duration,
    /// What stands wrong on the cluster, when it did not succeed.
    cause: Option<String>,
}

type Lines = Arc<Mutex<Vec<String>>>;

/// Copies what the child prints, on both of its outputs, into the log and
/// into memory; the channel says when each output ends.
fn copy_out(child: &mut Child, log: std::fs::File) -> (Lines, Receiver<()>) {
    let lines = Lines::default();
    let log = Arc::new(Mutex::new(log));
    let (send, ends) = std::sync::mpsc::channel();
    let outputs: [Option<Box<dyn std::io::Read + Send>>; 2] = [
        child.stdout.take().map(|o| Box::new(o) as _),
        child.stderr.take().map(|o| Box::new(o) as _),
    ];
    for output in outputs.into_iter().flatten() {
        let (lines, log, send) = (lines.clone(), log.clone(), send.clone());
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            let mut line = Vec::new();
            while output.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(&line).trim_end().to_owned();
                let now = jiff::Timestamp::now().strftime("%H:%M:%S");
                let mut log = log.lock().unwrap_or_else(|p| p.into_inner());
                let _ = writeln!(log, "{now} {text}");
                lines.lock().unwrap_or_else(|p| p.into_inner()).push(text);
                line.clear();
            }
            let _ = send.send(());
        });
    }
    (lines, ends)
}

/// What runs a check.
fn command(check: &str) -> anyhow::Result<Command> {
    let suite = root().join("suite");
    let cargo = |package: &str, test: &str| {
        let mut command = Command::new("cargo");
        command
            .current_dir(root())
            .args(["test", "--locked", "-p", package, "--test", test]);
        command
    };
    Ok(match check {
        "gate-cases" => cargo("tenir-charter", "gate"),
        "gate-command" => cargo("tenir", "verify"),
        "live-tests" => {
            let mut command = Command::new(suite.join("live.sh"));
            // The contract test is a check of its own.
            command.env_remove("TENIR_CONTRACT_REPOSITORY");
            command
        }
        "contract" => {
            let mut command = Command::new(suite.join("live.sh"));
            command.arg("contract");
            command
        }
        "onboarding" => Command::new(suite.join("acceptance/onboarding.sh")),
        scenario => {
            let mut command = Command::new(std::env::current_exe()?);
            command.arg(scenario);
            command
        }
    })
}

/// How a check ended, from its exit status and what it printed.
fn judge(check: &str, code: Option<i32>, lines: &[String]) -> (Outcome, String) {
    let after = |start: &str| {
        lines
            .iter()
            .position(|l| l.starts_with(start))
            .map(|at| (at, lines[at][start.len()..].to_owned()))
    };
    let last = || {
        lines
            .iter()
            .rev()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("it said nothing")
            .to_owned()
    };
    match check {
        "live-tests" | "contract" => {
            if let Some((_, why)) = after("NOT RUN live contract")
                && check == "contract"
            {
                let why = why
                    .split_once("): ")
                    .map_or(why.clone(), |(_, w)| w.to_owned());
                return (Outcome::NotRun, why);
            }
            if code == Some(0) {
                return (Outcome::Passed, String::new());
            }
            let failed: Vec<(&str, &str)> = lines
                .iter()
                .filter_map(|l| l.strip_prefix("FAIL live "))
                .map(|l| {
                    let name = l.split(' ').next().unwrap_or(l);
                    (name, l.split_once("): ").map_or("", |(_, why)| why))
                })
                .collect();
            let passed = lines.iter().filter(|l| l.starts_with("PASS live ")).count();
            let why = match failed.as_slice() {
                [] => last(),
                [(_, why)] if check == "contract" => (*why).to_owned(),
                [(name, why)] => format!("{name} failed: {why}"),
                more => format!(
                    "{} of {} failed: {}. The first says: {}",
                    more.len(),
                    more.len() + passed,
                    more.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "),
                    more[0].1
                ),
            };
            (Outcome::Failed, why)
        }
        "gate-cases" | "gate-command" => {
            if code == Some(0) {
                return (Outcome::Passed, String::new());
            }
            let failed: Vec<&str> = lines
                .iter()
                .filter_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"))
                .collect();
            let why = if failed.is_empty() {
                lines
                    .iter()
                    .find(|l| l.starts_with("error"))
                    .cloned()
                    .unwrap_or_else(last)
            } else {
                format!("failed: {}", failed.join(", "))
            };
            (Outcome::Failed, why)
        }
        "onboarding" => match code {
            Some(0) => (Outcome::Passed, String::new()),
            Some(2) => {
                let why = lines
                    .iter()
                    .find_map(|l| l.split_once("NOT STARTED: "))
                    .map_or_else(last, |(_, why)| why.to_owned());
                (Outcome::NotRun, why)
            }
            // The task was kept, and the agent part is a check of its own.
            _ if after("result: kept").is_some() => (Outcome::Passed, String::new()),
            _ => (
                Outcome::Failed,
                after("result: not kept: ").map_or_else(last, |(_, why)| why),
            ),
        },
        "onboarding-agent" => {
            let result = lines
                .iter()
                .find_map(|l| l.split_once("result: kept, and the agent "));
            match result {
                Some((_, "kept and called")) => (Outcome::Passed, String::new()),
                Some((_, why)) => (Outcome::Failed, format!("the agent {why}")),
                None => (
                    Outcome::NotRun,
                    "the onboarding never came to the agent".to_owned(),
                ),
            }
        }
        scenario => {
            if code == Some(0) {
                return (Outcome::Passed, String::new());
            }
            let outcome = if code == Some(3) {
                Outcome::NotRun
            } else {
                Outcome::Failed
            };
            let start = if code == Some(3) { "NOT RUN" } else { "FAIL" };
            let why = after(&format!("{start} {scenario}: ")).map_or_else(last, |(at, first)| {
                // The reason may take several lines; the suite's own
                // summary follows it.
                let more = lines[at + 1..].iter().take_while(|l| {
                    !l.starts_with("failed: ") && !l.starts_with(&format!("not run: {scenario}"))
                });
                std::iter::once(first)
                    .chain(more.cloned())
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            // The keeper undoes such a build whole, so by now the cluster no
            // longer shows what was wrong with it. The log does.
            match held_back(lines) {
                Some(told) if why.contains("held back by a decision") => {
                    (outcome, format!("{why}: {told}"))
                }
                _ => (outcome, why),
            }
        }
    }
}

/// Why the keeper's last decision was to undo a step, from what a scenario
/// printed of it: the pod that found no node, or else the decision's words.
fn held_back(lines: &[String]) -> Option<String> {
    let at = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with("the decision: "))?;
    let pending = lines[at..]
        .iter()
        .position(|l| l.trim() == "why pods are pending:")
        .and_then(|heading| lines.get(at + heading + 1))
        .and_then(|l| l.trim().split_once(": "));
    if let Some((pod, why)) = pending {
        let why = why.split(" preemption:").next().unwrap_or(why);
        return Some(format!(
            "the pod {pod} finds no node: {}",
            why.trim_end_matches('.')
        ));
    }
    lines[at]
        .split_once("the decision: ")
        .map(|(_, d)| d.to_owned())
}

/// A reason as one line that a person can read: the keeper's status as what it
/// waits for, and commits and digests cut short.
pub fn short(why: &str) -> String {
    let mut text = why.split_whitespace().collect::<Vec<_>>().join(" ");
    // `Applying { revision: "…", why: "argo-cd: …" }`: what the why says.
    while let Some(open) = text.find("{ revision: \"")
        && let Some(said) = text[open..].find("why: \"").map(|at| open + at + 6)
        && let Some(end) = text[said..].find("\" }").map(|at| said + at)
    {
        let start = text[..open].trim_end().rfind(' ').map_or(0, |at| at + 1);
        text = format!("{}{}{}", &text[..start], &text[said..end], &text[end + 3..]);
    }
    // `unexpected: Foreign { component: "…", difference: "…" }`: the difference.
    if let Some(open) = text.find("unexpected: Foreign { component: \"")
        && let Some(said) = text[open..].find("difference: \"").map(|at| open + at + 13)
        && let Some(end) = text[said..].find("\" }").map(|at| said + at)
    {
        text = format!("{}{}{}", &text[..open], &text[said..end], &text[end + 3..]);
    }
    // `Rebuilt { change: 1, title: "…" }`: the pull request it speaks of.
    if let Some(open) = text.find("{ change: ")
        && let Some(said) = text[open..].find(", title: \"").map(|at| open + at)
        && let Some(end) = text[said..].find("\" }").map(|at| said + at)
    {
        let start = text[..open].trim_end().rfind(' ').map_or(0, |at| at + 1);
        text = format!(
            "{}pull request {}, {}{}",
            &text[..start],
            &text[open + 10..said],
            &text[said + 10..end],
            &text[end + 3..]
        );
    }
    short_hashes(&text)
}

/// The words of `text` that fit in `most` characters.
fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let kept: String = text.chars().take(most).collect();
    let end = kept.rfind(' ').unwrap_or(kept.len());
    format!("{}…", &kept[..end])
}

/// A commit or a digest as its first seven characters.
fn short_hashes(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let hex = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        if hex >= 40 {
            out.push_str(&rest[..7]);
            rest = &rest[hex..];
        } else {
            let step = hex.max(c.len_utf8());
            out.push_str(&rest[..step]);
            rest = &rest[step..];
        }
    }
    out
}

fn took(spent: Duration) -> String {
    let seconds = spent.as_secs();
    format!("{}m{:02}s", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, outcome: Outcome, why: &str) -> Check {
        Check {
            name: name.into(),
            outcome,
            why: why.into(),
            seconds: 1,
        }
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn once_no_platform_can_be_built_the_ones_that_need_it_are_not_run() {
        let before = [
            check("hold", Outcome::Passed, ""),
            check(
                "build-from-empty",
                Outcome::Failed,
                "the platform was not built: Argo CD has not finished",
            ),
        ];
        assert_eq!(
            pointless("adopt-existing", &before).unwrap(),
            "the platform was not built, as build-from-empty found"
        );
        assert!(
            pointless("remove-keeper", &before)
                .unwrap()
                .contains("goes on from build-from-empty")
        );
        // Nor does another platform build on what is left of the first.
        let half = [check(
            "substrate-upgrade",
            Outcome::Failed,
            "the platform was not built: no node has room",
        )];
        assert_eq!(
            pointless("upgrade", &half).unwrap(),
            "the platform was not built, as substrate-upgrade found"
        );
        // A failure after the platform stood says nothing of the next.
        let before = [check("fault-step", Outcome::Failed, "no decision")];
        assert_eq!(pointless("fault-worker", &before), None);
    }

    #[test]
    fn a_check_goes_on_from_the_one_whose_platform_it_uses_alone() {
        let before = [
            check("agent-tried-once", Outcome::Passed, ""),
            check("agent-sessions", Outcome::Failed, "a note is gone"),
        ];
        assert_eq!(pointless("agent-fault-worker", &before), None);
        let before = [check("agent-first", Outcome::Failed, "a note is gone")];
        assert!(pointless("agent-remove-tenir", &before).is_some());
        assert_eq!(pointless("agent-version", &before), None);
    }

    #[test]
    fn a_run_of_some_takes_what_they_go_on_from() {
        let plan = Plan::read().unwrap();
        let take = |group: &str, asked: &[&str]| {
            let group = plan.group(group).unwrap();
            let asked: Vec<String> = asked.iter().map(|a| (*a).to_owned()).collect();
            let take = taken(group, Some(&asked));
            let names = group.checks.iter().zip(take).filter(|(_, t)| *t);
            names.map(|(n, _)| n.clone()).collect::<Vec<_>>()
        };
        assert_eq!(
            take("agent-first", &["agent-remove-tenir"]),
            ["agent-first", "agent-remove-tenir"]
        );
        assert_eq!(
            take("live", &["live-tests"]),
            ["killed-driver", "live-tests"]
        );
        // One asked for before them leaves a platform too.
        let mut more = plan.group("live").unwrap().clone();
        more.checks.insert(0, "fault-step".into());
        let asked = ["fault-step", "live-tests"].map(str::to_owned);
        assert_eq!(taken(&more, Some(&asked)), [true, false, true]);
        assert!(take("tasks", &["hold"]).is_empty());
        let all = plan.group("build").unwrap();
        assert!(taken(all, None).iter().all(|t| *t));
    }

    #[test]
    fn a_scenarios_reason_is_what_it_said_and_not_the_suites_summary() {
        let said =
            lines("== hold\n  a line\nFAIL hold: the gate passed\nwhile held\nfailed: hold\n");
        assert_eq!(
            judge("hold", Some(1), &said),
            (Outcome::Failed, "the gate passed while held".into())
        );
        let said = lines("== hold\nNOT RUN hold: no counters\nnot run: hold: no counters");
        assert_eq!(
            judge("hold", Some(3), &said),
            (Outcome::NotRun, "no counters".into())
        );
        // A build that was undone says what was wrong with it.
        let said = lines(
            "  the decision: The pool step failed its checks\n    why pods are pending:\n      tenir-workers/w-1: 0/1 nodes are available: 1 Insufficient cpu. preemption: none.\nFAIL hold: tenir-workers is held back by a decision\nfailed: hold",
        );
        assert_eq!(
            judge("hold", Some(1), &said).1,
            "tenir-workers is held back by a decision: the pod tenir-workers/w-1 finds no node: 0/1 nodes are available: 1 Insufficient cpu"
        );
        // A process that dies without a word is a failure, not a pass.
        assert_eq!(judge("hold", None, &[]).0, Outcome::Failed);
    }

    #[test]
    fn the_live_tests_name_those_that_failed() {
        let said = lines(
            "PASS live ax (tenir-ax tests/live.rs)\nFAIL live run (tenir-keeper tests/run_live.rs): panicked\nFAIL live trial (tenir-keeper tests/trial_live.rs): error\nNOT RUN live contract (tenir-githost tests/contract.rs): it needs an app",
        );
        assert_eq!(
            judge("live-tests", Some(1), &said),
            (
                Outcome::Failed,
                "2 of 3 failed: run, trial. The first says: panicked".into()
            )
        );
        assert_eq!(judge("live-tests", Some(0), &said).0, Outcome::Passed);
        // The contract test ends with 0 when it was not run: that is no pass.
        assert_eq!(
            judge("contract", Some(0), &said),
            (Outcome::NotRun, "it needs an app".into())
        );
    }

    #[test]
    fn the_onboarding_and_its_agent_part_are_judged_apart() {
        let both = lines("result: kept, and the agent kept and called");
        assert_eq!(judge("onboarding", Some(0), &both).0, Outcome::Passed);
        assert_eq!(judge("onboarding-agent", None, &both).0, Outcome::Passed);
        let half = lines("result: kept, and the agent part failed at step 5, served");
        assert_eq!(judge("onboarding", Some(1), &half).0, Outcome::Passed);
        assert_eq!(
            judge("onboarding-agent", None, &half),
            (
                Outcome::Failed,
                "the agent part failed at step 5, served".into()
            )
        );
        let none = lines("result: not kept: the gate never passed");
        assert_eq!(
            judge("onboarding", Some(1), &none),
            (Outcome::Failed, "the gate never passed".into())
        );
        let stopped = lines("12:00 NOT STARTED: TENIR_ONBOARD_SEED is not set");
        assert_eq!(
            judge("onboarding", Some(2), &stopped),
            (Outcome::NotRun, "TENIR_ONBOARD_SEED is not set".into())
        );
    }

    #[test]
    fn a_reason_reads_as_a_sentence() {
        assert_eq!(
            short(
                "the keeper did not finish within 900s; last: Applying { revision: \"0075755345969ebeba762e8154eaa5b45b4b7394\", why: \"argo-cd: wave 1 is not done\" }"
            ),
            "the keeper did not finish within 900s; last: argo-cd: wave 1 is not done"
        );
        assert_eq!(
            short(
                "the platform was not built: unexpected: Foreign { component: \"ax\", difference: \"an AX that Tenir did not build runs in ax-system\" }"
            ),
            "the platform was not built: an AX that Tenir did not build runs in ax-system"
        );
        assert_eq!(
            short(
                "the keeper went on: Rebuilt { change: 1, title: \"Build the platform on lab\" }"
            ),
            "the keeper went on: pull request 1, Build the platform on lab"
        );
        assert_eq!(
            short("merged at\n  0075755345969ebeba762e8154eaa5b45b4b7394, then nothing"),
            "merged at 0075755, then nothing"
        );
        assert_eq!(
            short(&format!(
                "ax-runner-layer:28c@sha256:{} is not in é",
                "7c1a".repeat(16)
            )),
            "ax-runner-layer:28c@sha256:7c1a7c1 is not in é"
        );
        let long = cut(&"word ".repeat(200), 300);
        assert!(long.ends_with("word…") && long.chars().count() <= 301);
    }
}
