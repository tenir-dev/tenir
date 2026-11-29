// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload, written by the AI crew and drafted by Tenir. It names no
//! components.
//!
//! ```yaml
//! kind: Workload
//! version: v1alpha1
//! type: task
//! team: growth
//! image: ghcr.io/acme/release-notes-agent@sha256:9f2c…
//! run: { schedule: "0 7 * * 1-5", finishWithin: 10m }
//! reach:
//!   model: growth-openai          # a credential the charter lets the team use
//!   hosts: [api.github.com]
//!   repositories: [https://github.com/acme/app.git]
//! pass: 4 of 5
//! allocation: { cpu: "1", memory: 2Gi, atOnce: 1 }
//! askFirst: [image, model, tools, hosts, repositories]
//! whileOpen: keep-last-version
//! ```
//!
//! Its scenarios live next to it, under `scenarios/<name>/scenario.yaml`.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Version;
use crate::charter::WorkloadType;
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{Duration, GitUrl, Host, ImageRef, Quantity};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Workload {
    pub kind: WorkloadKind,
    pub version: Version,
    #[serde(rename = "type")]
    pub workload_type: WorkloadType,
    /// The team that owns the workload. It names the directory:
    /// `workloads/<team>/<name>/`.
    pub team: Name,
    /// The image. A declaration may name a tag; an accepted workload is
    /// pinned by digest.
    pub image: ImageRef,
    #[serde(default)]
    pub run: Run,
    #[serde(default)]
    pub reach: WorkloadReach,
    /// How many runs of each scenario must pass, out of how many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<PassRule>,
    /// What one run may use, out of the team's allocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocation: Option<WorkloadAllocation>,
    /// What Tenir must ask the owner before changing.
    #[serde(default = "AskFirst::defaults")]
    pub ask_first: Vec<AskFirst>,
    /// What runs while a decision about the workload is open.
    #[serde(default)]
    pub while_open: WhileOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum WorkloadKind {
    Workload,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Run {
    /// A five-field cron schedule. Without one, the workload runs on demand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    /// The deadline of one run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_within: Option<Duration>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkloadReach {
    /// The model credential, by name, out of those the charter gives the team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Name>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<Host>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<GitUrl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkloadAllocation {
    /// CPU for one run.
    pub cpu: Quantity,
    /// Memory for one run.
    pub memory: Quantity,
    /// How many runs may exist at once.
    pub at_once: u32,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum AskFirst {
    Image,
    Model,
    Tools,
    Hosts,
    Repositories,
}

impl AskFirst {
    /// Anything that can change what a task does.
    pub fn defaults() -> Vec<AskFirst> {
        vec![
            AskFirst::Image,
            AskFirst::Model,
            AskFirst::Tools,
            AskFirst::Hosts,
            AskFirst::Repositories,
        ]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WhileOpen {
    /// Keep the last accepted version running.
    #[default]
    KeepLastVersion,
    /// Run nothing until the decision is answered.
    Pause,
}

/// `<passes> of <runs>`, such as `4 of 5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassRule {
    pub passes: u32,
    pub runs: u32,
}

impl PassRule {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a pass rule such as \"4 of 5\"");
        let (passes, runs) = text.split_once(" of ").ok_or_else(not)?;
        let passes: u32 = passes.trim().parse().map_err(|_| not())?;
        let runs: u32 = runs.trim().parse().map_err(|_| not())?;
        if passes == 0 || runs == 0 || passes > runs || runs > 100 {
            return Err(format!(
                "{text:?}: passes must be at least 1 and at most the runs, and runs at most 100"
            ));
        }
        Ok(Self { passes, runs })
    }

    /// How many of `runs` runs must pass at the same share, rounded up.
    pub fn required_of(&self, runs: u32) -> u32 {
        (u64::from(self.passes) * u64::from(runs)).div_ceil(u64::from(self.runs)) as u32
    }
}

impl fmt::Display for PassRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {}", self.passes, self.runs)
    }
}

impl Serialize for PassRule {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PassRule {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PassRule {
    fn schema_name() -> Cow<'static, str> {
        "PassRule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[0-9]+ of [0-9]+$",
            "description": "How many runs must pass, out of how many, such as \"4 of 5\"."
        })
    }
}

/// A schedule that a Kubernetes CronJob accepts: five fields, or one of the
/// `@hourly`-style shorthands, in UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    text: String,
}

const SHORTHANDS: [&str; 7] = [
    "@yearly",
    "@annually",
    "@monthly",
    "@weekly",
    "@daily",
    "@midnight",
    "@hourly",
];
const NAMES: [&str; 19] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC", "SUN",
    "MON", "TUE", "WED", "THU", "FRI", "SAT",
];

impl Schedule {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not =
            |why: String| format!("{text:?} is not a schedule a Kubernetes CronJob accepts: {why}");
        if text.starts_with('@') {
            return if SHORTHANDS.contains(&text) {
                Ok(Self {
                    text: text.to_owned(),
                })
            } else {
                Err(not("unknown shorthand".into()))
            };
        }
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(not(format!("it has {} fields instead of 5", fields.len())));
        }
        for token in fields.iter().flat_map(|f| f.split([',', '-', '/'])) {
            let upper = token.to_ascii_uppercase();
            let ok = token == "*"
                || token == "?"
                || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()))
                || NAMES.contains(&upper.as_str());
            if !ok {
                return Err(not(format!("{token:?} is not a number, a name or *")));
            }
        }
        croner::parser::CronParser::builder()
            .seconds(croner::parser::Seconds::Disallowed)
            .year(croner::parser::Year::Disallowed)
            .build()
            .parse(text)
            .map_err(|e| not(e.to_string()))?;
        Ok(Self {
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// When the schedule next starts a run after `after`, in seconds since
    /// 1970, reading it in UTC as a CronJob does.
    pub fn next_after(&self, after: i64) -> Option<i64> {
        let fields = match self.text.as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            other => other,
        };
        let cron = croner::parser::CronParser::builder()
            .seconds(croner::parser::Seconds::Disallowed)
            .year(croner::parser::Year::Disallowed)
            .build()
            .parse(fields)
            .ok()?;
        let start = jiff::Timestamp::from_second(after)
            .ok()?
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        let next = cron.find_next_occurrence(&start, false).ok()?;
        Some(next.timestamp().as_second())
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Serialize for Schedule {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Schedule {
    fn schema_name() -> Cow<'static, str> {
        "Schedule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "A five-field cron schedule, or @hourly, @daily, @weekly, @monthly or @yearly, in UTC."
        })
    }
}

/// How far a workload file has been filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    /// What the owner pointed at. Tenir still has to draft the rest.
    Declared,
    /// Everything but scenarios. Accepted like this, it runs as a draft
    /// and expires unless its owner adds scenarios.
    Draft,
    /// Everything, with scenarios. Accepted like this, it can be kept.
    Complete,
}

impl Workload {
    /// What is still missing before the workload can be accepted, given how
    /// many scenarios sit next to it.
    pub fn missing(&self, scenarios: usize) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.image.digest().is_none() {
            missing.push("an image pinned by digest");
        }
        if self.allocation.is_none() {
            missing.push("an allocation");
        }
        if self.run.finish_within.is_none() {
            missing.push("a finish time");
        }
        if scenarios > 0 && self.pass.is_none() {
            missing.push("a pass rule for the scenarios");
        }
        missing
    }

    pub fn completeness(&self, scenarios: usize) -> Completeness {
        if !self.missing(scenarios).is_empty() {
            Completeness::Declared
        } else if scenarios == 0 {
            Completeness::Draft
        } else {
            Completeness::Complete
        }
    }

    pub fn runs_on_schedule(&self) -> bool {
        self.run.schedule.is_some()
    }
}

impl Validate for Workload {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if let Some(allocation) = &self.allocation {
            if allocation.cpu.millis() == 0 {
                errors.push("allocation.cpu", "must be more than zero");
            }
            if allocation.memory.millis() == 0 {
                errors.push("allocation.memory", "must be more than zero");
            }
            if allocation.at_once == 0 {
                errors.push("allocation.atOnce", "must be at least 1");
            }
        }
        if self
            .run
            .finish_within
            .as_ref()
            .is_some_and(|d| d.seconds() == 0)
        {
            errors.push("run.finishWithin", "must be longer than zero");
        }
        duplicates(&mut errors, "reach.hosts", &self.reach.hosts);
        duplicates(&mut errors, "reach.repositories", &self.reach.repositories);
        duplicates(&mut errors, "askFirst", &self.ask_first);
        errors.into_vec()
    }
}

fn duplicates<T: Ord + fmt::Debug>(errors: &mut Errors, field: &str, items: &[T]) {
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        if !seen.insert(item) {
            errors.push(
                format!("{field}[{i}]"),
                format!("{item:?} appears more than once"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::from_yaml;

    const DIGEST: &str = "sha256:9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c";

    fn workload(extra: &str, image: &str) -> Workload {
        let text = format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {image}\n{extra}"
        );
        from_yaml(&text).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    }

    #[test]
    fn completeness_follows_from_the_content() {
        let pinned = format!("ghcr.io/acme/agent@{DIGEST}");
        let filled = "run: { finishWithin: 10m }\nallocation: { cpu: 1, memory: 2Gi, atOnce: 1 }\n";
        let with_pass = format!("{filled}pass: 4 of 5\n");
        let cases: [(&str, String, &str, usize, Completeness); 7] = [
            (
                "a tag and a team",
                "ghcr.io/acme/agent:1.0".into(),
                "",
                0,
                Completeness::Declared,
            ),
            (
                "a digest only",
                pinned.clone(),
                "",
                0,
                Completeness::Declared,
            ),
            (
                "filled in, but a tag",
                "ghcr.io/acme/agent:1.0".into(),
                filled,
                0,
                Completeness::Declared,
            ),
            (
                "no finish time",
                pinned.clone(),
                "allocation: { cpu: 1, memory: 2Gi, atOnce: 1 }\n",
                0,
                Completeness::Declared,
            ),
            (
                "filled in, no scenarios",
                pinned.clone(),
                filled,
                0,
                Completeness::Draft,
            ),
            (
                "scenarios without a pass rule",
                pinned.clone(),
                filled,
                2,
                Completeness::Declared,
            ),
            (
                "filled in with scenarios",
                pinned.clone(),
                &with_pass,
                2,
                Completeness::Complete,
            ),
        ];
        for (what, image, extra, scenarios, expected) in cases {
            let w = workload(extra, &image);
            assert_eq!(
                w.completeness(scenarios),
                expected,
                "{what}: missing {:?}",
                w.missing(scenarios)
            );
        }
    }

    #[test]
    fn defaults_ask_first_about_everything_that_changes_behaviour() {
        let w = workload("", "ghcr.io/acme/agent:1.0");
        assert_eq!(w.ask_first, AskFirst::defaults());
        assert_eq!(w.while_open, WhileOpen::KeepLastVersion);
        assert!(!w.runs_on_schedule());
    }

    #[test]
    fn pass_rules_scale_to_the_runs_of_a_scenario() {
        let rule = PassRule::parse("4 of 5").unwrap();
        assert_eq!(
            (
                rule.required_of(5),
                rule.required_of(3),
                rule.required_of(10)
            ),
            (4, 3, 8)
        );
        for bad in ["5 of 4", "0 of 5", "4/5", "four of five", "4 of 101"] {
            assert!(PassRule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn schedules_are_what_a_cronjob_accepts() {
        for ok in [
            "0 7 * * 1-5",
            "*/2 * * * *",
            "0 0 1 JAN *",
            "30 6 * * MON,WED",
            "@daily",
            "0 0 ? * *",
        ] {
            assert!(Schedule::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "0 7 * *",
            "0 0 7 * * 1-5",
            "0 0 L * *",
            "0 0 * * 5#3",
            "0 0 15W * *",
            "@reboot",
            "61 * * * *",
            "0 25 * * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_name_is_taken_in_its_own_field_only_as_a_cronjob_takes_it() {
        // A month's name in the weekday field was read as a number: Mondays.
        for bad in [
            "0 0 * * jan",
            "mon * * * *",
            "0 0 1 MON *",
            "0 0 * DEC-FRI *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
        for ok in ["0 0 * DEC *", "0 0 * * FRI", "0 0 * JAN-MAR MON-FRI"] {
            assert!(Schedule::parse(ok).is_ok(), "{ok}");
        }
        // SUN-SUN is Sundays alone, not every day.
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap().as_second();
        let sundays = Schedule::parse("0 0 * * SUN-SUN").unwrap();
        let first = sundays.next_after(at("2026-11-24T12:00:00Z")).unwrap();
        assert_eq!(first, at("2026-11-29T00:00:00Z"));
        assert_eq!(
            sundays.next_after(first).unwrap(),
            at("2026-12-06T00:00:00Z")
        );
    }

    #[test]
    fn a_schedule_names_its_next_run_in_utc() {
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap().as_second();
        // Tuesday 24 November 2026, 12:00 UTC.
        let now = at("2026-11-24T12:00:00Z");
        let next = |schedule: &str| Schedule::parse(schedule).unwrap().next_after(now).unwrap();
        assert_eq!(next("0 7 * * 1-5"), at("2026-11-25T07:00:00Z"));
        assert_eq!(next("0 7 * * MON"), at("2026-11-30T07:00:00Z"));
        assert_eq!(next("*/15 * * * *"), at("2026-11-24T12:15:00Z"));
        assert_eq!(next("@daily"), at("2026-11-25T00:00:00Z"));
        assert_eq!(next("@weekly"), at("2026-11-29T00:00:00Z"));
        assert_eq!(next("@hourly"), at("2026-11-24T13:00:00Z"));
    }
}
