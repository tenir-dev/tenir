// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper reports: the outcome of its last tick, which its status
//! endpoint serves read only. Nothing here survives a restart, and nothing
//! needs to.

use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use tenir_charter::{models, services};
use tenir_githost::Gate;
use tenir_record::charter::WorkloadType;
use tokio::sync::RwLock;

use crate::model::live::{Prometheus, Why};
use crate::model::on_cluster::OnCluster;

/// The outcome of one tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum Status {
    Starting,
    /// The record has errors at the head; nothing moves until they are fixed.
    Invalid {
        revision: String,
        errors: Vec<String>,
    },
    NoCharter {
        cluster: String,
    },
    /// Ops hold Tenir: every change stops.
    Held {
        cluster: String,
    },
    /// Another keeper holds the lease; this one waits to take over.
    Standby {
        holder: String,
    },
    /// Nothing to do, but what people closed without a merge, which the
    /// report's closed list names.
    Idle {
        revision: String,
    },
    /// A change of Tenir's is open and waits, on the gate, an approval, a sync or a check.
    Waiting {
        change: u64,
        title: String,
        gate: Gate,
    },
    /// The tick opened a pull request.
    Opened {
        change: u64,
        title: String,
    },
    /// Main moved past a pull request of Tenir's while it waited, so the
    /// tick built it again on main's head. It waits for its approvals again.
    Rebuilt {
        change: u64,
        title: String,
    },
    /// A step is merged and the GitOps engine has not applied it, or it is not healthy.
    Applying {
        revision: String,
        why: String,
    },
    /// A step's checks could not be looked at; they are looked at again on the next tick.
    Checking {
        component: String,
        step: String,
        why: String,
    },
    /// A step that restarts the pool's workers does not start: a team's
    /// session driver has no replica that leads. It starts by
    /// itself once every team's driver does.
    AwaitingDrivers {
        /// The step, in words.
        step: String,
        /// The teams whose driver does not lead.
        teams: Vec<String>,
        /// When this keeper first saw the earliest of them without one.
        since: String,
        /// Whether the wait is past the time a rollout or a crash takes.
        late: bool,
        why: String,
    },
    /// The door's install is open, main moved past it, and the keeper has not
    /// read the cluster's issuer since it started, so the plan holds the
    /// door: the pull request is left open, for a time, rather than closed
    /// and opened again.
    AwaitingIssuer {
        change: u64,
        title: String,
        why: String,
    },
    /// The change's pull request was closed without a merge, so it is not
    /// opened again until a person reopens it.
    Declined {
        title: String,
        /// The pull request, when Tenir knows it.
        #[serde(skip_serializing_if = "Option::is_none")]
        change: Option<u64>,
        /// What a person does to let Tenir go on.
        #[serde(rename = "wayBack")]
        way_back: String,
    },
    /// A decision about the component's checks is open.
    HeldBack {
        component: String,
    },
    /// A commit on main did not pass the gate, so the GitOps engine stays
    /// on the last commit that did, and Tenir moves nothing on until main
    /// passes again or ops answer the decision about it.
    Refused {
        /// The first commit since `applied` that did not pass.
        revision: String,
        /// The commit the cluster stays on.
        applied: String,
        why: String,
    },
    /// The registry's read credentials are not there yet, and the keeper
    /// waits for them before it does anything.
    AwaitingSignIn {
        why: String,
    },
    /// The charter's registry does not hold every image the plan pins, or
    /// the keeper cannot tell, so the next change of a component waits.
    AwaitingImages {
        /// The change that waits, such as `agent-substrate v1.0.1`.
        change: String,
        /// The images not there, or not looked for, as the tree pulls them.
        missing: Vec<String>,
        /// Which are missing, and how to copy them.
        why: String,
    },
    /// The Git host does not say yet who brought a commit onto main, so the
    /// gate has no verdict on it: the keeper asks again on the next tick,
    /// and the GitOps engine stays on the last commit that passed.
    Unnamed {
        /// The first commit since `applied` that nobody is named for.
        revision: String,
        /// The commit the cluster stays on.
        applied: String,
    },
    /// The cluster runs something Tenir may not take over; Tenir stops.
    Foreign {
        component: String,
        difference: String,
    },
    /// The tick merged a pull request.
    Merged {
        change: u64,
        revision: String,
    },
    /// An accepted workload is on its way onto the platform.
    Materialising {
        workload: String,
        why: String,
    },
    /// A placed workload's scenarios run, beside the ticks.
    Proving {
        workload: String,
        why: String,
    },
    Failed {
        error: String,
    },
}

impl Status {
    /// A change whose pull request, `change`, a person closed without a
    /// merge.
    pub fn declined(title: String, change: u64) -> Self {
        Self::Declined {
            title,
            change: Some(change),
            way_back: crate::branch::way_back(change),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// When the keeper started, for its health before its first tick ends.
    #[serde(skip)]
    pub started: std::time::Instant,
    /// When the last tick ended.
    #[serde(skip)]
    pub ended: Option<std::time::Instant>,
    /// How long the keeper is healthy without a tick that ends.
    #[serde(skip)]
    pub stale_after: std::time::Duration,
    pub version: &'static str,
    pub cluster: String,
    pub ticks: u64,
    pub last: Status,
    /// When the last tick ended, as RFC 3339.
    pub at: Option<String>,
    /// What the last sync of AX's objects did, when it did anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ax: Option<crate::ax_sync::Synced>,
    /// The declarations picked up last, as `#<number> <workload>: drafting`
    /// or `refused`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declarations: Vec<String>,
    /// The platform's components, with their reasons.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentView>,
    /// Every workload of the cluster's teams, with its state.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<WorkloadView>,
    /// The latest moves between kept and unmet, as `<workload> is unmet: …`
    /// or `<workload> is kept again: …`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<String>,
    /// The open decisions: Tenir's changes that wait for a crew, and the
    /// choices under `decisions/`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<crate::decisions::Item>,
    /// What the charter's pins hold back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<String>,
    /// The open pull requests.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangeLine>,
    /// The changes of Tenir's that a person closed without a merge, and that
    /// the last tick would go on with: each says how to let it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closed: Vec<crate::branch::ClosedLine>,
    /// The latest changelog entries, the latest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changelog: Vec<ChangelogLine>,
    /// What a channel should show now: the open matters, and those that
    /// ended in the last day.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matters: Vec<tenir_chat::Matter>,
    /// The charter's slack entry, when it has one.
    #[serde(skip)]
    pub slack: Option<tenir_record::charter::Slack>,
    /// The charter's console entry, when it has one.
    #[serde(skip)]
    pub console: Option<tenir_record::charter::Console>,
    /// The record as the last tick read it.
    #[serde(skip)]
    pub record: Option<Arc<tenir_record::Snapshot>>,
    /// What is missing for the keeper to read the registry, while its
    /// credentials are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_unread: Option<String>,
    /// Until when the keeper's requests to GitHub wait for its reset, as
    /// RFC 3339, while GitHub says the rate limit of Tenir's app is reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_waits_until: Option<String>,
    /// What the build under way said of the room when it opened, while the
    /// cluster seemed to lack it (room is said, and is no gate): what was
    /// counted, what the schedulable nodes have free,
    /// and that the build went on. Kept until the build's entry closes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// What the build under way waits for, as the last tick saw it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_waits: Option<BuildWaits>,
    /// Where that wait is read, from the keeper's GitHub client.
    #[serde(skip)]
    pub github: Option<tenir_githost::github::RateLimit>,
}

/// What a tick saw of the workloads and the platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Views {
    /// What a channel should show now.
    pub matters: Vec<tenir_chat::Matter>,
    /// The charter's slack entry, when it has one.
    pub slack: Option<tenir_record::charter::Slack>,
    /// The charter's console entry, when it has one.
    pub console: Option<tenir_record::charter::Console>,
    pub workloads: Vec<WorkloadView>,
    pub components: Vec<ComponentView>,
    /// Workloads that moved between kept and unmet in this tick, once for
    /// each cause.
    pub moves: Vec<String>,
    /// The open decisions, both forms in one list.
    pub decisions: Vec<crate::decisions::Item>,
    /// What the charter's pins hold back, and why.
    pub blocked: Vec<String>,
    /// The open pull requests.
    pub changes: Vec<ChangeLine>,
    /// The cluster's latest changelog entries, the latest first.
    pub changelog: Vec<ChangelogLine>,
}

/// An open pull request, as the read endpoints give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLine {
    pub number: u64,
    pub title: String,
    pub author: String,
    /// `passed`, `pending` or why it failed.
    pub gate: String,
    /// While no verdict is coming: how the gate's run stands, in the host's
    /// words where it gave some, and what follows. It has no full stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_run: Option<String>,
}

/// A changelog entry, as the read endpoints give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogLine {
    pub id: String,
    pub summary: String,
    pub opened_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// How many changelog entries the read endpoints give.
pub const CHANGELOG_KEPT: usize = 50;

/// What an agent's view says when the verdict of the version that serves
/// is of another template than the one the charter renders it as now.
pub const PROVEN_AGAIN: &str = "it is proven again on its new template";

/// How many moves the report keeps, the latest last.
const MOVES_KEPT: usize = 50;

/// What the build under way waits for, when a step of it is not ready: the
/// one thing that says most of why, in the cluster's own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildWaits {
    /// The step, as `<component>-<step>`.
    pub step: String,
    /// What waits, in a few words: the same while the same thing waits.
    pub about: String,
    /// What waits and why, with no full stop.
    pub why: String,
    /// What someone can do about it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_do: Option<String>,
    /// Whether waiting cures it.
    pub cure: crate::checks::waits::Cure,
    /// When Tenir undoes the build if it still waits then, as RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl BuildWaits {
    /// Why the build waits, what to do about it, and what follows, with no
    /// full stop at its end.
    pub fn text(&self) -> String {
        use crate::checks::waits::Cure;
        let mut out = self.why.clone();
        if let Some(to_do) = &self.to_do {
            out.push_str(&format!(". {to_do}"));
        }
        match self.cure {
            Cure::Someone => {
                out.push_str(". Waiting alone does not cure it");
                if let Some(until) = self
                    .until
                    .as_deref()
                    .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                {
                    out.push_str(&format!(
                        ": at {} Tenir undoes the build and asks ops what to do",
                        until.strftime("%H:%M UTC")
                    ));
                }
            }
            Cure::MayPass => out.push_str(". It may still pass by itself"),
            Cure::Unsaid => {}
        }
        out
    }
}

/// The report the loop writes and the endpoints read.
#[derive(Clone)]
pub struct Shared(
    pub Arc<RwLock<Report>>,
    /// What the keeper asks about models with, once it has it.
    Arc<OnceLock<Arc<dyn OnCluster>>>,
);

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Shared").field(&self.0).finish()
    }
}

impl Shared {
    pub fn new(cluster: &str) -> Self {
        let report = Arc::new(RwLock::new(Report {
            started: std::time::Instant::now(),
            ended: None,
            stale_after: crate::r#loop::TICK_LIMIT * 2,
            version: env!("CARGO_PKG_VERSION"),
            cluster: cluster.to_owned(),
            ticks: 0,
            last: Status::Starting,
            at: None,
            ax: None,
            declarations: Vec::new(),
            components: Vec::new(),
            workloads: Vec::new(),
            moves: Vec::new(),
            decisions: Vec::new(),
            blocked: Vec::new(),
            changes: Vec::new(),
            closed: Vec::new(),
            changelog: Vec::new(),
            matters: Vec::new(),
            slack: None,
            console: None,
            record: None,
            registry_unread: None,
            github_waits_until: None,
            room: None,
            build_waits: None,
            github: None,
        }));
        Self(report, Arc::default())
    }

    /// Has the endpoints ask Prometheus as the keeper does, which is through
    /// `on`. Only the first counts.
    pub fn asks_models_through(&self, on: Arc<dyn OnCluster>) {
        let _ = self.1.set(on);
    }

    /// The Prometheus at `address`.
    pub(crate) fn prometheus(&self, address: &str) -> Result<Prometheus, Why> {
        let through = self.1.get().and_then(|on| on.prometheus(address));
        through.unwrap_or_else(|| Prometheus::at(address))
    }

    /// Reads the keeper's wait for GitHub's reset from its client.
    pub async fn watch_github(&self, rate_limit: tenir_githost::github::RateLimit) {
        self.0.write().await.github = Some(rate_limit);
    }

    /// Keeps what the build under way said of the room.
    pub async fn record_room(&self, room: Option<String>) {
        self.0.write().await.room = room;
    }

    /// Keeps what the build under way waits for.
    pub async fn record_build_waits(&self, waits: Option<BuildWaits>) {
        self.0.write().await.build_waits = waits;
    }

    /// Keeps what is missing for the keeper to read the registry.
    pub async fn record_sign_in(&self, missing: Option<String>) {
        self.0.write().await.registry_unread = missing;
    }

    /// Keeps what the last tick saw of the workloads and the platform.
    pub async fn record_snapshot(&self, record: Arc<tenir_record::Snapshot>) {
        self.0.write().await.record = Some(record);
    }

    pub async fn record_views(&self, views: Views) {
        let mut report = self.0.write().await;
        report.components = views.components;
        report.workloads = views.workloads;
        report.decisions = views.decisions;
        report.blocked = views.blocked;
        report.changes = views.changes;
        report.changelog = views.changelog;
        report.matters = views.matters;
        report.slack = views.slack;
        report.console = views.console;
        report.moves.extend(views.moves);
        let excess = report.moves.len().saturating_sub(MOVES_KEPT);
        report.moves.drain(..excess);
    }

    /// Keeps how the open pull requests stand. A tick that ends early gives
    /// only these: what was said before of the gate's runs, in a workload's
    /// words, then changes with them.
    pub async fn record_changes(&self, changes: Vec<ChangeLine>) {
        let mut report = self.0.write().await;
        let report = &mut *report;
        let says = |number: u64, run: Option<&String>| match run {
            Some(run) => format!("#{number}, and {run}"),
            None => format!("#{number} for the gate"),
        };
        for before in &report.changes {
            let now = changes.iter().find(|c| c.number == before.number);
            let (was, is) = (
                says(before.number, before.gate_run.as_ref()),
                says(before.number, now.and_then(|c| c.gate_run.as_ref())),
            );
            if was != is {
                for workload in &mut report.workloads {
                    workload.because = workload.because.replace(&was, &is);
                }
            }
        }
        report.changes = changes;
    }

    /// Keeps the closed changes the last tick came across.
    pub async fn record_closed(&self, closed: Vec<crate::branch::ClosedLine>) {
        self.0.write().await.closed = closed;
    }

    /// Keeps the declarations a tick picked up, when it picked up any.
    pub async fn record_declarations(&self, picked: &[crate::declare::PickedUp]) {
        if picked.is_empty() {
            return;
        }
        self.0.write().await.declarations = picked
            .iter()
            .map(|p| match p {
                crate::declare::PickedUp::Draft(d) => {
                    format!("#{} {}: drafting", d.change.number, d.workload)
                }
                crate::declare::PickedUp::Refused {
                    change, workload, ..
                } => format!("#{} {workload}: refused", change.number),
            })
            .collect();
    }

    /// Keeps what a sync of AX's objects did, when it did something.
    pub async fn record_ax(&self, synced: crate::ax_sync::Synced) {
        if !synced.is_empty() {
            self.0.write().await.ax = Some(synced);
        }
    }

    pub async fn record(&self, status: Status) {
        let mut report = self.0.write().await;
        report.ticks += 1;
        report.last = status;
        report.at = Some(jiff::Timestamp::now().to_string());
        report.ended = Some(std::time::Instant::now());
    }

    /// How long the keeper stays healthy without a tick that ends.
    pub async fn stale_after(&self, after: std::time::Duration) {
        self.0.write().await.stale_after = after;
    }

    /// Whether the keeper's ticks still end: unhealthy, with why, when the
    /// last ended, or the keeper started, longer ago than its ticks may
    /// take.
    pub async fn health(&self) -> Result<(), String> {
        let report = self.0.read().await;
        let since = report.ended.unwrap_or(report.started).elapsed();
        if since > report.stale_after {
            return Err(match report.ended {
                Some(_) => format!("the last tick ended {}s ago", since.as_secs()),
                None => format!("no tick has ended in {}s", since.as_secs()),
            });
        }
        Ok(())
    }

    /// The report, with the wait for GitHub's reset as it is now: the tick
    /// that waits does not end until it ends.
    pub async fn report(&self) -> Report {
        let mut report = self.0.read().await.clone();
        report.github_waits_until = report
            .github
            .as_ref()
            .and_then(tenir_githost::github::RateLimit::until)
            .and_then(|until| jiff::Timestamp::try_from(until).ok())
            .and_then(|until| until.round(jiff::Unit::Second).ok())
            .map(|until| until.to_string());
        report
    }
}

/// A workload's state, as `docs/concepts.md` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadState {
    /// Tenir has drafted it, or is drafting it. Nobody has accepted it.
    Proposed,
    /// Accepted without scenarios: it runs on best effort and expires.
    Draft,
    /// Accepted with scenarios, and every check passes.
    Kept,
    /// A check fails, or has not passed yet, or a decision is open.
    Unmet,
    /// Its owner has ended it.
    Retired,
}

/// A workload as `tenir status` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadView {
    pub workload: String,
    /// What it is, by its file, by the pull request that brings it, or by what
    /// the platform still has of it. Nothing where none of them says.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WorkloadType>,
    pub state: WorkloadState,
    /// Why, in its owner's terms.
    pub because: String,
    /// What Tenir keeps true and what the workload may use, from its file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub card: Vec<CardLine>,
    /// The pull request about it that is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<DecisionView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardLine {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionView {
    pub id: String,
    pub owner: String,
    pub question: String,
    /// What applies until it is answered.
    pub fallback: String,
    pub opened_at: String,
}

/// A component of the platform, with the reason it is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentView {
    pub name: String,
    pub version: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// The change it is in, when one is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changing: Option<String>,
}

/// An open pull request that brings a workload's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWorkload {
    pub workload: tenir_record::values::WorkloadRef,
    pub change: u64,
    /// Whether Tenir has posted the draft's card on it.
    pub drafted: bool,
    /// Why Tenir's draft waits, when it could not read the image.
    pub waits: Option<String>,
    /// What Tenir says where it has no card of the files as they are: why a
    /// model cannot be served, or what the pull request waits for.
    pub said: Option<String>,
    /// The rows of that card, as Tenir posted them.
    pub card: Vec<CardLine>,
    /// Whether it declares an agent, whose draft has no trial run.
    pub agent: bool,
    /// The type that its file says, where that can be read.
    pub kind: Option<WorkloadType>,
}

fn text<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn joined<T: Serialize>(values: &[T]) -> String {
    values.iter().map(text).collect::<Vec<_>>().join(", ")
}

fn short(image: &tenir_record::values::ImageRef) -> String {
    let digest = image.digest().unwrap_or_default();
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    hex[..hex.len().min(12)].to_owned()
}

/// The card of a workload's file, with what its placement adds.
pub fn card(
    workload: &tenir_record::workload::Workload,
    scenarios: &[&tenir_record::Name],
    placed: Option<&tenir_record::platform::Placed>,
) -> Vec<CardLine> {
    let mut lines = Vec::new();
    let mut line = |label: &str, value: String| {
        if !value.is_empty() {
            lines.push(CardLine {
                label: label.to_owned(),
                value,
            });
        }
    };
    line(
        "image",
        workload
            .image
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
    );
    if let Some(placed) = placed {
        line("wrapped", placed.image.to_string());
        line("command", placed.command.join(" "));
    }
    match (workload.workload_type, workload.serve.as_ref()) {
        (WorkloadType::Agent, Some(serve)) => {
            let per = text(&serve.per);
            let within = |what: &str, d: &Option<tenir_record::values::Duration>| {
                d.as_ref()
                    .map(|d| format!("{what} {}", text(d)))
                    .unwrap_or_default()
            };
            let targets = [
                within("resumes within", &serve.resume_within),
                within("answers within", &serve.answer_within),
            ]
            .iter()
            .filter(|t| !t.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
            line(
                "serves",
                format!(
                    "an agent, one copy per {per}{}",
                    if targets.is_empty() {
                        String::new()
                    } else {
                        format!(": {targets}")
                    }
                ),
            );
            line("callers", joined(&serve.callers));
            line("keeps", joined(workload.kept_files()));
        }
        (WorkloadType::Agent, None) => {
            line("serves", "an agent, one copy per session".to_owned());
        }
        // Told once a model can be placed.
        (WorkloadType::Model | WorkloadType::Service, _) => {}
        (WorkloadType::Task, _) => {
            let when = workload
                .run
                .schedule
                .as_ref()
                .map_or("on demand".to_owned(), |s| format!("on {}", text(s)));
            let within = workload
                .run
                .finish_within
                .as_ref()
                .map(|d| format!(", within {}", text(d)))
                .unwrap_or_default();
            line("runs", format!("{when}{within}"));
        }
    }
    if let Some(model) = &workload.reach.model {
        line("model", model.to_string());
    }
    line("hosts", joined(&workload.reach.hosts));
    line("repositories", joined(&workload.reach.repositories));
    let address = tenir_packs::render::model_door::address_for_workloads;
    let models = workload.reach.models.iter();
    let models: Vec<String> = models.map(|m| format!("{m} at {}", address(m))).collect();
    line("models", models.join(", "));
    if let Some(a) = &workload.allocation {
        line(
            "allocation",
            match workload.workload_type {
                WorkloadType::Agent => {
                    format!(
                        "{} CPU, {} memory per session, {} running at once",
                        a.cpu.as_str(),
                        a.memory.as_str(),
                        a.at_once
                    )
                }
                WorkloadType::Service => {
                    format!(
                        "{} CPU, {} memory per copy, {} copies at most",
                        a.cpu.as_str(),
                        a.memory.as_str(),
                        a.at_once
                    )
                }
                WorkloadType::Task | WorkloadType::Model => {
                    format!(
                        "{} CPU, {} memory, {} at once",
                        a.cpu.as_str(),
                        a.memory.as_str(),
                        a.at_once
                    )
                }
            },
        );
    }
    line(
        "pass",
        workload
            .pass
            .map_or("every run".to_owned(), |p| p.to_string()),
    );
    line(
        "scenarios",
        if scenarios.is_empty() {
            "none, so it runs as a draft".to_owned()
        } else {
            scenarios
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        },
    );
    line("ask first", joined(&workload.ask_first));
    line("while open", text(&workload.while_open));
    lines
}

/// What the first failed check of a proof's failed scenarios showed.
fn why_failed(entry: &tenir_record::ChangelogEntry) -> String {
    use tenir_record::changelog::{CheckResult, StepResult};
    entry
        .steps
        .iter()
        .filter(|s| s.result != Some(StepResult::Passed))
        .flat_map(|s| &s.checks)
        .find(|c| c.result != CheckResult::Passed)
        .map_or(String::new(), |c| format!(" ({})", c.evidence))
}

/// The type of a workload whose file is gone, by what the platform still has
/// of it: its entry, or the note of a model that was retired.
fn left_type(
    platform: &tenir_record::Platform,
    w: &tenir_record::values::WorkloadRef,
) -> Option<WorkloadType> {
    let model = platform.models.iter().any(|m| m.workload() == *w)
        || platform.retired_models.iter().any(|m| m.workload() == *w);
    let agent = platform.agents.iter().any(|a| a.workload == *w);
    let task = platform.workloads.iter().any(|t| t.workload == *w);
    [
        (task, WorkloadType::Task),
        (agent, WorkloadType::Agent),
        (model, WorkloadType::Model),
    ]
    .into_iter()
    .find_map(|(is, kind)| is.then_some(kind))
}

/// Every workload of `cluster`'s teams, with its state: from the record on
/// the main branch, the open pull requests that bring a workload's file,
/// and the latest checks, which are the proofs in the changelog.
pub fn workload_views(
    record: &tenir_record::Snapshot,
    cluster: &tenir_record::Name,
    open: &[OpenWorkload],
    runs: &[crate::checks::run::RunCheck],
) -> Vec<WorkloadView> {
    use std::collections::BTreeMap;
    use tenir_record::changelog::Outcome;
    use tenir_record::values::WorkloadRef;
    use tenir_record::workload::Completeness;

    let Some(charter) = record.charters.get(cluster) else {
        return Vec::new();
    };
    let ours = |w: &WorkloadRef| charter.people.teams.contains_key(&w.team);
    let platform = record.platforms.get(cluster);
    let placed = |w: &WorkloadRef| {
        platform.and_then(|p| p.workloads.iter().find(|placed| &placed.workload == w))
    };
    // A trial's entry is no placement of its agent: it is a draft version,
    // said as on trial below.
    let agent_on = |w: &WorkloadRef| {
        platform.and_then(|p| {
            p.agents
                .iter()
                .find(|placed| &placed.workload == w && placed.trial.is_none())
        })
    };
    // What a status says of the removal of a placed agent whose file no
    // longer is an accepted agent's: one that serves stays until retiring is
    // built; one still tried before it serves never served, and comes off at
    // once.
    let removal = |w: &WorkloadRef| {
        if agent_on(w).is_some_and(|a| a.trying) {
            "it is still tried before it serves, so Tenir takes it off"
        } else {
            crate::materialise::REMOVAL_WAITS
        }
    };
    // What a placed agent's status says. The keeper adds
    // when the door was seen to serve it, or what it waits for ([`crate::served`]).
    let serving = format!("placed on {cluster}");
    // Why an accepted agent is where it is: placed as accepted, placed as
    // accepted before, or not placed yet.
    let agent_words = |w: &WorkloadRef, dir: &tenir_record::snapshot::WorkloadDir| match agent_on(w)
    {
        Some(placed) if crate::materialise::agent_placed_as_accepted(placed, &dir.workload) => {
            serving.clone()
        }
        Some(placed) => format!(
            "changed since it was placed on {cluster}: {}",
            crate::materialise::agent_change(placed, &dir.workload)
        ),
        None => format!("waiting to be placed on {cluster}, so it serves nowhere yet"),
    };
    let decisions = |w: &WorkloadRef| -> Vec<DecisionView> {
        record
            .decisions
            .iter()
            .filter(|(_, d)| &d.cluster == cluster && d.is_open() && d.about.as_ref() == Some(w))
            .map(|(id, d)| DecisionView {
                id: id.to_string(),
                owner: d.owner.to_string(),
                question: d.question.clone(),
                fallback: d.fallback.clone(),
                opened_at: d.opened_at.to_string(),
            })
            .collect()
    };
    let mut views: BTreeMap<WorkloadRef, WorkloadView> = BTreeMap::new();
    for (w, dir) in record.workloads.iter().filter(|(w, _)| ours(w)) {
        let names: Vec<&tenir_record::Name> = dir.scenarios.keys().collect();
        let on = placed(w);
        let open_decisions = decisions(w);
        let completeness = dir.workload.completeness(dir.scenarios.len());
        let (state, because) = match (completeness, dir.workload.workload_type) {
            (_, WorkloadType::Model) => (WorkloadState::Proposed, models::NOT_READY.to_owned()),
            (_, WorkloadType::Service) => {
                (WorkloadState::Proposed, services::NOT_READY.to_owned())
            }
            (Completeness::Declared, WorkloadType::Task | WorkloadType::Agent) => (
                WorkloadState::Proposed,
                if agent_on(w).is_some() {
                    format!(
                        "its file still misses {}; it is placed on {cluster}, and {}",
                        dir.workload.missing(dir.scenarios.len()).join(", "),
                        removal(w)
                    )
                } else {
                    format!(
                        "its file still misses {}",
                        dir.workload.missing(dir.scenarios.len()).join(", ")
                    )
                },
            ),
            (Completeness::Draft | Completeness::Complete, WorkloadType::Task)
                if agent_on(w).is_some() =>
            (
                WorkloadState::Unmet,
                format!(
                    "it is a task now, and it is placed on {cluster} as an agent: {}",
                    removal(w)
                ),
            ),
            (Completeness::Draft, WorkloadType::Agent) => (
                WorkloadState::Draft,
                format!("accepted without scenarios; {}", agent_words(w, dir)),
            ),
            (Completeness::Draft, WorkloadType::Task) => (
                WorkloadState::Draft,
                "accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios".to_owned(),
            ),
            // An agent placed as accepted, its callers let in, is kept
            // while the latest proof of the placement that serves passed.
            // While a new version is placed beside it, the version that
            // serves keeps its own verdict: a proof of the new version
            // decides whether new sessions get it, and nothing else.
            (Completeness::Complete, WorkloadType::Agent) => match agent_on(w) {
                Some(placed)
                    if !placed.trying
                        && (crate::materialise::agent_placed_as_accepted(placed, &dir.workload)
                            || placed.next.as_deref().is_some_and(|next| {
                                crate::materialise::agent_placed_as_accepted(next, &dir.workload)
                            })) =>
                {
                    // While a version is beside, the verdict is named by the
                    // version it is of: a resize shares the image's digest
                    // with the version it resizes.
                    let at = match placed.next.as_deref().and_then(|n| n.version_name().ok()) {
                        Some(next) => format!(
                            "{}, of its version {} that serves, beside which its new version {next} is placed",
                            short(&placed.image),
                            placed
                                .version_name()
                                .map(|v| v.to_string())
                                .unwrap_or_default()
                        ),
                        None => short(&placed.image),
                    };
                    // A verdict counts for the template its runs met, as the
                    // keeper holds it: one of another template, which a
                    // charter change renders the version as, keeps nothing,
                    // and the version is proven again on its new one.
                    let template = crate::materialise::serving_template(placed, charter);
                    match crate::agent_proof::proof(record, cluster, placed) {
                        Some(entry)
                            if crate::agent_proof::proven_template(entry)
                                .is_some_and(|t| Some(t) != template.as_deref()) =>
                        {
                            (
                                WorkloadState::Unmet,
                                format!(
                                    "accepted; {}; {} {at} on its template {}, and the charter now renders it as {}: {PROVEN_AGAIN}",
                                    agent_words(w, dir),
                                    if entry.outcome == Some(Outcome::Done) {
                                        crate::agent_proof::PASSED
                                    } else {
                                        crate::agent_proof::FAILED
                                    },
                                    crate::agent_proof::proven_template(entry).unwrap_or_default(),
                                    template.as_deref().unwrap_or("no template")
                                ),
                            )
                        }
                        Some(entry) if entry.outcome == Some(Outcome::Done) => (
                            WorkloadState::Kept,
                            format!(
                                "accepted; {}; {} {at}: {}",
                                agent_words(w, dir),
                                crate::agent_proof::PASSED,
                                crate::agent_proof::proof_words(entry)
                            ),
                        ),
                        Some(entry) => (
                            WorkloadState::Unmet,
                            format!(
                                "accepted; {}; {} {at}: {}",
                                agent_words(w, dir),
                                crate::agent_proof::FAILED,
                                crate::agent_proof::proof_words(entry)
                            ),
                        ),
                        None => (
                            WorkloadState::Unmet,
                            format!(
                                "accepted; {}; {} {at}",
                                agent_words(w, dir),
                                crate::agent_proof::NOT_RUN_YET
                            ),
                        ),
                    }
                }
                Some(_) => (
                    WorkloadState::Unmet,
                    format!("accepted; {}; no check of it has passed yet", agent_words(w, dir)),
                ),
                None => (
                    WorkloadState::Unmet,
                    format!("accepted; {}", agent_words(w, dir)),
                ),
            },
            (Completeness::Complete, WorkloadType::Task) => match on {
                Some(p) if crate::materialise::placed_as_accepted(p, &dir.workload) => {
                    let stem = crate::checks::scenario::stem(p);
                    let proof = record
                        .changelog
                        .iter()
                        .filter(|((c, id), _)| {
                            c == cluster
                                && id
                                    .as_str()
                                    .strip_prefix(&stem)
                                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
                        })
                        .map(|(_, entry)| entry)
                        .max_by_key(|entry| entry.opened_at);
                    let steps = |entry: &tenir_record::ChangelogEntry| {
                        entry
                            .steps
                            .iter()
                            .map(|s| s.summary.clone())
                            .collect::<Vec<_>>()
                            .join("; ")
                    };
                    match proof {
                        Some(entry) if entry.outcome == Some(Outcome::Done) => (
                            WorkloadState::Kept,
                            format!("its scenarios passed at {}: {}", short(&p.image), steps(entry)),
                        ),
                        Some(entry) => (
                            WorkloadState::Unmet,
                            format!(
                                "its scenarios failed at {}: {}{}",
                                short(&p.image),
                                steps(entry),
                                why_failed(entry)
                            ),
                        ),
                        None => (
                            WorkloadState::Unmet,
                            format!("{NOT_RUN_AT}{} yet", short(&p.image)),
                        ),
                    }
                }
                Some(_) => (WorkloadState::Unmet, placing(cluster, true, None)),
                None => (WorkloadState::Unmet, placing(cluster, false, None)),
            },
        };
        let last_run = runs.iter().find(|r| &r.workload == w);
        let (state, because) = match (open_decisions.first(), last_run) {
            (Some(d), _) if state == WorkloadState::Kept => (
                WorkloadState::Unmet,
                format!("a decision is open: {}", d.question),
            ),
            (None, Some(run)) if state == WorkloadState::Kept && !run.findings.is_empty() => {
                let found: Vec<&str> = run.findings.iter().map(|f| f.evidence.as_str()).collect();
                // What the diagnosis saw, then where it reads the failure
                // started, said as the likely cause it is.
                let started = run.diagnosis.as_ref().map_or(String::new(), |d| {
                    format!(
                        ". {} Likely cause: {}",
                        d.seen(),
                        d.reading().trim_end_matches('.')
                    )
                });
                (
                    WorkloadState::Unmet,
                    format!("its last run, {}: {}{started}", run.job, found.join("; ")),
                )
            }
            _ => (state, because),
        };
        views.insert(
            w.clone(),
            WorkloadView {
                workload: w.to_string(),
                kind: Some(dir.workload.workload_type),
                state,
                because,
                card: card(&dir.workload, &names, on),
                change: open.iter().find(|o| &o.workload == w).map(|o| o.change),
                decisions: open_decisions,
            },
        );
    }
    for o in open.iter().filter(|o| ours(&o.workload)) {
        if views.contains_key(&o.workload) {
            continue;
        }
        views.insert(
            o.workload.clone(),
            WorkloadView {
                workload: o.workload.to_string(),
                kind: o.kind,
                state: WorkloadState::Proposed,
                because: if let Some(why) = &o.waits {
                    format!(
                        "Tenir has not drafted it yet in #{}, and tries again: {why}",
                        o.change
                    )
                } else if let Some(said) = &o.said {
                    said.clone()
                } else if o.drafted && o.agent {
                    format!(
                        "Tenir drafted the agent in #{}, from its image, with no trial run: it waits for its team to accept the draft, and Tenir places it once accepted",
                        o.change
                    )
                } else if o.drafted {
                    format!("Tenir drafted it in #{}; nobody has accepted it", o.change)
                } else if o.agent {
                    format!(
                        "Tenir is drafting the agent in #{}: it inspects the image, and copies it into the charter's registry when the charter names one",
                        o.change
                    )
                } else {
                    format!("Tenir is drafting it in #{}", o.change)
                },
                // A card from before what is said now is of other files.
                card: if o.said.is_some() {
                    Vec::new()
                } else {
                    o.card.clone()
                },
                change: Some(o.change),
                decisions: decisions(&o.workload),
            },
        );
    }
    let mut gone: Vec<WorkloadRef> = record
        .changelog
        .iter()
        .filter(|((c, _), _)| c == cluster)
        .flat_map(|(_, entry)| entry.workloads.iter().cloned())
        .chain(
            platform
                .into_iter()
                .flat_map(|p| p.workloads.iter().map(|w| w.workload.clone())),
        )
        .chain(platform.into_iter().flat_map(|p| {
            p.agents
                .iter()
                .filter(|a| a.trial.is_none())
                .map(|a| a.workload.clone())
        }))
        .chain(
            platform
                .into_iter()
                .flat_map(|p| p.models.iter().map(|m| m.workload())),
        )
        .filter(|w| ours(w) && !views.contains_key(w))
        .collect();
    gone.sort();
    gone.dedup();
    for w in gone {
        let model = |p: &tenir_record::Platform| p.models.iter().any(|m| m.workload() == w);
        let because = if placed(&w).is_some() || platform.is_some_and(model) {
            format!("its file is gone from the record: Tenir is taking it off {cluster}")
        } else if agent_on(&w).is_some() {
            format!(
                "its file is gone from the record, and it is placed on {cluster}: {}",
                removal(&w)
            )
        } else {
            "its file is gone from the record".to_owned()
        };
        views.insert(
            w.clone(),
            WorkloadView {
                workload: w.to_string(),
                kind: platform.and_then(|p| left_type(p, &w)),
                state: WorkloadState::Retired,
                because,
                card: Vec::new(),
                change: None,
                decisions: decisions(&w),
            },
        );
    }
    // A declared agent's draft version on trial is said as such, on its
    // declaration's view or on one of its own: never as a retired workload.
    for entry in platform.into_iter().flat_map(|p| p.agents.iter()) {
        let Some(number) = entry.trial else { continue };
        let w = &entry.workload;
        if !ours(w) {
            continue;
        }
        let on_trial = format!("a draft version is on trial for #{number}, on {cluster}");
        match views.get_mut(w) {
            Some(view) if view.state == WorkloadState::Proposed => {
                view.because = format!("{} · {on_trial}", view.because);
            }
            Some(_) => {}
            None => {
                views.insert(
                    w.clone(),
                    WorkloadView {
                        workload: w.to_string(),
                        kind: Some(WorkloadType::Agent),
                        state: WorkloadState::Proposed,
                        because: format!("on trial for #{number}: {on_trial}"),
                        card: Vec::new(),
                        change: Some(number),
                        decisions: decisions(w),
                    },
                );
            }
        }
    }
    views.into_values().collect()
}

/// A pull request of Tenir's that places a workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub workload: tenir_record::values::WorkloadRef,
    pub change: u64,
    /// Whether a person closed it without a merge.
    pub closed: bool,
}

/// Why an accepted workload is unmet while Tenir places it, or its new
/// version when it is `changed`, and the pull request that does, once
/// Tenir knows it.
fn placing(cluster: &tenir_record::Name, changed: bool, by: Option<&Placement>) -> String {
    let (accepted, what, placement) = if changed {
        (
            "accepted as changed",
            "the new version",
            "its new version's placement",
        )
    } else {
        ("accepted", "it", "its placement")
    };
    match by {
        Some(p) if p.closed => format!(
            "{accepted}: #{}, {placement} on {cluster}, was closed without a merge; to let Tenir go on, reopen it",
            p.change
        ),
        Some(p) => format!(
            "{accepted}: Tenir is placing {what} on {cluster} in #{}",
            p.change
        ),
        None => format!("{accepted}: Tenir is placing {what} on {cluster}"),
    }
}

/// Names the pull request on each workload of `views` that Tenir is placing:
/// the open one it is placed in, or the one a person closed, which Tenir
/// waits on them to reopen. The keeper learns of a closed one only when it
/// would place the workload, after its views are made, so it names it then.
pub fn name_placements(
    views: &mut [WorkloadView],
    record: &tenir_record::Snapshot,
    cluster: &tenir_record::Name,
    placements: &[Placement],
) {
    use tenir_record::workload::Completeness;
    let placed = record
        .platforms
        .get(cluster)
        .map_or(&[][..], |p| &p.workloads[..]);
    for p in placements {
        let Some(dir) = record.workloads.get(&p.workload) else {
            continue;
        };
        if dir.workload.completeness(dir.scenarios.len()) != Completeness::Complete {
            continue;
        }
        let on = placed.iter().find(|placed| placed.workload == p.workload);
        if on.is_some_and(|on| crate::materialise::placed_as_accepted(on, &dir.workload)) {
            continue;
        }
        let name = p.workload.to_string();
        if let Some(view) = views
            .iter_mut()
            .find(|v| v.workload == name && v.state == WorkloadState::Unmet)
        {
            view.because = placing(cluster, on.is_some(), Some(p));
        }
    }
}

/// What a task's view says before its proof is on main, up to the version.
const NOT_RUN_AT: &str = "its scenarios have not run at ";

/// Says, on each task whose proof waits in a pull request, that its
/// scenarios ran, and where the proof waits: `proofs` holds those words.
pub fn name_proofs(views: &mut [WorkloadView], proofs: &[(String, String)]) {
    for (workload, words) in proofs {
        if let Some(view) = views
            .iter_mut()
            .find(|v| &v.workload == workload && v.because.starts_with(NOT_RUN_AT))
        {
            view.because.clone_from(words);
        }
    }
}

/// Says, on each workload whose view names a pull request that no verdict of
/// the gate is coming for, why: `unjudged` holds those words.
pub fn name_gate(views: &mut [WorkloadView], unjudged: &std::collections::BTreeMap<u64, String>) {
    for view in views {
        let named = unjudged.iter().find(|(number, _)| {
            let name = format!("#{number}");
            view.because
                .split(|c: char| c != '#' && !c.is_ascii_digit())
                .any(|word| word == name)
        });
        if let Some((_, words)) = named
            && !view.because.contains(words.as_str())
        {
            view.because = format!("{}, and {words}", view.because);
        }
    }
}

/// Names, on each accepted agent that is not placed as accepted, why: what
/// it waits for, or why it cannot be rendered, as the keeper's last placing
/// said in `said`.
pub fn name_agent_waits(
    views: &mut [WorkloadView],
    said: &std::collections::BTreeMap<tenir_record::values::WorkloadRef, String>,
) {
    for (workload, why) in said {
        let name = workload.to_string();
        if let Some(view) = views.iter_mut().find(|v| v.workload == name)
            && !view.because.contains(why.as_str())
        {
            view.because = format!("{}: {why}", view.because);
        }
    }
}

/// Names the agents again on the views, with `said`, what the placing step
/// says now: the views are made before the placing step of the same tick,
/// so an agent's status says placed at the tick the keeper goes idle, not
/// one later. Each view starts again from `bases`, what it said before any
/// agent's words were added, so no text is cut out of a joined one.
pub fn rename_agent_waits(
    views: &mut [WorkloadView],
    bases: &std::collections::BTreeMap<String, String>,
    said: &std::collections::BTreeMap<tenir_record::values::WorkloadRef, String>,
) {
    for view in views.iter_mut() {
        if let Some(base) = bases.get(&view.workload) {
            view.because.clone_from(base);
        }
    }
    name_agent_waits(views, said);
}

/// Says on each model's view where it is, in a build that serves models:
/// what the keeper last found of it, in `said`, as long as the record has it
/// where it was then, and otherwise what the record alone tells.
pub(crate) fn name_models(
    views: &mut [WorkloadView],
    record: &tenir_record::Snapshot,
    cluster: &tenir_record::Name,
    said: &std::collections::BTreeMap<tenir_record::values::WorkloadRef, crate::model::place::Said>,
) {
    use tenir_record::workload::Completeness;
    for view in views {
        let Ok(w) = tenir_record::values::WorkloadRef::parse(&view.workload) else {
            continue;
        };
        let Some(by_record) = crate::model::place::by_the_record(record, cluster, &w) else {
            continue;
        };
        let found = said.get(&w).filter(|said| said.by_record == by_record);
        if let Some(dir) = record.workloads.get(&w) {
            let complete = dir.workload.completeness(dir.scenarios.len());
            let is_asked = record
                .decisions
                .values()
                .any(|d| d.cluster == *cluster && d.about.as_ref() == Some(&w) && d.is_open());
            view.state = if complete == Completeness::Declared {
                WorkloadState::Proposed
            } else if !is_asked && found.is_some_and(|said| said.gets.kept) {
                WorkloadState::Kept
            } else {
                WorkloadState::Unmet
            };
        }
        // A model has no scenarios and no runs. What it has is what its callers
        // get.
        view.card = found.map_or_else(Vec::new, |said| said.gets.card.clone());
        view.because = match said.get(&w) {
            Some(said) if said.by_record == by_record => said.words.clone(),
            Some(said) => crate::model::place::since_then(record, cluster, &w, &said.by_record)
                .unwrap_or(by_record),
            None => by_record,
        };
    }
}

/// The platform's components, with the reasons they are there.
pub fn component_views(
    record: &tenir_record::Snapshot,
    cluster: &tenir_record::Name,
) -> Vec<ComponentView> {
    record
        .platforms
        .get(cluster)
        .map(|p| {
            p.components
                .iter()
                .map(|c| ComponentView {
                    name: c.name.to_string(),
                    version: c.version.clone(),
                    reason: c.reason.clone(),
                    workloads: c.workloads.iter().map(ToString::to_string).collect(),
                    pin: c.pin.as_ref().map(|pin| match &pin.until {
                        Some(until) => format!("{} until {}", pin.version, text(until)),
                        None => pin.version.clone(),
                    }),
                    changing: c.change.as_ref().map(|change| {
                        let target = change
                            .target
                            .as_ref()
                            .map(|t| format!(" to {t}"))
                            .unwrap_or_default();
                        format!(
                            "{}{target}, at its step {} ({})",
                            text(&change.phase),
                            change.step,
                            change.entry
                        )
                    }),
                })
                .collect()
        })
        .unwrap_or_default()
}
