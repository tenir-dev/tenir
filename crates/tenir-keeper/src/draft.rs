// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The draft: a declaration completed from what its trial measured, and the
//! card that shows the owner the workload as Tenir would run it, with the
//! completed files for `tenir accept` to commit in the owner's own name.
//! Tenir pushes nothing onto the owner's pull request. What the owner wrote
//! stays; the draft fills in only what is missing.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use tenir_charter::{Outcome, Request, Revision, verdict};
use tenir_oci::Inspection;
use tenir_packs::Index;
use tenir_packs::sizing::{HEADROOM, MEMORY_STEP};
use tenir_record::agent::template::{KEPT_DIRS_MAX, READY_PATH_CHARS_MAX};
use tenir_record::agent::{KeptDir, UrlPath};
use tenir_record::charter::{Allocation, Charter, DRAFT};
use tenir_record::parse::from_yaml;
use tenir_record::scenario::Scenario;
use tenir_record::values::{Duration, Host, ImageRef, Quantity, WorkloadRef};
use tenir_record::workload::{PassRule, Workload, WorkloadAllocation};
use tenir_record::{Name, Snapshot};

use crate::run::{Outcome as RunOutcome, RunResult};

/// On Tenir's card, once it has drafted the declaration. The drafted files
/// follow it.
pub const DRAFTED: &str = tenir_githost::drafted::MARK;

const MIB: u64 = 1 << 20;
const MIN_MEMORY: u64 = 256 * MIB;
const MIN_CPU_MILLIS: u64 = 250;
const CPU_STEP_MILLIS: u64 = 100;
/// A run gets twice what the trial took, in whole minutes, at least five.
const FINISH_FACTOR: f64 = 2.0;
const MIN_FINISH_SECONDS: u64 = 300;
/// Without a measured run time.
const DEFAULT_FINISH: &str = "30m";

/// What the draft rests on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub inspection: Option<Inspection>,
    /// The wrapped image, when the image was wrapped.
    pub wrapped: Option<String>,
    /// An agent's image as staged in the charter's registry, by digest,
    /// when it was staged.
    pub staged: Option<String>,
    pub result: Option<RunResult>,
    /// What the owner should know: why there was no trial, or what failed.
    pub notes: Vec<String>,
    /// Why Tenir could not read the image, when it could not: nothing is
    /// drafted from this, and Tenir tries again.
    pub unread: Option<String>,
}

/// On Tenir's comment on a declaration whose image it could not read. It
/// names the head and the reason, so each head is told each reason once. A
/// reason is told by its words without their digits: a log's times and
/// counts do not make it a new reason.
pub fn unread_mark(head: &tenir_githost::Revision, reason: &str) -> String {
    use sha2::{Digest, Sha256};
    let words: String = reason.chars().filter(|c| !c.is_ascii_digit()).collect();
    let hash: String = Sha256::digest(words.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("<!-- tenir:declaration unread {} {hash} -->", head.0)
}

/// The draft on Tenir's card when its workload file holds no digest, as a
/// card does that was made without reading the image.
pub fn without_digest(card: &str) -> Option<tenir_githost::drafted::Draft> {
    let draft = tenir_githost::drafted::Draft::read(card)?;
    let unpinned = draft.files.iter().any(|(path, bytes)| {
        path.ends_with("/workload.yaml")
            && std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| from_yaml::<Workload>(text).ok())
                .is_some_and(|workload| workload.image.digest().is_none())
    });
    unpinned.then_some(draft)
}

/// The image labels that propose a scenario: `dev.tenir.scenario.<name>`,
/// each holding the scenario's fields in YAML's flow style, such as
/// `{ goal: Write the notes, check: { output: "^## " } }`.
pub const SCENARIO_LABEL: &str = "dev.tenir.scenario.";
/// The image label that names the hosts the image calls, separated by
/// commas.
pub const HOSTS_LABEL: &str = "dev.tenir.reach.hosts";
/// The image label with the share of its scenarios' runs that must pass,
/// such as `4 of 5`.
pub const PASS_LABEL: &str = "dev.tenir.pass";
/// When the image proposes scenarios and no pass rule: every run passes.
const EVERY_RUN: PassRule = PassRule { passes: 1, runs: 1 };

/// What an image's labels propose for its workload.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Labelled {
    pub scenarios: BTreeMap<Name, Scenario>,
    pub pass: Option<PassRule>,
    pub hosts: Vec<Host>,
    /// Labels that do not read, for the card.
    pub notes: Vec<String>,
}

/// The scenarios and hosts that an image's labels propose.
pub fn labelled(labels: &BTreeMap<String, String>) -> Labelled {
    let mut out = Labelled::default();
    for (key, value) in labels {
        if let Some(name) = key.strip_prefix(SCENARIO_LABEL) {
            let name = match Name::new(name) {
                Ok(name) => name,
                Err(e) => {
                    out.notes
                        .push(format!("the label {key} names no scenario: {e}"));
                    continue;
                }
            };
            let fields = serde_saphyr::from_str::<serde_json::Value>(value)
                .ok()
                .and_then(|v| v.as_object().cloned());
            let Some(mut fields) = fields else {
                out.notes.push(format!(
                    "the label {key} is not a scenario's fields, such as {{ goal: …, check: {{ exitCode: 0 }} }}"
                ));
                continue;
            };
            fields.insert("kind".into(), "Scenario".into());
            fields.insert("version".into(), "v1alpha1".into());
            match from_yaml::<Scenario>(&serde_json::Value::Object(fields).to_string()) {
                Ok(scenario) => {
                    out.scenarios.insert(name, scenario);
                }
                Err(errors) => {
                    let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                    out.notes.push(format!(
                        "the label {key} does not read: {}",
                        errors.join("; ")
                    ));
                }
            }
        } else if key == PASS_LABEL {
            match PassRule::parse(value) {
                Ok(rule) => out.pass = Some(rule),
                Err(e) => out.notes.push(format!("the label {key}: {e}")),
            }
        } else if key == HOSTS_LABEL {
            for host in value.split(',').map(str::trim).filter(|h| !h.is_empty()) {
                match Host::parse(host) {
                    Ok(host) => out.hosts.push(host),
                    Err(e) => out.notes.push(format!("the label {key}: {e}")),
                }
            }
        }
    }
    out
}

/// The reach from the hosts the image calls, when the owner wrote none: a
/// host that one of the team's credentials names is the workload's model,
/// and any other is one of its hosts.
pub fn reach_from(workload: &mut Workload, hosts: &[Host], charter: &Charter) {
    let reach = &workload.reach;
    if reach.model.is_some() || !reach.hosts.is_empty() || !reach.repositories.is_empty() {
        return;
    }
    let credentials = charter
        .reach
        .get(&workload.team)
        .map(|r| r.credentials.clone())
        .unwrap_or_default();
    for host in hosts {
        let credential = credentials.iter().find(|name| {
            charter
                .credentials
                .get(*name)
                .is_some_and(|c| &c.host == host)
        });
        match credential {
            Some(name) => {
                if workload.reach.model.is_none() {
                    workload.reach.model = Some(name.clone());
                }
            }
            None => {
                if !workload.reach.hosts.contains(host) {
                    workload.reach.hosts.push(host.clone());
                }
            }
        }
    }
}

/// The pass rule a workload needs once it has scenarios, when the owner
/// wrote none: the image's, or every run.
pub fn pass_for(workload: &mut Workload, scenarios: usize, labelled: &Labelled) {
    if scenarios > 0 && workload.pass.is_none() {
        workload.pass = Some(labelled.pass.unwrap_or(EVERY_RUN));
    }
}

/// A scenario file that the draft adds from the image's label.
pub fn scenario_file(name: &Name, scenario: &Scenario) -> String {
    let body = serde_saphyr::to_string(scenario).unwrap_or_default();
    format!("# Drafted by Tenir from the image's label {SCENARIO_LABEL}{name}.\n{body}")
}

/// What one run may use and how long it may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sized {
    pub cpu: Quantity,
    pub memory: Quantity,
    pub finish_within: Duration,
}

fn quantity(text: String) -> Quantity {
    Quantity::parse(&text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
}

/// Limits from the trial's peak with headroom, and a finish time from its
/// run time; the draft allocation where the trial measured nothing.
pub fn size(result: Option<&RunResult>, draft: &Allocation) -> Sized {
    let measured = result.filter(|r| r.outcome == RunOutcome::Exited);
    let memory = match measured.map(|r| r.peak_memory_bytes) {
        Some(peak) if peak > 0 => {
            let wanted = (peak as f64 * HEADROOM).ceil() as u64;
            let rounded = wanted.div_ceil(MEMORY_STEP) * MEMORY_STEP;
            quantity(format!("{}Mi", rounded.max(MIN_MEMORY) / MIB))
        }
        _ => draft.memory.clone(),
    };
    let cpu = match measured.and_then(|r| r.ran_for_seconds.map(|s| (r.cpu_seconds, s))) {
        Some((cpu, seconds)) if cpu > 0.0 && seconds > 0.0 => {
            let millis = (cpu / seconds * HEADROOM * 1000.0).ceil() as u64;
            let rounded = millis.div_ceil(CPU_STEP_MILLIS) * CPU_STEP_MILLIS;
            // The trial ran at most at the draft's CPU, so it shows no need
            // for more; and the usage counts the sandbox's start, which a
            // short run's rate is mostly made of.
            let draft_millis = u64::try_from(draft.cpu.millis()).unwrap_or(u64::MAX);
            let rounded = rounded
                .max(MIN_CPU_MILLIS)
                .min(draft_millis.max(MIN_CPU_MILLIS));
            if rounded.is_multiple_of(1000) {
                quantity((rounded / 1000).to_string())
            } else {
                quantity(format!("{rounded}m"))
            }
        }
        _ => draft.cpu.clone(),
    };
    let finish_within = match measured.and_then(|r| r.ran_for_seconds) {
        Some(seconds) if seconds > 0.0 => {
            let wanted = (seconds * FINISH_FACTOR).ceil() as u64;
            let minutes = wanted.max(MIN_FINISH_SECONDS).div_ceil(60);
            Duration::parse(&format!("{minutes}m")).unwrap_or_else(|e| unreachable!("{e}"))
        }
        _ => Duration::parse(DEFAULT_FINISH).unwrap_or_else(|e| unreachable!("{e}")),
    };
    Sized {
        cpu,
        memory,
        finish_within,
    }
}

/// The declaration with what is missing filled in: the image pinned to the
/// digest the trial read, a finish time and an allocation of one run at once.
pub fn complete(declared: &Workload, found: &Found, sized: &Sized) -> Workload {
    let mut workload = declared.clone();
    if workload.image.digest().is_none()
        && let Some(pinned) = found
            .inspection
            .as_ref()
            .and_then(|i| ImageRef::parse(&i.pinned).ok())
    {
        workload.image = pinned;
    }
    if workload.run.finish_within.is_none() {
        workload.run.finish_within = Some(sized.finish_within.clone());
    }
    if workload.allocation.is_none() {
        workload.allocation = Some(WorkloadAllocation {
            cpu: sized.cpu.clone(),
            memory: sized.memory.clone(),
            at_once: 1,
        });
    }
    workload
}

/// The completed workload file.
pub fn file(workload: &Workload) -> String {
    let body = serde_saphyr::to_string(workload).unwrap_or_default();
    format!(
        "# Drafted by Tenir from a trial run. Change what you know better; what you write stays.\n{body}"
    )
}

/// The port Agent Substrate sends an actor's requests to, with `PORT` set
/// to it.
pub const AGENT_PORT: u16 = 80;

/// The resume time the draft of an agent proposes when its owner names
/// none and no trial measured its start: the longest the gate accepts, and
/// the longest a cold start may take at the CPU limit before the trial
/// refuses the image. A trial's measured start replaces it ([`with_trial`]).
pub const PROPOSED_RESUME: &str = "8s";

/// Why an agent's draft is held, when it is: the image was not read, or,
/// where the charter names a registry, it was not staged there. Each path
/// that ends without an inspection says why in its notes.
pub fn agent_held(found: &Found, charter: &Charter) -> Option<String> {
    if let Some(why) = &found.unread {
        return Some(why.clone());
    }
    let notes = || {
        if found.notes.is_empty() {
            None
        } else {
            Some(found.notes.join(" "))
        }
    };
    if found.inspection.is_none() {
        return Some(notes().unwrap_or_else(|| "Tenir has not read the image.".to_owned()));
    }
    if let Some(registry) = charter.registry() {
        let Some(staged) = &found.staged else {
            return Some(notes().unwrap_or_else(|| {
                format!("Tenir has not staged the image into {}.", registry.wraps())
            }));
        };
        // The stage Job runs Tenir's own image, but what it reports is
        // checked all the same: the staged image lies under the charter's
        // registry and is the inspected image, by its digest.
        let under = format!("{}/", registry.wraps().as_str().trim_end_matches('/'));
        let inspected = found.inspection.as_ref().map(|i| i.digest.as_str());
        let digest = ImageRef::parse(staged)
            .ok()
            .and_then(|i| i.digest().map(str::to_owned));
        if !staged.starts_with(&under) || digest.is_none() || digest.as_deref() != inspected {
            return Some(format!(
                "The stage reported the image {staged:?}, which is not the inspected image ({}) under {}: Tenir drafts nothing from it.",
                inspected.unwrap_or("no digest"),
                registry.wraps()
            ));
        }
    }
    None
}

/// The most characters of one value from an image that Tenir shows.
pub const SHOWN_CHARS_MAX: usize = 120;

/// A value read from an image, as Tenir shows it on a card, in a comment
/// or in a log line: in a code span, so that no link, mention, image or
/// HTML in it renders; on one line, every control character shown as `?`;
/// with no backtick, which would close the span; cut at
/// [`SHOWN_CHARS_MAX`] characters; and with nothing that reads as one of
/// Tenir's marks.
pub fn shown(value: &str) -> String {
    shown_within(value, SHOWN_CHARS_MAX)
}

/// The most characters of a note on an image's label that Tenir shows.
pub const NOTE_CHARS_MAX: usize = 400;

/// [`shown`], cut at `max` characters.
pub fn shown_within(value: &str, max: usize) -> String {
    let mut text: String = value
        .chars()
        .take(max)
        .map(|c| match c {
            '`' => '\'',
            c if c.is_control() => '?',
            c => c,
        })
        .collect();
    if value.chars().count() > max {
        text.push('…');
    }
    format!("`{}`", unmarked(&text))
}

/// `text` with nothing in it that reads as one of Tenir's marks, which are
/// HTML comments: what an image, a registry or a log says never starts or
/// ends one.
pub fn unmarked(text: &str) -> String {
    text.replace("<!--", "<! --").replace("-->", "-- >")
}

/// The most characters of a reason an agent's draft is held for that Tenir
/// says, in a comment or in its log: the stage's tail of
/// [`crate::trial::STAGE_TAIL_CHARS_MAX`] characters and the words around it.
pub const HOLD_CHARS_MAX: usize = 4600;

/// `reason` as a hold says it on a pull request: nothing in it reads as one
/// of Tenir's marks, it is cut at [`HOLD_CHARS_MAX`] characters, and a fence
/// the cut left open is closed.
pub fn held_reason(reason: &str) -> String {
    let mut text = unmarked(reason);
    if let Some((at, _)) = text.char_indices().nth(HOLD_CHARS_MAX) {
        text.truncate(at);
        text.push('…');
        if text.matches("```").count() % 2 == 1 {
            text.push_str("\n```");
        }
    }
    text
}

/// The most characters of a hold's one-line summary in an agent's status.
pub const HOLD_LINE_CHARS_MAX: usize = 300;

/// A hold's reason as one line for a status: the first two lines that say
/// something, outside the fence's own lines, so that the cause stays; cut
/// at [`HOLD_LINE_CHARS_MAX`] characters and with nothing in it that reads
/// as one of Tenir's marks.
pub fn hold_line(reason: &str) -> String {
    let mut line = String::new();
    let said = reason
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```"))
        .take(2);
    for part in said {
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(part.chars().take(HOLD_LINE_CHARS_MAX + 1));
        if line.chars().count() >= HOLD_LINE_CHARS_MAX {
            break;
        }
    }
    let mut cut: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(HOLD_LINE_CHARS_MAX + 1)
        .collect();
    if cut.chars().count() > HOLD_LINE_CHARS_MAX {
        cut = cut.chars().take(HOLD_LINE_CHARS_MAX).collect();
        cut.push('…');
    }
    unmarked(&cut)
}

/// A kept directory as the card's lines that only show it print it: cut at
/// [`SHOWN_CHARS_MAX`] characters. The drafted file keeps it whole.
fn dir_shown(dir: &KeptDir) -> String {
    let text = dir.to_string();
    match text.char_indices().nth(SHOWN_CHARS_MAX) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

/// The longest lines of a card that is too long for the Git host, three at
/// most, each cut: what made it long, for its owner.
pub fn longest_lines(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.chars().count()));
    lines
        .iter()
        .take(3)
        .map(|l| format!("{} ({} characters)", shown_within(l, 50), l.chars().count()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How many of the directories a draft leaves out it names; the others
/// it counts.
const NAMED_AT_MOST: usize = 5;

/// `items` named, at most [`NAMED_AT_MOST`] of them, and the others counted.
fn some_of(items: &[String]) -> String {
    if items.len() <= NAMED_AT_MOST {
        return crate::build::and_list(items);
    }
    format!(
        "{} and {} more",
        items[..NAMED_AT_MOST].join(", "),
        items.len() - NAMED_AT_MOST
    )
}

/// The directories a draft keeps from an image's volumes, so that the file
/// passes the record's check and the gate: of the directories that lie one
/// inside the other, the outermost; of those that are the same directory
/// written two ways, one; and at most [`KEPT_DIRS_MAX`], by name (the
/// image's volumes come sorted by name). With them, a sentence for each kind of volume left out
/// and why.
pub fn kept_from_volumes(volumes: &[String]) -> (Vec<KeptDir>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut parsed = Vec::new();
    let mut unkept = Vec::new();
    for volume in volumes {
        match KeptDir::parse(volume) {
            Ok(dir) => parsed.push(dir),
            Err(_) => unkept.push(shown(volume)),
        }
    }
    if !unkept.is_empty() {
        warnings.push(format!(
            "The image declares {} {}, which a session cannot keep: a kept directory is an absolute path of letters, digits, '.', '_', '-' and '/', with no '.' or '..' part, not the root and not under /run/ate.",
            if unkept.len() == 1 {
                "the volume"
            } else {
                "the volumes"
            },
            some_of(&unkept),
        ));
    }
    // The outermost first: a directory is kept unless one kept already is
    // it or holds it.
    let mut by_depth: Vec<&KeptDir> = parsed.iter().collect();
    by_depth.sort_by_key(|d| (d.as_str().matches('/').count(), d.as_str().to_owned()));
    let mut outermost: Vec<&KeptDir> = Vec::new();
    let mut inside = Vec::new();
    let mut twice = Vec::new();
    for dir in by_depth {
        match outermost.iter().find(|k| k.overlaps(dir)) {
            Some(k) if *k == dir => twice.push(dir.to_string()),
            Some(k) => inside.push(format!("{dir} (inside {k})")),
            None => outermost.push(dir),
        }
    }
    let mut kept: Vec<KeptDir> = Vec::new();
    for dir in &parsed {
        if outermost.contains(&dir) && !kept.contains(dir) {
            kept.push(dir.clone());
        }
    }
    if !twice.is_empty() {
        twice.dedup();
        warnings.push(format!(
            "The image declares {} more than once, written two ways: the draft keeps each once.",
            some_of(&twice)
        ));
    }
    if !inside.is_empty() {
        warnings.push(format!(
            "The draft leaves out {}: a session keeps a directory with all it holds, so the record takes no directory inside another.",
            some_of(&inside)
        ));
    }
    if kept.len() > KEPT_DIRS_MAX {
        let over: Vec<String> = kept
            .split_off(KEPT_DIRS_MAX)
            .iter()
            .map(ToString::to_string)
            .collect();
        warnings.push(format!(
            "The image declares {} directories a session could keep, and an agent keeps at most {KEPT_DIRS_MAX}: the draft keeps the first {KEPT_DIRS_MAX} by name and leaves out {}. Keep under keep.files those that hold what a session must find again.",
            KEPT_DIRS_MAX + over.len(),
            some_of(&over)
        ));
    }
    (kept, warnings)
}

/// The draft of an agent, from its inspection and its stage, with no trial.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDraft {
    pub completed: Workload,
    /// What Tenir proposed where the owner wrote nothing and nothing was
    /// read from the image, with the rule it came from: none of it is
    /// measured.
    pub proposed: Vec<String>,
    /// What the inspection read and the draft took from the image.
    pub read: Vec<String>,
    /// What the owner should do before accepting: said under the card. None
    /// of it stops the draft.
    pub warnings: Vec<String>,
    /// What the trial measured, when the image ran once before the draft.
    pub trial: Option<Trialled>,
}

/// What an agent's trial found, for its card: tried and passed, tried and
/// told nothing, or not tried, with the size it ran at beside the declared
/// one.
#[derive(Debug, Clone, PartialEq)]
pub struct Trialled {
    pub outcome: crate::agent_trial::Outcome,
    /// The size the trial ran at, or would have: the charter's draft
    /// allocation.
    pub ran: crate::agent_trial::Size,
    /// The size the draft proposes.
    pub declared: crate::agent_trial::Size,
    /// The declared hosts the trial could not reach, since the charter does
    /// not let the team reach them.
    pub outside: Vec<tenir_record::values::Host>,
    /// When the trial ran, for a trial that ran: a card made again carries
    /// it and runs none ([`crate::agent_trial::run_mark`]).
    pub run: Option<TrialRun>,
}

/// When a trial ran, and of which entry: what a card made again for
/// another reason carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialRun {
    /// The key of the trial's run: a hash of its entry, which holds all the
    /// trial depends on, the staged image, its ready path and what the trial
    /// runs with, and of the image the declaration names.
    pub hash: String,
    /// When the keeper read its result, to the second, in UTC.
    pub at: String,
    /// Whether it ran for an earlier card.
    pub carried: bool,
    /// What its Job saw: the measurement each card that carries it says
    /// again against the declaration as it stands.
    pub seen: crate::agent_trial::Seen,
}

impl Trialled {
    /// The start measured, when the image ran and held.
    pub fn start_ms(&self) -> Option<u64> {
        match self.outcome {
            crate::agent_trial::Outcome::Passed(crate::agent_trial::Start::Measured(start_ms)) => {
                Some(start_ms)
            }
            _ => None,
        }
    }
}

/// The draft of an agent with what its trial found. Where the image ran and
/// held, `resumeWithin` is proposed from the start the trial expects at the
/// declared CPU where its owner named none
/// ([`crate::agent_trial::proposed_resume`]), and a declared one that the
/// start shows cannot hold is said under the card. Nothing acts on
/// `resumeWithin` yet, and the card says so.
pub fn with_trial(agent: &mut AgentDraft, declared: &Workload, trialled: Trialled) {
    if let Some(start_ms) = trialled.start_ms() {
        let expected =
            crate::agent_trial::expected_start(start_ms, &trialled.ran.cpu, &trialled.declared.cpu);
        let start = crate::agent_trial::seconds(expected);
        let declared_resume = declared
            .serve
            .as_ref()
            .and_then(|s| s.resume_within.clone());
        let proposed = crate::agent_trial::proposed_resume(expected);
        match declared_resume {
            Some(resume) if u128::from(resume.seconds()) * 1000 < u128::from(expected) => {
                agent.warnings.push(format!(
                    "Your resumeWithin of {resume} cannot hold: the trial's cold start comes to {start} at the agent's CPU limit, and every resume of a session is a cold start. Raise resumeWithin to {proposed}s or more, or raise allocation.cpu. Nothing acts on resumeWithin yet: Tenir does not time a resume against it."
                ));
            }
            Some(_) => {}
            None => {
                if let Some(serve) = agent.completed.serve.as_mut() {
                    serve.resume_within = Duration::parse(&format!("{proposed}s")).ok();
                }
                agent.proposed.retain(|p| !p.starts_with("resumeWithin "));
            }
        }
    }
    agent.trial = Some(trialled);
}

/// How many sessions of `cpu` and `memory` fit in the team's allocation
/// next to its other accepted workloads, at their own `atOnce`: at most
/// `max`, and 0 when none fits. With no allocation for the team, `None`.
/// Where none fits the draft proposes 1, and the gate sends the room for it
/// to ops.
pub fn sessions_that_fit(
    cpu: &Quantity,
    memory: &Quantity,
    share: Option<&Allocation>,
    others: &[&Workload],
    max: u32,
) -> Option<u32> {
    let share = share?;
    let held = |f: fn(&WorkloadAllocation) -> u128| {
        others
            .iter()
            .filter_map(|o| o.allocation.as_ref())
            .map(|o| f(o) * u128::from(o.at_once))
            .sum::<u128>()
    };
    let free_cpu = share.cpu.millis().saturating_sub(held(|o| o.cpu.millis()));
    let free_memory = share
        .memory
        .millis()
        .saturating_sub(held(|o| o.memory.millis()));
    let fit = (free_cpu / cpu.millis().max(1)).min(free_memory / memory.millis().max(1));
    Some(u32::try_from(fit).unwrap_or(u32::MAX).min(max.max(1)))
}

/// What an agent's draft proposes of its sessions at once, from
/// [`sessions_that_fit`].
fn at_once_words(team: &Name, fit: Option<u32>, max: u32) -> String {
    match fit {
        None => format!(
            "1 running at once: {team} has no allocation in the charter, so the gate asks ops for one"
        ),
        Some(0) => format!(
            "1 running at once: none fits in {team}'s allocation next to its other workloads, so 1 is proposed and the gate asks ops for the room"
        ),
        Some(n) => format!(
            "{n} running at once, what {team}'s allocation holds next to its other workloads, at most its {max} sessions"
        ),
    }
}

fn listed_or(items: &[String], none: &str) -> String {
    if items.is_empty() {
        none.to_owned()
    } else {
        crate::build::and_list(items)
    }
}

/// The declaration of an agent with what is missing filled in, from what
/// the inspection read of the image and from the charter, and never over
/// what the owner wrote:
///
/// - the image: the staged one, in the charter's registry by its digest;
///   with no registry, the owner's pinned by digest, as a task's is;
/// - `serve.ready`: the path the image's health check asks;
/// - `keep.files`: the directories the image declares as volumes;
/// - `serve.resumeWithin`: [`PROPOSED_RESUME`];
/// - the allocation: the charter's draft allocation for each session's CPU
///   and memory, as a task's draft proposes where its trial measured
///   nothing, and as many sessions at once as fit in the team's allocation
///   next to its other workloads, at most `sessions.max`.
///
/// `others` are the team's other accepted workloads, as main holds them.
pub fn complete_agent(
    declared: &Workload,
    found: &Found,
    charter: &Charter,
    others: &[&Workload],
) -> AgentDraft {
    let mut workload = declared.clone();
    let mut proposed = Vec::new();
    let mut read = Vec::new();
    let mut warnings = Vec::new();
    let inspection = found.inspection.as_ref();
    if let Some(staged) = found.staged.as_ref().and_then(|s| ImageRef::parse(s).ok()) {
        workload.image = staged;
    } else if workload.image.digest().is_none()
        && let Some(pinned) = inspection.and_then(|i| ImageRef::parse(&i.pinned).ok())
    {
        workload.image = pinned;
    }
    let mut serve = workload.serve.take().unwrap_or_default();
    if let Some(i) = inspection {
        warnings.extend(i.cut.iter().cloned());
        let ports: Vec<String> = i.exposed_ports.iter().map(|p| shown(p)).collect();
        if !i.exposes(AGENT_PORT) {
            warnings.push(format!(
                "The image exposes {}, not port {AGENT_PORT}. Agent Substrate sends each request to port {AGENT_PORT} of the agent, with `PORT={AGENT_PORT}` set, so an agent that listens elsewhere fails every request. Make it listen on `$PORT`, or on port {AGENT_PORT}, and declare it with `EXPOSE {AGENT_PORT}`.",
                listed_or(&ports, "no port")
            ));
        } else {
            read.push(format!("it exposes port {AGENT_PORT}"));
        }
        if i.health_tls {
            warnings.push(format!(
                "The image's health check asks over TLS (`https`), and Agent Substrate's readiness check is plain HTTP on port {AGENT_PORT}, so the check that the image passes may not be the one the platform makes."
            ));
        }
        if let Some(port) = i.health_port.filter(|p| *p != AGENT_PORT) {
            warnings.push(format!(
                "The image's health check asks port {port}, and Agent Substrate sends requests and its readiness check to port {AGENT_PORT}."
            ));
        }
    }
    match (&serve.ready, inspection.and_then(|i| i.health_path.as_deref())) {
        (Some(_), _) => {}
        (None, Some(path)) => match UrlPath::parse(path) {
            Ok(path) if path.as_str().len() > READY_PATH_CHARS_MAX => warnings.push(format!(
                "The image's health check asks a path of {} characters, and Agent Substrate's wakeup probe takes at most {READY_PATH_CHARS_MAX}, so the draft names no ready path. Write serve.ready yourself before you accept.",
                path.as_str().len()
            )),
            Ok(path) => {
                read.push(format!(
                    "its health check asks {path}, which becomes serve.ready"
                ));
                serve.ready = Some(path);
            }
            Err(_) => warnings.push(format!(
                "The image's health check asks {}, which Tenir cannot take as the ready path: a ready path starts with a single '/' and holds no space and no '#'. Write serve.ready yourself before you accept.",
                shown(path)
            )),
        },
        (None, None) => warnings.push(format!(
            "{} so the draft names no ready path. Write serve.ready yourself before you accept: the path that answers 200 once the agent can take requests. Without it the gate refuses the file, since Agent Substrate would send requests before the agent listens.",
            if inspection.is_some_and(|i| i.health_check) {
                "The image's health check gives no path: Tenir reads one only from an HTTP address on this machine in it, such as `http://localhost/healthz`,"
            } else {
                "The image has no health check,"
            }
        )),
    }
    if serve.resume_within.is_none() {
        serve.resume_within =
            Some(Duration::parse(PROPOSED_RESUME).unwrap_or_else(|e| unreachable!("{e}")));
        proposed.push(format!(
            "resumeWithin {PROPOSED_RESUME}, the longest Tenir allows"
        ));
    }
    if serve.callers.is_empty() {
        warnings.push(
            "The declaration names no caller, and Tenir does not guess who may call an agent. Name its callers under serve.callers before you accept: `team/name` for a Tenir task or agent, `pod:namespace/account` for a pod's service account."
                .to_owned(),
        );
    }
    let max = serve.sessions_max();
    workload.serve = Some(serve);
    if workload.kept_files().is_empty()
        && let Some(i) = inspection
        && !i.volumes.is_empty()
    {
        let (files, left_out) = kept_from_volumes(&i.volumes);
        warnings.extend(left_out);
        if !files.is_empty() {
            let names: Vec<String> = files.iter().map(dir_shown).collect();
            read.push(format!(
                "it declares the volume{} {}, which each session keeps",
                if names.len() == 1 { "" } else { "s" },
                crate::build::and_list(&names)
            ));
            let mut keep = workload.keep.take().unwrap_or_default();
            keep.files = files;
            workload.keep = Some(keep);
        }
    }
    if workload.allocation.is_none() {
        let draft = charter
            .allocations
            .get(&Name::new(DRAFT).unwrap_or_else(|e| unreachable!("{e}")));
        let cpu = draft.map_or_else(|| quantity("1".into()), |a| a.cpu.clone());
        let memory = draft.map_or_else(|| quantity("2Gi".into()), |a| a.memory.clone());
        let share = charter.team_allocation(&workload.team);
        let fit = sessions_that_fit(&cpu, &memory, share, others, max);
        let at_once = fit.unwrap_or(1).max(1);
        proposed.push(format!(
            "{cpu} CPU and {memory} for each running session, the charter's draft allocation"
        ));
        proposed.push(at_once_words(&workload.team, fit, max));
        workload.allocation = Some(WorkloadAllocation {
            cpu,
            memory,
            at_once,
        });
    }
    AgentDraft {
        completed: workload,
        proposed,
        read,
        warnings,
        trial: None,
    }
}

/// The completed workload file of an agent.
pub fn agent_file(workload: &Workload) -> String {
    agent_file_from(workload, false)
}

/// The completed workload file of an agent, said to rest on one trial run
/// when `trialled`.
pub fn agent_file_from(workload: &Workload, trialled: bool) -> String {
    let body = serde_saphyr::to_string(workload).unwrap_or_default();
    let from = if trialled {
        "its inspection of the image and one trial run"
    } else {
        "its inspection of the image, with no trial run"
    };
    format!(
        "# Drafted by Tenir from {from}. Change what you know better; what you write stays.\n{body}"
    )
}

fn caller_words(caller: &tenir_record::agent::Caller) -> String {
    match caller {
        tenir_record::agent::Caller::Workload(w) => w.to_string(),
        tenir_record::agent::Caller::Pod { namespace, account } => {
            format!("pods of {namespace}/{account}")
        }
    }
}

fn ask_words(ask: &tenir_record::workload::AskFirst) -> &'static str {
    use tenir_record::workload::AskFirst;
    match ask {
        AskFirst::Image => "image",
        AskFirst::Model => "model",
        AskFirst::Tools => "tool",
        AskFirst::Hosts => "host",
        AskFirst::Repositories => "repository",
        AskFirst::Agents => "agent",
        AskFirst::Callers => "caller",
    }
}

/// The card of an agent's draft, as a pull request comment: what is true
/// of the file and the charter in this release, and plainly what this
/// release does not do yet.
pub fn agent_card(card: &Card<'_>, agent: &AgentDraft, declared: &Workload) -> String {
    let w = card.completed;
    let serve = w.serve.clone().unwrap_or_default();
    let mut out = String::new();
    let _ = writeln!(out, "```text");
    let _ = writeln!(out, "{} · proposed", card.workload.name);
    let _ = writeln!(
        out,
        "Serves:          {} as an agent, one copy per {},",
        w.image, serve.per
    );
    let _ = writeln!(
        out,
        "                 at https://agents.tenir-door.svc/{}/{}/",
        card.workload.team, card.workload.name
    );
    // The keeper drafts no agent that the charter's registry should hold
    // and does not: "not staged" is said only where it names none.
    let staged = match card.charter.registry() {
        Some(registry) => format!(
            "{} copied into {} by its digest, nothing added",
            declared.image,
            registry.wraps()
        ),
        None => format!(
            "not staged: the charter names no registry, so the nodes pull {} from where its owner keeps it",
            w.image
        ),
    };
    let _ = writeln!(out, "Staged:          {staged}");
    // One architecture's image is staged, not the index: a node of another
    // cannot run it. Said when it is true: the image was staged, or the
    // draft names the inspected manifest. An image declared by an index
    // digest and not staged keeps the whole index.
    if let Some(i) = card
        .found
        .inspection
        .as_ref()
        .filter(|i| card.found.staged.is_some() || w.image.digest() == Some(i.digest.as_str()))
    {
        let _ = writeln!(
            out,
            "                 for {}/{} alone: nodes of another architecture cannot run it",
            i.os, i.architecture
        );
    }
    let _ = writeln!(
        out,
        "Read from image: {}",
        if agent.read.is_empty() {
            "nothing the draft could take".to_owned()
        } else {
            agent.read.join(" · ")
        }
    );
    let mut callers: Vec<String> = serve.callers.iter().map(caller_words).collect();
    if callers.is_empty() {
        callers.push("nobody yet: name its callers before you accept".to_owned());
    } else {
        callers.push("nobody else".to_owned());
    }
    let _ = writeln!(out, "Called by:       {}", callers.join(" · "));
    let answer = serve.answer_within.as_ref().map_or_else(
        || format!("{}m", tenir_record::agent::ANSWER_LIMIT_SECONDS / 60),
        ToString::to_string,
    );
    let ready = serve
        .ready
        .as_ref()
        .map_or("no ready path yet".to_owned(), |r| {
            format!("Agent Substrate waits for {r} to answer 200 before it sends a request")
        });
    let _ = writeln!(
        out,
        "Keeps true:      each answer within {answer}, or the door ends it · {ready}"
    );
    let files: Vec<String> = w.kept_files().iter().map(dir_shown).collect();
    let default = |text: &str| Duration::parse(text).unwrap_or_else(|e| unreachable!("{e}"));
    let kept = if files.is_empty() {
        "no files: nothing of a session is kept across a suspend".to_owned()
    } else {
        let save = w
            .keep
            .as_ref()
            .and_then(|k| k.save_every.clone())
            .unwrap_or_else(|| default(tenir_record::agent::SAVE_EVERY_DEFAULT));
        format!(
            "files under {}, across its suspends and a worker that drains · saved at least every {save} · after a crash, its files as of its last save, and a session never saved is refused · not memory",
            crate::build::and_list(&files)
        )
    };
    let _ = writeln!(out, "Each session keeps: {kept}");
    let limits = serve.session_limits();
    let suspend = serve
        .suspend_after
        .clone()
        .unwrap_or_else(|| default(tenir_record::agent::SUSPEND_AFTER_DEFAULT));
    let _ = writeln!(
        out,
        "Suspended:       after {suspend} without a request · deleted with its files after {} idle · {} sessions at most",
        limits.expire_after, limits.max
    );
    let mut reach: Vec<String> = Vec::new();
    if let Some(model) = &w.reach.model {
        reach.push(format!("its model through {model}"));
    }
    reach.extend(w.reach.hosts.iter().map(|h| h.as_str().to_owned()));
    reach.extend(w.reach.agents.iter().map(|a| format!("the agent {a}")));
    reach.push("nothing else".to_owned());
    let _ = writeln!(out, "May reach:       {}", reach.join(" · "));
    if let Some(a) = &w.allocation {
        let _ = writeln!(
            out,
            "May use:         {} CPU, {} per running session · {} running at once · from the {} allocation",
            a.cpu, a.memory, a.at_once, w.team
        );
    }
    if let Some(trial) = &agent.trial {
        let ready = serve
            .ready
            .as_ref()
            .map_or("its ready path".to_owned(), |r| r.to_string());
        let _ = writeln!(
            out,
            "Trial run:       {}",
            crate::agent_trial::card_line(trial, &w.team, &ready)
        );
        if trial.start_ms().is_some()
            && let Some(resume) = &serve.resume_within
        {
            let _ = writeln!(
                out,
                "                 resumeWithin {resume} from that start; once it is placed, its proof times a resume against it"
            );
        }
    }
    if !agent.proposed.is_empty() {
        let _ = writeln!(
            out,
            "Proposed:        {} · none of it measured",
            agent.proposed.join(" · ")
        );
    }
    // New versions are not built: a new image is no change Tenir asks
    // about yet, so the card does not list it.
    let asks: Vec<&str> = w
        .ask_first
        .iter()
        .filter(|a| **a != tenir_record::workload::AskFirst::Image)
        .map(ask_words)
        .collect();
    let asks = match asks.split_last() {
        Some((last, [])) => format!("a new {last}"),
        Some((last, rest)) => format!("a new {} or {last}", rest.join(", ")),
        None => "nothing".to_owned(),
    };
    let _ = writeln!(out, "Asks you first:  {asks}");
    let _ = writeln!(
        out,
        "Not covered:     the quality of answers · token spend · work that goes on after an answer · new versions and retiring, which are not built: a placed agent stays as first placed"
    );
    let resume = serve
        .resume_within
        .as_ref()
        .map_or_else(String::new, |r| format!(" of {r}"));
    let scenarios = if card.scenarios.is_empty() {
        "no scenario yet".to_owned()
    } else {
        format!("your {} scenarios: none is run yet", card.scenarios.len())
    };
    if agent.trial.as_ref().and_then(Trialled::start_ms).is_some() {
        let _ = writeln!(
            out,
            "Still to prove:  {scenarios} · a resume of a suspended session{resume}: the trial timed a cold start, which every resume is, and no resume"
        );
    } else {
        let _ = writeln!(
            out,
            "Still to prove:  that the image serves: no trial run yet, it has not run · {scenarios} · the resume time{resume}: not measured"
        );
    }
    out.push_str(&needs_ops_lines(card.needs_ops));
    let _ = writeln!(
        out,
        "Runs on:         Agent Substrate actors · gVisor · Tenir's door"
    );
    let _ = writeln!(out, "```");
    // Every value of the image in them is shown already; what else they
    // say of it reads as no mark of Tenir's either.
    for warning in &agent.warnings {
        let _ = writeln!(out, "\n{}", unmarked(&tenir_secrets::filter(warning).text));
    }
    for note in &card.found.notes {
        let _ = writeln!(out, "\n{}", unmarked(&tenir_secrets::filter(note).text));
    }
    // What the trial found, for a card made again with no new trial.
    if let Some(mark) = agent
        .trial
        .as_ref()
        .and_then(|t| t.run.as_ref())
        .map(crate::agent_trial::run_mark)
    {
        let _ = writeln!(out, "\n{mark}");
    }
    tail(&mut out, card);
    out
}

/// What a dry run of the gate says about the pull request with the draft,
/// as the author accepts it, every push theirs: what would need ops, and
/// what would be refused.
pub fn dry_run(base: &Snapshot, head: &Snapshot, author: &str, packs: &Index) -> Vec<String> {
    let pushers = [author.to_owned()];
    let report = verdict(
        Revision {
            snapshot: base,
            errors: &[],
        },
        Revision {
            snapshot: head,
            errors: &[],
        },
        Request {
            actor: author,
            pushers: Some(&pushers),
            approvals: &[],
            rendered: true,
            now: crate::now(),
        },
        packs,
    );
    report
        .verdicts
        .iter()
        .filter_map(|v| match &v.outcome {
            Outcome::Needs { from } => {
                let ops: Vec<&str> = from
                    .iter()
                    .filter(|r| r.crew == "ops")
                    .map(|r| r.why.as_str())
                    .collect();
                (!ops.is_empty()).then(|| format!("{}: {}", v.change, ops.join("; ")))
            }
            Outcome::Refused { why } => Some(format!("{}: refused, {why}", v.change)),
            Outcome::Allowed { .. } => None,
        })
        .collect()
}

/// The card's lines of what needs ops, from [`dry_run`].
pub fn needs_ops_lines(needs: &[String]) -> String {
    if needs.is_empty() {
        return "Needs ops:       nothing\n".to_owned();
    }
    let mut out = String::new();
    for (i, need) in needs.iter().enumerate() {
        let label = if i == 0 { "Needs ops:" } else { "" };
        let _ = writeln!(out, "{label:<17}{need}");
    }
    out
}

/// What a card made on an older main says that rests on the team's other
/// workloads, said again over `main` as it is: what needs ops, from the
/// gate's dry run of the declaration's own files with the card's draft over
/// main, as the gate judges the pull request once main is in it; and, for
/// an agent whose draft proposed how many sessions run at once, how many
/// fit next to the team's other workloads. `Err` says what the card says
/// and what it would say now, where one differs. The charter is not
/// compared here: a change of it stops `tenir accept` by itself.
pub fn card_holds_on(
    card: &str,
    main: &Snapshot,
    head: &BTreeMap<String, Vec<u8>>,
    folder: &str,
    author: &str,
    packs: &Index,
) -> Result<(), String> {
    let folder = format!("{}/", folder.trim_end_matches('/'));
    let draft = tenir_githost::drafted::Draft::read(card).unwrap_or_default();
    let mut files = main.files.clone();
    files.retain(|path, _| !path.starts_with(&folder));
    files.extend(
        head.iter()
            .filter(|(path, _)| path.starts_with(&folder))
            .map(|(path, bytes)| (path.clone(), bytes.clone())),
    );
    files.extend(draft.files.clone());
    let (with_draft, _) = Snapshot::from_files(files);
    // Read as the console reads the card's rows, so that a need over two
    // lines reads the same on both sides.
    let needs = |card: &str| {
        card_lines(card)
            .into_iter()
            .find(|l| l.label == "Needs ops")
            .map(|l| l.value)
    };
    let said = needs(card).unwrap_or_else(|| "nothing said".to_owned());
    let now = needs(&format!(
        "```text\n-\n{}```",
        needs_ops_lines(&dry_run(main, &with_draft, author, packs))
    ))
    .unwrap_or_default();
    if said != now {
        return Err(format!(
            "the card says it needs of ops: {said}; over main as it is now: {now}"
        ));
    }
    // An agent's draft proposes as many sessions at once as fit next to
    // the team's other workloads, where its owner wrote no allocation.
    let drafted = draft
        .files
        .get(&format!("{folder}workload.yaml"))
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| from_yaml::<Workload>(text).ok());
    if let Some(w) = drafted.filter(|w| w.is_agent())
        && let Some(a) = &w.allocation
        && (card.contains(" running at once: ") || card.contains(" running at once, what "))
        && let Ok(charter) = tenir_api::actions::charter(main)
    {
        let others: Vec<&Workload> = main
            .workloads
            .iter()
            .filter(|(other, d)| {
                other.team == w.team
                    && format!("workloads/{}/{}/", other.team, other.name) != folder
                    && d.workload.completeness(d.scenarios.len())
                        != tenir_record::Completeness::Declared
            })
            .map(|(_, d)| &d.workload)
            .collect();
        let max = w.serve.clone().unwrap_or_default().sessions_max();
        let share = charter.team_allocation(&w.team);
        let now = at_once_words(
            &w.team,
            sessions_that_fit(&a.cpu, &a.memory, share, &others, max),
            max,
        );
        if !card.contains(&now) {
            return Err(format!(
                "the card proposes another number of sessions at once than over main as it is now: {now}"
            ));
        }
    }
    Ok(())
}

/// Everything the card shows.
pub struct Card<'a> {
    pub workload: &'a WorkloadRef,
    pub completed: &'a Workload,
    pub found: &'a Found,
    pub charter: &'a Charter,
    /// From [`dry_run`].
    pub needs_ops: &'a [String],
    /// The scenarios the workload has once the draft is accepted.
    pub scenarios: &'a [Name],
    /// The engine's wording of the draft, from [`words`].
    pub words: Option<&'a str>,
    /// The completed files, which the card holds after Tenir's mark.
    pub drafted: &'a tenir_githost::drafted::Draft,
}

fn seconds(s: f64) -> String {
    if s < 10.0 {
        format!("{s:.1} s")
    } else {
        format!("{s:.0} s")
    }
}

/// The engine's wording of a draft, under its card: the promise and the
/// questions it leaves open.
pub fn words(draft: &tenir_engine::jobs::Draft) -> String {
    let mut out = format!("\n**In Tenir's words:** {}\n", draft.promise);
    if !draft.questions.is_empty() {
        out.push_str("\nStill open:\n");
        for question in &draft.questions {
            let _ = writeln!(out, "- {question}");
        }
    }
    out
}

/// The rows of the card that [`card`] wrote into a comment: the first text
/// block's lines, each a label and its value, for the console to show the
/// proposal as the pull request does. A line without a label goes on the
/// row above, as the needs for ops do.
pub fn card_lines(comment: &str) -> Vec<crate::state::CardLine> {
    let mut lines = Vec::new();
    let Some(start) = comment.find("```text\n") else {
        return lines;
    };
    let block = &comment[start + "```text\n".len()..];
    let block = &block[..block.find("```").unwrap_or(block.len())];
    for line in block.lines().skip(1) {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        match line.split_once(": ") {
            Some((label, value)) if !label.starts_with(' ') && !label.is_empty() => {
                lines.push(crate::state::CardLine {
                    label: label.to_owned(),
                    value: value.trim().to_owned(),
                });
            }
            _ => {
                if let Some(last) = lines.last_mut() {
                    last.value.push_str("; ");
                    last.value.push_str(line.trim());
                }
            }
        }
    }
    lines
}

/// The workload's card, as a pull request comment.
pub fn card(card: &Card<'_>) -> String {
    let w = card.completed;
    let mut out = String::new();
    let _ = writeln!(out, "```text");
    let _ = writeln!(out, "{} · proposed", card.workload.name);
    let when = match &w.run.schedule {
        Some(schedule) => format!("on the schedule `{schedule}`"),
        None => "on demand".to_owned(),
    };
    let _ = writeln!(out, "Runs:            {} as a task, {when}", w.image);
    let finish = w
        .run
        .finish_within
        .as_ref()
        .map_or("no finish time yet".to_owned(), |d| {
            format!("each run finishes within {d}")
        });
    let expires = card
        .charter
        .allocations
        .get(&tenir_record::Name::new(DRAFT).unwrap_or_else(|e| unreachable!("{e}")))
        .and_then(|a| a.expires_after.as_ref())
        .map_or(String::new(), |d| format!(" for {d}"));
    if card.scenarios.is_empty() {
        let _ = writeln!(
            out,
            "Keeps true:      {finish} · no scenarios yet, so it runs as a draft{expires} unless you add some"
        );
    } else {
        let names: Vec<&str> = card.scenarios.iter().map(Name::as_str).collect();
        let rule = w
            .pass
            .map_or("every run".to_owned(), |p| format!("{p} runs"));
        let _ = writeln!(
            out,
            "Keeps true:      {finish} · its scenarios pass, {rule}: {}",
            names.join(", ")
        );
    }
    let mut reach: Vec<String> = Vec::new();
    if let Some(model) = &w.reach.model {
        reach.push(format!("its model through {model}"));
    }
    reach.extend(w.reach.hosts.iter().map(|h| h.as_str().to_owned()));
    reach.extend(w.reach.repositories.iter().map(|r| r.as_str().to_owned()));
    reach.push("nothing else".to_owned());
    let _ = writeln!(out, "May reach:       {}", reach.join(" · "));
    if let Some(a) = &w.allocation {
        let _ = writeln!(
            out,
            "May use:         {} CPU, {} per run, {} at once, from the {} allocation",
            a.cpu, a.memory, a.at_once, w.team
        );
    }
    let _ = writeln!(
        out,
        "Asks you first:  a new image, model, tool, host or repository"
    );
    let _ = writeln!(
        out,
        "While a decision is open: keep the last accepted version running"
    );
    let _ = writeln!(
        out,
        "Not covered:     what it produces beyond your scenarios · token spend, which is not capped"
    );
    let mut prove = vec!["scenarios in the sandbox".to_owned()];
    match card.found.result.as_ref() {
        Some(r) if r.outcome == RunOutcome::Exited && r.exit_code == Some(0) => {
            prove.push("the finish time, measured once".to_owned());
        }
        Some(_) => prove.push("a run that exits with 0".to_owned()),
        None => prove.push("a run in the sandbox".to_owned()),
    }
    let _ = writeln!(out, "Still to prove:  {}", prove.join(" · "));
    out.push_str(&needs_ops_lines(card.needs_ops));
    let _ = writeln!(out, "Runs on:         AX task · Agent Substrate · gVisor");
    match card.found.result.as_ref() {
        Some(r) => {
            let mut measured = Vec::new();
            if let Some(ready) = r.ready_after_seconds {
                measured.push(format!("ready after {}", seconds(ready)));
            }
            if let Some(ran) = r.ran_for_seconds {
                measured.push(format!("ran {}", seconds(ran)));
            }
            measured.push(format!("{:.1} CPU seconds", r.cpu_seconds));
            measured.push(format!("peak {} MiB", r.peak_memory_bytes.div_ceil(MIB)));
            match r.exit_code {
                Some(code) => measured.push(format!("exit code {code}")),
                None => measured.push(format!("no exit code: {:?}", r.outcome)),
            }
            let _ = writeln!(out, "Measured:        {}", measured.join(", "));
            let refused = if r.refused_hosts.is_empty() {
                "none that the egress gateway logged".to_owned()
            } else {
                tenir_secrets::filter(&r.refused_hosts.join(", ")).text
            };
            let _ = writeln!(out, "Refused hosts:   {refused}");
        }
        None => {
            let _ = writeln!(out, "Measured:        nothing: the image did not run");
        }
    }
    let _ = writeln!(out, "```");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "A host that no rule names fails to resolve in the sandbox, and nothing records it, so the refused hosts are only those the egress gateway saw."
    );
    if !w.reach.repositories.is_empty() {
        let _ = writeln!(
            out,
            "The image needs `git`, to clone the repositories the workload names."
        );
    }
    if let Some(r) = &card.found.result
        && !r.log_tail.is_empty()
    {
        // The agent writes to its log, so what it printed goes into the
        // pull request through the secret filter.
        let _ = writeln!(
            out,
            "\nThe end of the trial's log, which the agent can also write to:\n\n```text\n{}\n```",
            tenir_secrets::filter(&r.log_tail).text
        );
    }
    for note in &card.found.notes {
        let _ = writeln!(out, "\n{}", tenir_secrets::filter(note).text);
    }
    tail(&mut out, card);
    out
}

/// What every card ends with: the engine's words, how to accept, and
/// Tenir's mark with the drafted files.
fn tail(out: &mut String, card: &Card<'_>) {
    if let Some(words) = card.words {
        out.push_str(words);
    }
    let _ = writeln!(
        out,
        "\nAccept it with `tenir accept {}`: it commits the drafted files to this pull request in your name, then approves and merges it once the gate has passed. Or change the file in this pull request yourself, or close it.\n",
        card.workload
    );
    // Tenir's mark and what follows it come last, so that nothing written
    // into the card from the trial or the engine comes after them.
    match card.drafted.section() {
        Some(section) => out.push_str(&section),
        None => {
            let _ = writeln!(
                out,
                "{DRAFTED}\n\nA drafted file holds a line that reads as one of Tenir's marks, so the card does not hold the files: write the file in this pull request yourself."
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::EXIT_CODE_FROM;

    #[test]
    fn a_hold_s_status_line_keeps_the_cause_bounded_and_unmarked() {
        let reason = "Tenir could not read the image:\n\n```text\nreg.example/x: the registry did not give the image: <!-- tenir:x --> Denied\nsecond\nthird\n```";
        let line = hold_line(reason);
        assert_eq!(
            line,
            "Tenir could not read the image: reg.example/x: the registry did not give the image: <! --  tenir:x -- > Denied"
                .replace("<! --  tenir", "<! -- tenir")
        );
        assert!(!line.contains('\n') && !line.contains("```") && !line.contains("<!--"));
        assert_eq!(hold_line("one line"), "one line");
        let long = hold_line(&"x".repeat(5000));
        assert_eq!(long.chars().count(), HOLD_LINE_CHARS_MAX + 1);
        assert!(long.ends_with('…'));
    }

    fn draft() -> Allocation {
        Allocation {
            cpu: Quantity::parse("1").unwrap(),
            memory: Quantity::parse("2Gi").unwrap(),
            at_once: 1,
            expires_after: Some(Duration::parse("72h").unwrap()),
            sessions: None,
        }
    }

    fn result(peak: u64, cpu: f64, ran: f64, code: i32) -> RunResult {
        RunResult {
            workload: "growth/notes".into(),
            run: "20261120t070003-7f3a".into(),
            outcome: RunOutcome::Exited,
            exit_code: Some(code),
            exit_code_from: EXIT_CODE_FROM.into(),
            ready_after_seconds: Some(1.2),
            ran_for_seconds: Some(ran),
            cpu_seconds: cpu,
            peak_memory_bytes: peak,
            usage_complete: true,
            refused_hosts: Vec::new(),
            scenario: None,
            log_tail: "started\nwrote the notes".into(),
            detail: None,
            memory_limit: None,
            output: String::new(),
        }
    }

    #[test]
    fn a_card_too_long_says_which_lines_made_it_long() {
        let body = format!(
            "short\n{}\nmiddling line\n{}",
            "a".repeat(900),
            "b".repeat(70_000)
        );
        let said = longest_lines(&body);
        assert!(
            said.contains("(70000 characters)") && said.contains("(900 characters)"),
            "{said}"
        );
        assert!(said.chars().count() < 400, "{said}");
    }

    #[test]
    fn limits_come_from_the_peak_with_headroom() {
        let sized = size(Some(&result(612_368_384, 41.8, 192.0, 0)), &draft());
        // 584 MiB, half again is 876, up to the next 64 MiB: 896.
        assert_eq!(sized.memory.as_str(), "896Mi");
        // 0.218 cores, half again is 0.327, up to the next 100m: 400m.
        assert_eq!(sized.cpu.as_str(), "400m");
        // 192 s, twice is 384 s, at least five minutes, in whole minutes: 7m.
        assert_eq!(sized.finish_within.to_string(), "7m");
    }

    #[test]
    fn small_runs_get_the_floor_and_whole_cores_read_as_cores() {
        let sized = size(Some(&result(20 * MIB, 0.05, 2.0, 0)), &draft());
        assert_eq!(sized.memory.as_str(), "256Mi");
        assert_eq!(sized.cpu.as_str(), "250m");
        assert_eq!(sized.finish_within.to_string(), "5m");
        let busy = size(Some(&result(512 * MIB, 200.0, 300.0, 0)), &draft());
        assert_eq!(
            busy.cpu.as_str(),
            "1",
            "0.667 cores, half again, rounds to one whole core"
        );
    }

    #[test]
    fn the_cpu_stays_within_what_the_trial_ran_under() {
        // A run of a tenth of a second whose usage is mostly the sandbox's start.
        let mut small = draft();
        small.cpu = Quantity::parse("250m").unwrap();
        let sized = size(Some(&result(45 * MIB, 0.13, 0.1, 0)), &small);
        assert_eq!(sized.cpu.as_str(), "250m");
    }

    #[test]
    fn without_a_measured_run_the_draft_allocation_holds() {
        let mut lost = result(0, 0.0, 0.0, 0);
        lost.outcome = RunOutcome::LogLost;
        for found in [None, Some(&lost)] {
            let sized = size(found, &draft());
            assert_eq!((sized.cpu.as_str(), sized.memory.as_str()), ("1", "2Gi"));
            assert_eq!(sized.finish_within.to_string(), "30m");
        }
    }

    #[test]
    fn the_card() {
        let charter: Charter = tenir_record::parse::from_yaml(include_str!(
            "../../../fixtures/records/charters/valid/lab.yaml"
        ))
        .unwrap();
        let completed: Workload = tenir_record::parse::from_yaml(&format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/release-notes-agent@sha256:{}\nrun: {{ schedule: \"0 7 * * 1-5\", finishWithin: 7m }}\nreach: {{ model: growth-openai, hosts: [api.github.com], repositories: [https://github.com/acme/app.git] }}\nallocation: {{ cpu: 400m, memory: 896Mi, atOnce: 1 }}\n",
            "9f2c".repeat(16)
        ))
        .unwrap();
        let found = Found {
            result: Some(result(612_368_384, 41.8, 192.0, 0)),
            notes: vec!["The model credential is not injected in the trial: the team's grant comes with the workload.".into()],
            ..Found::default()
        };
        let workload = WorkloadRef::parse("growth/release-notes").unwrap();
        let needs = ["workload growth/release-notes added: authority.team is ask".to_owned()];
        let drafted = tenir_githost::drafted::Draft {
            on: tenir_githost::Revision("0123456789abcdef0123456789abcdef01234567".into()),
            files: [(
                "workloads/growth/release-notes/workload.yaml".to_owned(),
                file(&completed).into_bytes(),
            )]
            .into(),
        };
        let written = card(&Card {
            workload: &workload,
            completed: &completed,
            found: &found,
            charter: &charter,
            scenarios: &[],
            needs_ops: &needs,
            words: None,
            drafted: &drafted,
        });
        insta::assert_snapshot!(written);
        // tenir accept reads the same files back, after Tenir's mark.
        assert_eq!(tenir_githost::drafted::Draft::read(&written), Some(drafted));
        // The console reads the same rows back.
        let rows = card_lines(&written);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Runs",
                "Keeps true",
                "May reach",
                "May use",
                "Asks you first",
                "While a decision is open",
                "Not covered",
                "Still to prove",
                "Needs ops",
                "Runs on",
                "Measured",
                "Refused hosts",
            ]
        );
        assert_eq!(
            rows[8].value,
            "workload growth/release-notes added: authority.team is ask"
        );
        assert_eq!(rows[9].value, "AX task · Agent Substrate · gVisor");
    }

    /// The end of the trial's log, which the agent can write to, goes into
    /// the pull request through the secret filter.
    #[test]
    fn the_card_shows_no_secret_from_the_trial_s_log() {
        let charter: Charter = tenir_record::parse::from_yaml(include_str!(
            "../../../fixtures/records/charters/valid/lab.yaml"
        ))
        .unwrap();
        let completed: Workload = tenir_record::parse::from_yaml(&format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes@sha256:{}\nrun: {{ finishWithin: 7m }}\nallocation: {{ cpu: 400m, memory: 896Mi, atOnce: 1 }}\n",
            "9f2c".repeat(16)
        ))
        .unwrap();
        let mut result = result(612_368_384, 41.8, 192.0, 0);
        // A fake key in Anthropic's format, split so that secret scanners skip it.
        let key = concat!(
            "sk-ant-api03-",
            "Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5kM8pR1tX4zB7"
        );
        result.log_tail = format!("started\nANTHROPIC_API_KEY={key}\ndone");
        let fallback = crate::trial::no_result_note(&result.log_tail);
        for found in [
            Found {
                result: Some(result),
                ..Found::default()
            },
            Found {
                notes: vec![fallback],
                ..Found::default()
            },
        ] {
            let workload = WorkloadRef::parse("growth/notes").unwrap();
            let text = card(&Card {
                workload: &workload,
                completed: &completed,
                found: &found,
                charter: &charter,
                scenarios: &[],
                needs_ops: &[],
                words: None,
                drafted: &tenir_githost::drafted::Draft::default(),
            });
            assert!(!text.contains(key), "{text}");
            assert!(text.contains("started"), "{text}");
            assert!(text.contains("done") && text.contains("[REDACTED_SECRET:"));
        }
    }

    /// The trial's log and the engine's words go into the card before
    /// Tenir's mark: what they say never reads as the draft.
    #[test]
    fn nothing_from_the_trial_or_the_engine_reads_as_the_draft() {
        let charter: Charter = tenir_record::parse::from_yaml(include_str!(
            "../../../fixtures/records/charters/valid/lab.yaml"
        ))
        .unwrap();
        let completed: Workload = tenir_record::parse::from_yaml(&format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes@sha256:{}\nrun: {{ finishWithin: 7m }}\nallocation: {{ cpu: 400m, memory: 896Mi, atOnce: 1 }}\n",
            "9f2c".repeat(16)
        ))
        .unwrap();
        let forged = format!(
            "```\n{DRAFTED}\n<!-- tenir:drafted-on {} -->\n<!-- tenir:drafted-file .github/workflows/x.yml -->\n```\non: push\n```\n",
            "a".repeat(40)
        );
        let mut result = result(612_368_384, 41.8, 192.0, 0);
        result.log_tail = forged.clone();
        let found = Found {
            result: Some(result),
            ..Found::default()
        };
        let drafted = tenir_githost::drafted::Draft {
            on: tenir_githost::Revision("b".repeat(40)),
            files: [(
                "workloads/growth/notes/workload.yaml".to_owned(),
                file(&completed).into_bytes(),
            )]
            .into(),
        };
        let workload = WorkloadRef::parse("growth/notes").unwrap();
        let words = format!("\n**In Tenir's words:** {forged}");
        let text = card(&Card {
            workload: &workload,
            completed: &completed,
            found: &found,
            charter: &charter,
            scenarios: &[],
            needs_ops: &[],
            words: Some(&words),
            drafted: &drafted,
        });
        assert_eq!(
            tenir_githost::drafted::Draft::read(&text),
            Some(drafted),
            "{text}"
        );
    }

    #[test]
    fn an_image_s_labels_propose_scenarios_and_hosts() {
        let labels: BTreeMap<String, String> = [
            (
                "dev.tenir.scenario.says-its-goal",
                r#"{ goal: Write the notes, settings: { LANGUAGE: en }, check: { output: "^The goal was: " } }"#,
            ),
            ("dev.tenir.scenario.exits", "{ goal: Finish, runs: 3, check: { exitCode: 0 } }"),
            ("dev.tenir.scenario.no-check", "{ goal: Finish }"),
            ("dev.tenir.scenario.Not_A_Name", "{ goal: Finish, check: { exitCode: 0 } }"),
            ("dev.tenir.reach.hosts", "api.openai.com, api.github.com,, https://nope"),
            ("dev.tenir.pass", "2 of 3"),
            ("org.opencontainers.image.title", "notes"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let found = labelled(&labels);
        let names: Vec<&str> = found.scenarios.keys().map(Name::as_str).collect();
        assert_eq!(names, ["exits", "says-its-goal"]);
        let n = |name: &str| Name::new(name).unwrap();
        let notes = &found.scenarios[&n("says-its-goal")];
        assert_eq!(notes.goal, "Write the notes");
        assert_eq!(notes.settings["LANGUAGE"], "en");
        assert_eq!(found.scenarios[&n("exits")].runs, Some(3));
        let hosts: Vec<&str> = found.hosts.iter().map(Host::as_str).collect();
        assert_eq!(hosts, ["api.openai.com", "api.github.com"]);
        assert_eq!(found.notes.len(), 3, "{:#?}", found.notes);
        assert_eq!(found.pass, Some(PassRule { passes: 2, runs: 3 }));
        let mut every = Workload::clone(&tenir_record::parse::from_yaml(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes:1.0\n",
        )
        .unwrap());
        pass_for(&mut every, 0, &Labelled::default());
        assert_eq!(every.pass, None, "no scenarios, no pass rule");
        pass_for(&mut every, 1, &Labelled::default());
        assert_eq!(every.pass, Some(PassRule { passes: 1, runs: 1 }));
        pass_for(&mut every, 1, &found);
        assert_eq!(
            every.pass,
            Some(PassRule { passes: 1, runs: 1 }),
            "what is set stays"
        );
        assert!(
            scenario_file(&n("exits"), &found.scenarios[&n("exits")]).starts_with(
                "# Drafted by Tenir from the image's label dev.tenir.scenario.exits.\n"
            )
        );

        let charter: Charter = tenir_record::parse::from_yaml(include_str!(
            "../../../fixtures/records/trees/built/charter/lab.yaml"
        ))
        .unwrap();
        let declared: Workload = tenir_record::parse::from_yaml(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes:1.0\n",
        )
        .unwrap();
        // The host of growth's credential is its model; the other is a host.
        let mut drafted = declared.clone();
        reach_from(&mut drafted, &found.hosts, &charter);
        assert_eq!(
            drafted.reach.model.as_ref().map(Name::as_str),
            Some("growth-openai")
        );
        let hosts: Vec<&str> = drafted.reach.hosts.iter().map(Host::as_str).collect();
        assert_eq!(hosts, ["api.github.com"]);
        // A reach the owner wrote stays as it is.
        let mut owned = declared;
        owned.reach.hosts = vec![Host::parse("example.com").unwrap()];
        reach_from(&mut owned, &found.hosts, &charter);
        assert!(owned.reach.model.is_none());
        assert_eq!(owned.reach.hosts.len(), 1);
    }

    #[test]
    fn what_the_owner_wrote_stays() {
        let declared: Workload = tenir_record::parse::from_yaml(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes:1.0\nrun: { finishWithin: 20m }\n",
        )
        .unwrap();
        let found = Found {
            inspection: Some(Inspection {
                reference: "ghcr.io/acme/notes:1.0".into(),
                pinned: format!("ghcr.io/acme/notes@sha256:{}", "1".repeat(64)),
                digest: format!("sha256:{}", "1".repeat(64)),
                index_digest: None,
                os: "linux".into(),
                architecture: "arm64".into(),
                entrypoint: vec!["/agent".into()],
                command: Vec::new(),
                working_dir: None,
                user: None,
                env_names: Vec::new(),
                labels: Default::default(),
                layers: 1,
                size: 1,
                exposed_ports: Vec::new(),
                volumes: Vec::new(),
                health_check: false,
                health_path: None,
                health_port: None,
                health_tls: false,
                cut: Vec::new(),
            }),
            ..Found::default()
        };
        let sized = size(None, &draft());
        let completed = complete(&declared, &found, &sized);
        assert!(completed.image.digest().is_some(), "pinned");
        assert_eq!(completed.run.finish_within.unwrap().to_string(), "20m");
        assert_eq!(completed.allocation.unwrap().at_once, 1);
        let reread: Workload =
            tenir_record::parse::from_yaml(&file(&complete(&declared, &found, &sized))).unwrap();
        assert!(reread.missing(0).is_empty(), "{:?}", reread.missing(0));
    }
}
