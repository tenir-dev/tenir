// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper on the record of a scenario of services, and what was seen of
//! it: each line of `tenir status` as it changed, each pull request with its
//! title and its body, and which of them the gate left to ops.
//!
//! The keeper runs in the suite's own process, as the keeper's account in the
//! cluster, and only while a scenario ticks it: one that ticks no more has
//! stopped it, and one that calls [`World::starts_again`] has it start with
//! nothing in its memory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::LocalHost;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange};
use tenir_keeper::Status;
use tenir_keeper::runs::ClusterRuns;
use tenir_keeper::service::on_cluster;
use tenir_keeper::service::view::ServiceView;
use tenir_keeper::state::{Shared, WorkloadView};
use tenir_record::service::{PlacedService, ServicePhase, ServiceVersion};
use tenir_record::values::Timestamp;
use tenir_record::{Platform, Snapshot};

use super::super::common::{self, SuiteKeeper, lab};
use super::super::model;
use super::super::model::argo::{self, settled};
use super::super::model::watch::Trace;
use super::super::model::written::inputs;
use super::super::task::{endpoints, run as command, tenir};
use super::{Faults, moment};
use crate::cluster::Cluster;
use crate::keeper::tick_once;
use crate::record::{self, Record};

/// Ops, as the charter of a scenario names them, and Tenir's account.
pub const OPS: &str = "avery";
const BOT: &str = "tenir[bot]";

/// How long the keeper waits between two looks when nothing moves.
const PAUSE: Duration = Duration::from_secs(1);
/// How many times in a row a tick may fail.
const IN_A_ROW: u32 = 5;
/// What a line of the status says of a service that a proof leaves closed.
const FAILED: &str = "its scenarios did not pass";
/// How long it may say so. Tenir runs the scenarios again by itself where a
/// service that this one calls came to the cluster only after them.
const FAILED_FOR: Duration = Duration::from_secs(3 * 60);

/// A line of `tenir status`, without the service's name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub state: String,
    pub because: String,
}

impl Line {
    fn of(said: &str, workload: &str) -> Option<Self> {
        let line = said.lines().next()?.strip_prefix(workload)?;
        let (state, because) = line.strip_prefix(" is ")?.split_once(": ")?;
        Some(Self {
            state: state.to_owned(),
            because: because.to_owned(),
        })
    }

    pub fn is_kept(&self) -> bool {
        self.state == "kept"
    }

    pub fn says(&self, words: &str) -> bool {
        self.because.contains(words)
    }
}

/// What `line` says that the record at the same moment does not bear out.
/// `phase` is where the service's only version is, and `proven` whether the
/// changelog has a proof of it that passed.
fn untrue(line: &Line, phase: Option<ServicePhase>, proven: bool) -> Option<&'static str> {
    let serves = phase == Some(ServicePhase::Serving);
    if line.is_kept() && !serves {
        Some("it is said to be kept, and no version of it serves")
    } else if line.is_kept() && !proven {
        Some("it is said to be kept, and the changelog has no proof of it that passed")
    } else if line.says("nobody may call it") && serves {
        Some("it is said that nobody may call it, and its version serves")
    } else if line.says("serves its callers") && !serves {
        Some("it is said to serve, and no version of it does")
    } else {
        None
    }
}

/// Whether a text names the pull request of this number.
pub fn names_change(text: &str, number: u64) -> bool {
    let at = format!("#{number}");
    text.match_indices(&at)
        .any(|(i, _)| !text[i + at.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

pub struct World<'c> {
    cluster: &'c Cluster,
    trace: &'c Trace,
    reader: &'static Reader,
    writer: Writer,
    keeper: SuiteKeeper<'static, 'c>,
    pub bare: PathBuf,
    dir: TempDir,
    shared: Shared,
    /// Where `tenir status` asks the keeper.
    url: String,
    /// The services whose status is read after each tick, as `shop/cart`.
    follows: Vec<String>,
    /// Every line that was read of each, in order.
    lines: BTreeMap<String, Vec<Line>>,
    /// Since when the status of each says that its proof failed.
    failed_since: BTreeMap<String, Instant>,
    /// What the keeper was at after the last tick.
    at: String,
    /// The same of all of them together, each with its time.
    told: String,
    /// What the keeper opened: each pull request's number and title.
    pub opened: Vec<(u64, String)>,
    /// The titles of Tenir's pull requests that the gate left to ops, by their
    /// numbers.
    pub asked: BTreeMap<u64, String>,
    faults: &'c Faults<'c>,
    errors: BTreeSet<String>,
    /// How many ticks in a row failed.
    failed: u32,
}

impl<'c> World<'c> {
    pub async fn start(
        cluster: &'c Cluster,
        trace: &'c Trace,
        faults: &'c Faults<'c>,
        record: Record,
        follows: &[&str],
    ) -> anyhow::Result<World<'c>> {
        // The keeper borrows the reader for as long as the scenario runs.
        let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
        let writer = cluster.keeper_writer(Scope::tenir()).await?;
        let Record { host, dir } = record;
        let bare = host.repository().to_owned();
        let keeper = keeper_on(cluster, reader, &writer, host)?;
        let shared = Shared::new("lab");
        let url = endpoints(shared.clone(), runs(reader, &writer)).await?;
        Ok(World {
            cluster,
            trace,
            reader,
            writer,
            keeper,
            bare,
            dir,
            shared,
            url,
            follows: follows.iter().map(|w| (*w).to_owned()).collect(),
            lines: BTreeMap::new(),
            failed_since: BTreeMap::new(),
            at: String::new(),
            told: String::new(),
            opened: Vec::new(),
            asked: BTreeMap::new(),
            faults,
            errors: BTreeSet::new(),
            failed: 0,
        })
    }

    /// The keeper starts with nothing in its memory: neither its own, nor what
    /// it answers `tenir status` with.
    pub async fn starts_again(&mut self) -> anyhow::Result<()> {
        let host = LocalHost::open(self.dir.path(), BOT, record::identity(), record::gate())?;
        self.keeper = keeper_on(self.cluster, self.reader, &self.writer, host)?;
        self.shared = Shared::new("lab");
        self.url = endpoints(self.shared.clone(), runs(self.reader, &self.writer)).await?;
        self.trace
            .say("the keeper starts again, with nothing in its memory");
        Ok(())
    }

    pub fn head(&self) -> anyhow::Result<String> {
        let bare = self.bare.display().to_string();
        command("git", &["-C", &bare, "rev-parse", "main"])
    }

    pub fn record(&self) -> anyhow::Result<Snapshot> {
        common::head_record(&self.bare)
    }

    /// The platform of the record, once there is one.
    pub fn platform(&self) -> anyhow::Result<Option<Platform>> {
        Ok(self.record()?.platforms.remove(&lab()))
    }

    /// The first version of a service that is placed.
    pub fn version(&self, workload: &str) -> anyhow::Result<ServiceVersion> {
        let placed = self.placed(workload)?;
        let version = placed.and_then(|s| s.versions.into_iter().next());
        version.with_context(|| format!("{workload} is not on the platform"))
    }

    /// The service on the platform, if it is there.
    pub fn placed(&self, workload: &str) -> anyhow::Result<Option<PlacedService>> {
        let platform = self.platform()?;
        let mut services = platform.into_iter().flat_map(|p| p.services);
        Ok(services.find(|s| s.workload.to_string() == workload))
    }

    /// Every line that the status had of the service so far.
    pub fn lines(&self, workload: &str) -> &[Line] {
        self.lines.get(workload).map_or(&[], Vec::as_slice)
    }

    /// What the status says of the service now.
    pub fn line(&self, workload: &str) -> Line {
        self.lines(workload).last().cloned().unwrap_or_default()
    }

    /// The numbers beside that line, as the console and Slack get them.
    pub fn view(&self, workload: &str) -> anyhow::Result<ServiceView> {
        let said = tenir(&["status", workload, "--json", "--keeper", &self.url])?;
        let mut said: Value = serde_json::from_str(&said)?;
        let view: WorkloadView = serde_json::from_value(said["workload"].take())?;
        let view = view.service;
        view.with_context(|| format!("the status of {workload} has no numbers of a service"))
    }

    /// Keeps the whole of what `tenir status` prints now.
    pub fn keeps_the_status(&self) -> anyhow::Result<()> {
        let all = tenir(&["status", "--keeper", &self.url])?;
        self.trace.seen("status.txt", &all);
        for workload in &self.follows {
            let one = tenir(&["status", workload, "--keeper", &self.url])?;
            self.trace
                .seen(&format!("status-{}.txt", workload.replace('/', "-")), &one);
        }
        Ok(())
    }

    /// Keeps what the record says of the services: their files, their entries,
    /// what is rendered of them and the changelog.
    pub fn keeps_the_record(&self) -> anyhow::Result<()> {
        let files = self.record()?.files.into_iter();
        let ours = |path: &str| {
            !path.starts_with("platform/")
                || path.ends_with("/platform.yaml")
                || path.contains("/services/")
                || path.contains("/tenir-services-")
        };
        let files: Files = files
            .filter(|(path, _)| ours(path))
            .map(|(path, bytes)| (path, Some(bytes)))
            .collect();
        self.trace.keep(&files);
        Ok(())
    }

    /// One tick of the keeper, and what the team and ops read after it.
    pub async fn tick(&mut self) -> anyhow::Result<Status> {
        let ticked = tick_once(&self.keeper, self.cluster, OPS).await;
        let (status, pause) = ticked.with_context(|| self.now())?;
        let at = words(&status);
        if at != self.at {
            self.trace.say(format!("KEEPER: {at}"));
            self.at = at;
        }
        self.shared.record(status.clone()).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(record) = self.keeper.last_record() {
            self.shared.record_snapshot(record).await;
        }
        match &status {
            Status::Opened { change, title } => {
                self.opened.push((*change, title.clone()));
                self.faults.note(self.keeps(*change).await);
            }
            Status::Rebuilt { change, .. } => {
                self.faults.note(self.keeps(*change).await);
            }
            _ => {}
        }
        self.whom_it_asks().await?;
        if let Status::Failed { error } = &status {
            self.failed += 1;
            self.trace.say(format!("THE KEEPER FAILED: {error}"));
            ensure!(
                self.failed < IN_A_ROW,
                "the keeper failed {IN_A_ROW} times in a row: {error}"
            );
        } else {
            self.failed = 0;
        }
        for error in argo::errors(self.cluster).unwrap_or_default() {
            if self.errors.insert(error.clone()) {
                self.trace.say(format!("ARGO CD: {error}"));
            }
        }
        self.reads()?;
        if pause || matches!(status, Status::Idle { .. }) {
            tokio::time::sleep(PAUSE).await;
        }
        Ok(status)
    }

    /// Reads the status of each service, and holds a line that is new to the
    /// record.
    fn reads(&mut self) -> anyhow::Result<()> {
        for workload in self.follows.clone() {
            // The keeper does not know it before its file is on main.
            let Ok(said) = tenir(&["status", &workload, "--keeper", &self.url]) else {
                continue;
            };
            let Some(line) = Line::of(&said, &workload) else {
                let what = "does not begin as it should";
                self.faults
                    .add(format!("the status of {workload} {what}: {said}"));
                continue;
            };
            if self.line(&workload) == line {
                continue;
            }
            let words = format!("{workload} is {}: {}", line.state, line.because);
            self.trace.say(format!("STATUS: {words}"));
            let at = jiff::Timestamp::now().strftime("%H:%M:%S");
            self.told.push_str(&format!("{at} {words}\n"));
            self.trace.write("status-lines.txt", &self.told);
            let placed = self.placed(&workload)?;
            let version = placed.as_ref().and_then(|s| s.versions.first());
            let proven = version.is_some_and(|v| self.has_passed(&workload, &v.id));
            if let Some(why) = untrue(&line, version.map(|v| v.phase), proven) {
                self.faults.add(format!("{why}: \"{words}\""));
            }
            if line.says(FAILED) {
                let since = self.failed_since.entry(workload.clone());
                since.or_insert_with(Instant::now);
            } else {
                self.failed_since.remove(&workload);
            }
            self.lines.entry(workload).or_default().push(line);
        }
        Ok(())
    }

    /// Whether the changelog has a proof of this version that passed.
    fn has_passed(&self, workload: &str, version: &str) -> bool {
        let stem = format!("prove-{}-{version}-", workload.replace('/', "-"));
        let done = Some(tenir_record::changelog::Outcome::Done);
        self.record().is_ok_and(|record| {
            let mut entries = record.changelog.iter();
            entries.any(|((_, id), e)| id.as_str().starts_with(&stem) && e.outcome == done)
        })
    }

    /// Notes which of Tenir's open pull requests the gate leaves to ops. The
    /// suite approves one of them in the tick after the one that opened it.
    async fn whom_it_asks(&mut self) -> anyhow::Result<()> {
        let open = self.keeper.host.all_open_changes().await?;
        let waits = |c: &&ChangeStatus| c.author == BOT && c.gate == Gate::Pending;
        let waiting: Vec<&ChangeStatus> = open.iter().filter(waits).collect();
        if waiting.len() > 1 {
            let titles: Vec<String> = waiting
                .iter()
                .map(|c| format!("#{} \"{}\"", c.change.number, c.title))
                .collect();
            self.faults
                .add(format!("ops are asked at once in {}", titles.join(" and ")));
        }
        for change in waiting {
            let number = change.change.number;
            if self.asked.contains_key(&number) {
                continue;
            }
            self.trace
                .say(format!("OPS ARE ASKED in #{number}: {}", change.title));
            self.asked.insert(number, change.title.clone());
        }
        Ok(())
    }

    /// Keeps a pull request as a person reads it: its title, its body, the
    /// files it touches and what the gate says of it.
    async fn keeps(&self, number: u64) -> anyhow::Result<()> {
        let open = self.keeper.host.all_open_changes().await?;
        let change = open.iter().find(|c| c.change.number == number);
        let change = change.with_context(|| format!("#{number} is not open"))?;
        // The Git host gives no body, and its pull requests are files.
        let file = self.dir.path().join(format!("pulls/{number}.json"));
        let pull: Value = serde_json::from_str(&std::fs::read_to_string(&file)?)?;
        let text = format!(
            "# #{number} {}\n\nopened by {}\n\n{}\n\n## Files\n\n- {}\n\n## The gate\n\n```\n{}\n```\n",
            change.title,
            change.author,
            pull["body"].as_str().unwrap_or_default(),
            change.paths.join("\n- "),
            self.judged(change)?.trim_end()
        );
        let head: String = change.head.0.chars().take(7).collect();
        self.trace
            .write(&format!("pull-requests/{number:02}-{head}.md"), &text);
        Ok(())
    }

    /// The report of `tenir verify` on a change.
    fn judged(&self, change: &ChangeStatus) -> anyhow::Result<String> {
        let pushers = [change.author.clone()];
        let asked = tenir_packs::gate::Asked {
            actor: &change.author,
            pushers: Some(&pushers),
            approvals: &change.approvals,
            now: Timestamp::now(),
        };
        let packs = common::packs()?;
        let (base, head) = (self.head()?, &change.head.0);
        let report =
            tenir_packs::gate::judge(&self.bare, &base, head, asked, &packs, &|_, _| Vec::new());
        report.map(|r| r.to_text()).map_err(anyhow::Error::msg)
    }

    /// A pull request that a person opens, the gate lets through on its own,
    /// and the person merges.
    pub async fn brings(
        &self,
        person: &str,
        branch: &str,
        (title, body): (&str, &str),
        files: Files,
    ) -> anyhow::Result<()> {
        let change = NewChange {
            branch: branch.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
            files,
        };
        let change = self.keeper.host.open_change_as(change, person)?;
        self.faults.note(self.keeps(change.number).await);
        let status = self.keeper.host.change(&change).await?;
        self.trace.say(format!(
            "{person} opens #{}: {title}\n{}",
            change.number,
            self.judged(&status).unwrap_or_else(|e| format!("{e:#}"))
        ));
        if status.gate != Gate::Passed {
            self.faults.add(format!(
                "the gate does not let {person} merge #{} alone: {:?}",
                change.number, status.gate
            ));
            self.keeper.host.approve(&change, OPS)?;
        }
        self.keeper.host.merge(&change).await?;
        self.trace
            .say(format!("{person} merges #{}", change.number));
        model::again("publishing the record", || async {
            record::publish(&self.bare, self.cluster)
        })
        .await
    }

    /// Ticks until the keeper has nothing left to do, twice in a row.
    pub async fn until_idle(&mut self, limit: Duration) -> anyhow::Result<()> {
        let began = Instant::now();
        let mut idle = 0;
        while idle < 2 {
            let status = self.tick().await?;
            idle = if matches!(status, Status::Idle { .. }) {
                idle + 1
            } else {
                0
            };
            if began.elapsed() > limit {
                moment(self.cluster, self.trace);
                let limit = limit.as_secs();
                bail!("the keeper is not done within {limit} s; it is at {status:?}");
            }
        }
        Ok(())
    }

    /// Ticks until `is` holds. The time runs out with what the status says.
    pub async fn until(
        &mut self,
        what: &str,
        limit: Duration,
        is: impl Fn(&Self) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let began = Instant::now();
        while !is(self)? {
            let status = self.tick().await?;
            if began.elapsed() > limit {
                let limit = limit.as_secs();
                let now = self.now();
                moment(self.cluster, self.trace);
                return Err(anyhow!(
                    "{what}: not within {limit} s. The keeper is at {status:?}, and {now}"
                ));
            }
        }
        let took = began.elapsed().as_secs();
        self.trace.say(format!("REACHED in {took} s: {what}"));
        Ok(())
    }

    /// Ticks until a version of the service serves its callers, or its proof
    /// says that it does not come to that.
    pub async fn until_it_serves(&mut self, workload: &str, limit: Duration) -> anyhow::Result<()> {
        self.until(&format!("{workload} serves"), limit, |w| {
            let failed = w.failed_since.get(workload);
            ensure!(
                failed.is_none_or(|since| since.elapsed() < FAILED_FOR),
                "{workload} does not come to serve: {}",
                w.line(workload).because
            );
            w.serves(workload)
        })
        .await
    }

    pub fn serves(&self, workload: &str) -> anyhow::Result<bool> {
        let placed = self.placed(workload)?;
        let mut versions = placed.iter().flat_map(|s| &s.versions);
        Ok(versions.any(|v| v.phase == ServicePhase::Serving))
    }

    /// Waits until Argo CD holds main as it is now, applied and healthy. The
    /// keeper stands still meanwhile, so main does not move.
    pub async fn applied(&self, applications: &[&str], limit: Duration) -> anyhow::Result<()> {
        settled(self.cluster, &self.head()?, applications, limit).await
    }

    /// What the status says of every service, in one line.
    fn now(&self) -> String {
        let lines = self.follows.iter().map(|workload| {
            let line = self.line(workload);
            format!("{workload} is \"{}: {}\"", line.state, line.because)
        });
        format!("the status says {}", lines.collect::<Vec<_>>().join(", "))
    }
}

/// What the keeper is at, in a line.
fn words(status: &Status) -> String {
    match status {
        Status::Idle { revision } => format!("idle at {}", short(revision)),
        Status::Waiting {
            change,
            title,
            gate,
        } => match gate {
            Gate::Pending => format!("waits for approval of #{change} \"{title}\""),
            Gate::Passed => format!("the gate passed #{change} \"{title}\""),
            Gate::Failed { summary } => {
                format!("the gate failed #{change} \"{title}\": {summary}")
            }
        },
        Status::Opened { change, title } => format!("opened #{change} \"{title}\""),
        Status::Rebuilt { change, title } => format!("built #{change} \"{title}\" again"),
        Status::Merged { change, revision } => {
            format!("merged #{change}, and main is at {}", short(revision))
        }
        Status::Applying { revision, why } => {
            format!("waits for Argo CD at {}: {why}", short(revision))
        }
        Status::Checking {
            component,
            step,
            why,
        } => format!("checks {component}, the step {step}: {why}"),
        Status::Materialising { workload, why } => format!("at {workload}: {why}"),
        other => format!("{other:?}"),
    }
}

fn short(revision: &str) -> &str {
    revision.get(..8).unwrap_or(revision)
}

/// The keeper as `tenir keeper` puts it together for services, which it reads,
/// proves and looks after with its own account.
fn keeper_on<'c>(
    cluster: &'c Cluster,
    reader: &'static Reader,
    writer: &Writer,
    host: LocalHost,
) -> anyhow::Result<SuiteKeeper<'static, 'c>> {
    let keeper = common::keeper_on(cluster, reader, host, inputs()?)?;
    Ok(keeper.with_services_on(Arc::new(on_cluster::Cluster {
        reader: reader.clone(),
        writer: writer.clone(),
    })))
}

fn runs(reader: &Reader, writer: &Writer) -> ClusterRuns {
    ClusterRuns {
        reader: reader.clone(),
        writer: writer.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(said: &str) -> Line {
        Line::of(said, "shop/cart").unwrap()
    }

    #[test]
    fn the_first_line_of_the_status_is_read() {
        let read = line("shop/cart is unmet: placed on lab; it waits: for this\n\nCard\n");
        assert_eq!(read.state, "unmet");
        assert_eq!(read.because, "placed on lab; it waits: for this");
        assert_eq!(Line::of("shop/checkout is kept: well", "shop/cart"), None);
    }

    #[test]
    fn a_line_is_held_to_the_record() {
        let kept = line("shop/cart is kept: serves its callers with 2 copies");
        assert_eq!(untrue(&kept, Some(ServicePhase::Serving), true), None);
        assert!(untrue(&kept, Some(ServicePhase::Serving), false).is_some());
        assert!(untrue(&kept, Some(ServicePhase::Proving), true).is_some());
        let closed = line("shop/cart is unmet: placed on lab; nobody may call it before that");
        assert_eq!(untrue(&closed, Some(ServicePhase::Proving), false), None);
        assert!(untrue(&closed, Some(ServicePhase::Serving), true).is_some());
        assert_eq!(
            untrue(&line("shop/cart is unmet: accepted"), None, false),
            None
        );
    }

    #[test]
    fn a_pull_request_is_named_by_all_of_its_number() {
        assert!(names_change("after #4.", 4));
        assert!(!names_change("after #42", 4));
        assert!(names_change("#42, then #4", 4));
    }
}
