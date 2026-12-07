// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a failure started: Tenir's own last change, the platform, the
//! workload, or something outside. The clues are the changelog's times, the
//! platform checks, the other workloads' last runs and patterns at the end
//! of the failing run's log. The diagnosis keeps the evidence it used.

use serde::{Deserialize, Serialize};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::platform::Placed;
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, ChangelogEntry, Id};

use crate::checks::run::{Cause, RunCheck};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "origin")]
pub enum Origin {
    /// A change Tenir made to the platform, by its changelog entry.
    TenirChange { entry: String },
    /// The platform itself.
    Platform,
    /// The workload: its image or its command.
    Workload,
    /// The workload calls a host that its reach does not name.
    Reach { host: String },
    /// A host or service outside the cluster.
    Outside { host: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    /// Where the failure likely started: a reading of the clues, which they
    /// do not prove.
    #[serde(flatten)]
    pub origin: Origin,
    /// What the clues show, in the owner's terms.
    pub because: String,
    /// What the diagnosis rests on.
    pub evidence: Vec<String>,
}

impl Diagnosis {
    /// What the clues show, as a sentence: "It calls example.com, which its
    /// reach does not name."
    pub fn seen(&self) -> String {
        let because = self.because.trim().trim_end_matches('.');
        let mut chars = because.chars();
        match chars.next() {
            Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        }
    }

    /// Where the failure likely started, as Tenir's reading of its cause:
    /// "Its reach, which keeps it from example.com."
    pub fn reading(&self) -> String {
        match &self.origin {
            Origin::TenirChange { .. } => "Tenir's own change to the platform.".into(),
            Origin::Platform => "The platform rather than the workload.".into(),
            Origin::Workload => "The workload itself, its image or its command.".into(),
            Origin::Reach { host } if host.is_empty() => "Its reach.".into(),
            Origin::Reach { host } => format!("Its reach, which keeps it from {host}."),
            Origin::Outside { host } => format!("{host}, outside the cluster."),
        }
    }
}

/// What the diagnosis looks at.
pub struct Clues<'a> {
    /// The failing run, judged.
    pub run: &'a RunCheck,
    /// The workload as it is placed.
    pub placed: &'a Placed,
    /// The model credential's host, when the workload has one.
    pub model_host: Option<&'a str>,
    pub failed_at: Timestamp,
    /// When the workload last ran without a finding.
    pub last_good_at: Option<Timestamp>,
    /// The cluster's changelog.
    pub changelog: &'a [(&'a Id, &'a ChangelogEntry)],
    /// The latest platform checks.
    pub platform: &'a [CheckRecord],
    /// The other workloads' last runs.
    pub others: &'a [RunCheck],
}

/// Lines at the end of a log that say a name did not resolve, and the name.
fn unresolved(tail: &str) -> Option<String> {
    for line in tail.lines().rev() {
        for marker in [
            "Could not resolve host: ",
            "Name or service not known: ",
            "Temporary failure in name resolution: ",
            "no such host: ",
            "bad address '",
        ] {
            if let Some(rest) = line.split(marker).nth(1) {
                let host: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
                    .collect();
                if !host.is_empty() {
                    return Some(host);
                }
            }
        }
    }
    None
}

/// Lines that say the egress gateway could not reach the host, or the host
/// answered that it is overloaded or down.
fn outside_trouble(tail: &str) -> Option<&str> {
    tail.lines().rev().find(|line| {
        [
            "upstream connect error",
            "remote connection failure",
            "error: 502",
            "error: 503",
            "error: 504",
            "error: 429",
            "Too Many Requests",
            "rate limit",
            "Service Unavailable",
        ]
        .iter()
        .any(|m| line.contains(m))
    })
}

/// The host a URL in the line names.
fn url_host(line: &str) -> Option<String> {
    let rest = line.split("://").nth(1)?;
    let host: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    (!host.is_empty()).then_some(host)
}

/// When a changelog entry's change was done.
fn done_at(entry: &ChangelogEntry) -> Option<Timestamp> {
    entry.steps.iter().filter_map(|s| s.finished_at).max()
}

fn platform_change(class: ChangeClass) -> bool {
    matches!(
        class,
        ChangeClass::PlatformPatch
            | ChangeClass::PlatformUpgrade
            | ChangeClass::PlatformInstall
            | ChangeClass::PlatformSwap
            | ChangeClass::PlatformRemove
    )
}

fn cut(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(200) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_owned(),
    }
}

/// Where the run's failure started.
pub fn diagnose(clues: &Clues<'_>) -> Diagnosis {
    let mut diagnosis = classify(clues);
    // Classify the original data. Only the reading and its evidence leave here.
    for text in diagnosis
        .evidence
        .iter_mut()
        .chain([&mut diagnosis.because])
    {
        *text = tenir_secrets::filter(text).text;
    }
    if let Origin::Reach { host } | Origin::Outside { host } = &mut diagnosis.origin {
        *host = tenir_secrets::filter(host).text;
    }
    diagnosis
}

fn classify(clues: &Clues<'_>) -> Diagnosis {
    let run = clues.run;
    let tail = run.result.log_tail.as_str();
    let mut evidence: Vec<String> = run
        .findings
        .iter()
        .map(|f| format!("run {}: {}", run.job, f.evidence))
        .collect();

    if let Some(failing) = clues
        .platform
        .iter()
        .find(|c| c.result == CheckResult::Failed)
    {
        evidence.push(format!(
            "platform check {}: {}",
            failing.name, failing.evidence
        ));
        return Diagnosis {
            origin: Origin::Platform,
            because: format!("the platform check {} fails", failing.name),
            evidence,
        };
    }

    let last_change = clues
        .changelog
        .iter()
        .filter(|(_, e)| platform_change(e.class) && e.outcome == Some(Outcome::Done))
        .filter_map(|(id, e)| done_at(e).map(|at| (id, e, at)))
        .max_by_key(|(_, _, at)| *at);
    if let Some((id, entry, at)) = last_change
        && at <= clues.failed_at
        && clues.last_good_at.is_some_and(|good| good < at)
    {
        evidence.push(format!(
            "changelog {id}: {} at {at}, after the last good run at {}",
            entry.summary,
            clues
                .last_good_at
                .map(|t| t.to_string())
                .unwrap_or_default()
        ));
        return Diagnosis {
            origin: Origin::TenirChange {
                entry: id.to_string(),
            },
            because: format!(
                "Tenir's change \"{}\" came between the last good run and this one",
                entry.summary
            ),
            evidence,
        };
    }

    if let Some(host) = unresolved(tail) {
        let reach = &clues.placed.reach;
        let may_reach = reach.hosts.iter().any(|h| h.as_str() == host)
            || reach.repositories.iter().any(|r| r.host() == host)
            || clues.model_host == Some(host.as_str());
        let text = tenir_secrets::filter(tail).text;
        let line = text
            .lines()
            .rev()
            .find(|l| l.contains(&host))
            .map(cut)
            .unwrap_or_default();
        evidence.push(format!("log: {line}"));
        return if may_reach {
            Diagnosis {
                origin: Origin::Platform,
                because: format!(
                    "the sandbox did not resolve {host}, which the workload may reach"
                ),
                evidence,
            }
        } else {
            Diagnosis {
                because: format!("it calls {host}, which its reach does not name"),
                origin: Origin::Reach { host },
                evidence,
            }
        };
    }

    if run.causes().contains(&Cause::Refused) {
        return Diagnosis {
            origin: Origin::Reach {
                host: run
                    .result
                    .refused_hosts
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            },
            because: format!(
                "it calls {}, which its reach does not allow",
                run.result.refused_hosts.join(", ")
            ),
            evidence,
        };
    }

    if let Some(line) = outside_trouble(tail) {
        let host = url_host(line)
            .or_else(|| tail.lines().rev().find_map(url_host))
            .or_else(|| clues.model_host.map(str::to_owned))
            .unwrap_or_else(|| "a host outside".into());
        let text = tenir_secrets::filter(tail).text;
        if let Some(line) = outside_trouble(&text) {
            evidence.push(format!("log: {}", cut(line)));
        }
        return Diagnosis {
            because: format!("{host} did not answer as it should"),
            origin: Origin::Outside { host },
            evidence,
        };
    }

    let causes = run.causes();
    let alike: Vec<&RunCheck> = clues
        .others
        .iter()
        .filter(|o| o.workload != run.workload && o.causes().intersection(&causes).next().is_some())
        .collect();
    if !alike.is_empty() {
        for other in &alike {
            evidence.push(format!(
                "{} fails too: {}",
                other.workload,
                other
                    .findings
                    .iter()
                    .map(|f| f.evidence.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        return Diagnosis {
            origin: Origin::Platform,
            because: format!("{} other workloads fail the same way", alike.len()),
            evidence,
        };
    }

    Diagnosis {
        origin: Origin::Workload,
        because: "nothing else fails, and nothing changed since its last good run".into(),
        evidence,
    }
}
