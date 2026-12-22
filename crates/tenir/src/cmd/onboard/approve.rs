// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The steps `build` and `placement`: the two approvals that onboarding
//! gives in the person's name, as ops, each once its pull request is there.
//!
//! On an empty cluster the keeper builds the platform in one pull request,
//! which the gate judges as needing ops. Once it merges and every step has
//! passed its checks, the keeper ends the build in a pull request that
//! passes alone. Then it places the sample task in a pull request of its
//! own, which waits for ops too. Each approval is given beforehand with
//! `--approve`, or asked at the prompt with the pull request's title, its
//! link and what one approval covers; `--yes` gives neither.
//!
//! When a step of the build fails, the keeper undoes the build in a pull
//! request that needs ops and opens a decision. It is shown and asked for
//! at a prompt alone, and never approved beforehand.
//!
//! Onboarding approves nothing else: only Tenir's own pull request of each
//! kind, and only when all its files are under `platform/<cluster>/` or
//! `changelog/<cluster>/`, as `suite/gate/build.sh` does, the undo's one
//! decision beside them. Every other change that waits for ops is named.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use tenir_record::Snapshot;
use tenir_record::changelog::{ChangelogEntry, Outcome as Ended};
use tenir_record::values::WorkloadRef;

use super::pulls::{Pull, Record, Verdict};
use super::run::{Approval, Env, Outcome};
use super::sample::NAME;

/// How long the build may take, from the step's start to the build's end:
/// the keeper opens it on its next tick, Argo CD applies five components,
/// and each step has 30 minutes.
pub const BUILD_LIMIT: Duration = Duration::from_secs(3 * 60 * 60);

/// How long the placement may take: the keeper wraps the image again first.
pub const PLACEMENT_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How often GitHub is read while a step waits.
pub const EVERY: Duration = Duration::from_secs(15);

/// The body of an approval that onboarding gives.
const APPROVED: &str = "Approved with tenir onboard, in my name, as ops.";

/// One of Tenir's pull requests that the steps to "kept" act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The first build: "Build the platform on <cluster>: N steps of M
    /// components", from `<prefix>build-<cluster>-<release>`.
    Build,
    /// Its end, which passes alone, from `…-done`.
    Done,
    /// Its undo after a failed step, which needs ops and opens a decision,
    /// from `…-undo`.
    Undo,
    /// The sample task's placement: "Place <team>/echo on <cluster>".
    Placement,
}

/// What `pull` is, when it is one of Tenir's that these steps act on.
pub fn kind(pull: &Pull, bot: &str, cluster: &str, team: &str) -> Option<Kind> {
    if !pull.author.eq_ignore_ascii_case(bot) {
        return None;
    }
    if pull.title == format!("Place {team}/{NAME} on {cluster}") {
        return Some(Kind::Placement);
    }
    let leaf = pull.branch.rsplit('/').next().unwrap_or_default();
    if !pull
        .title
        .starts_with(&format!("Build the platform on {cluster}: "))
        || !leaf.starts_with(&format!("build-{cluster}-"))
    {
        return None;
    }
    if leaf.ends_with("-done") {
        Some(Kind::Done)
    } else if leaf.ends_with("-undo") {
        Some(Kind::Undo)
    } else if leaf.ends_with("-declined") {
        None
    } else {
        Some(Kind::Build)
    }
}

/// The changes that wait for ops and are not onboarding's to approve, each
/// named once for its head.
#[derive(Debug, Default)]
pub struct Named {
    heads: BTreeSet<(u64, String)>,
    /// By number, with the title: what the run leaves waiting.
    pub left: BTreeMap<u64, String>,
}

impl Named {
    /// The pull requests left waiting, as a clause for a step's note.
    pub fn clause(&self) -> String {
        if self.left.is_empty() {
            return String::new();
        }
        let all: Vec<String> = self
            .left
            .iter()
            .map(|(number, title)| format!("#{number} \"{title}\""))
            .collect();
        format!(
            "; left waiting for ops, not onboarding's to approve: {}",
            all.join(", ")
        )
    }
}

/// What a step says once: a line again only when it differs.
#[derive(Debug, Default)]
struct Said(BTreeSet<String>);

impl Said {
    fn once(&mut self, say: &(dyn Fn(&str) + Sync), line: String) {
        if self.0.insert(line.clone()) {
            say(&line);
        }
    }
}

/// What the steps to "kept" read and act with.
pub struct Ctx {
    pub record: Record,
    /// Tenir's bot: the login of Tenir's app.
    pub bot: String,
    pub team: String,
    /// When preflight read the cluster: an entry of the changelog opened
    /// before then is of an earlier cluster of the same name.
    pub since: Option<jiff::Timestamp>,
}

impl Ctx {
    /// From what the state holds, with the person's own sign-in.
    pub async fn of(
        state: &super::state::State,
        api: &str,
        cluster: &str,
        team: &str,
    ) -> anyhow::Result<Self> {
        let (Some(record), Some(verify), Some(tenir)) =
            (&state.record, &state.apps.verify, &state.apps.tenir)
        else {
            anyhow::bail!("the record repository and the two apps are not made yet");
        };
        let sign_in = crate::cmd::login::identity().await?;
        Ok(Self {
            record: Record {
                github: super::gh::GitHub::signed_in(api, &sign_in).await?,
                repository: record.repository.clone(),
                login: sign_in.login,
                verify_app: verify.id,
                cluster: cluster.to_owned(),
            },
            bot: format!("{}[bot]", tenir.slug),
            team: team.to_owned(),
            since: state
                .done
                .get(super::plan::StepId::Preflight.name())
                .map(|d| d.at),
        })
    }

    async fn snapshot(&self) -> anyhow::Result<Snapshot> {
        self.record.snapshot(&self.team, NAME, self.since).await
    }

    fn workload(&self) -> anyhow::Result<WorkloadRef> {
        WorkloadRef::parse(&format!("{}/{NAME}", self.team)).map_err(|e| anyhow::anyhow!("{e}"))
    }
}

/// The step `build`: approves the first build when asked, and waits until
/// the build has ended done.
pub async fn build(ctx: &Ctx, env: &Env<'_>, named: &mut Named) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let cluster = ctx.record.cluster.clone();
    let mut said = Said::default();
    loop {
        let pulls = ctx.record.open().await?;
        let mut ours = BTreeSet::new();
        for pull in &pulls {
            if let Some(kind @ (Kind::Build | Kind::Done | Kind::Undo)) =
                kind(pull, &ctx.bot, &cluster, &ctx.team)
            {
                ours.insert(pull.number);
                if let Some(why) = judge(ctx, env, pull, kind, &mut said).await? {
                    return Ok(Outcome::Waits(why));
                }
            }
        }
        name_others(ctx, env, &pulls, &ours, named).await?;
        let snapshot = ctx.snapshot().await?;
        match latest_build(&snapshot, &cluster) {
            Some((id, entry)) if entry.outcome == Some(Ended::Done) => {
                return Ok(Outcome::Done(Some(format!(
                    "the platform's first build {id} is done: {}{}",
                    entry.summary,
                    named.clause()
                ))));
            }
            Some((id, entry)) if entry.outcome.is_some() && ours.is_empty() => {
                let decisions: Vec<_> = snapshot
                    .decisions
                    .iter()
                    .filter(|(did, _)| did.as_str().starts_with(&format!("{id}-")))
                    .collect();
                if let Some((did, decision)) = decisions.iter().find(|(_, d)| d.is_open()) {
                    let options: Vec<String> = decision
                        .options
                        .iter()
                        .map(|o| format!("{}, {}", o.id, o.summary))
                        .collect();
                    return Ok(Outcome::Waits(format!(
                        "the platform's first build {id} failed and is undone, and its decision {did} asks you, as ops: {} Answer it with tenir decide {did} <option>, one of: {}. Then run tenir onboard again",
                        decision.question,
                        options.join("; ")
                    )));
                }
                if decisions.is_empty() {
                    anyhow::bail!(
                        "the platform's first build {id} ended {:?} with no decision to answer: {}",
                        entry.outcome.expect("some"),
                        entry.summary
                    );
                }
                // Answered: the keeper builds again, in a new pull request.
                said.once(
                    env.say,
                    format!("the decision on the build {id} is answered; waiting for the keeper"),
                );
            }
            Some((id, _)) if ours.is_empty() => said.once(
                env.say,
                format!(
                    "the build {id} is merged: the keeper checks each of its steps once Argo CD has applied it"
                ),
            ),
            None if ours.is_empty() => said.once(
                env.say,
                format!(
                    "waiting for the keeper to open the platform's first build on {cluster}"
                ),
            ),
            _ => {}
        }
        if started.elapsed() > BUILD_LIMIT {
            anyhow::bail!(
                "the platform's first build on {cluster} has not ended in {} hours: the keeper's status says where it is",
                BUILD_LIMIT.as_secs() / 3600
            );
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// The step `placement`: approves the sample task's placement when asked,
/// and waits until `platform.yaml` places it.
pub async fn placement(ctx: &Ctx, env: &Env<'_>, named: &mut Named) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let cluster = ctx.record.cluster.clone();
    let workload = ctx.workload()?;
    let mut said = Said::default();
    loop {
        let pulls = ctx.record.open().await?;
        let mut ours = BTreeSet::new();
        for pull in &pulls {
            if kind(pull, &ctx.bot, &cluster, &ctx.team) == Some(Kind::Placement) {
                ours.insert(pull.number);
                if let Some(why) = judge(ctx, env, pull, Kind::Placement, &mut said).await? {
                    return Ok(Outcome::Waits(why));
                }
            }
        }
        name_others(ctx, env, &pulls, &ours, named).await?;
        let snapshot = ctx.snapshot().await?;
        let placed = snapshot
            .platforms
            .iter()
            .find(|(c, _)| c.as_str() == cluster)
            .is_some_and(|(_, p)| p.workloads.iter().any(|w| w.workload == workload));
        if placed {
            return Ok(Outcome::Done(Some(format!(
                "{workload} is placed on {cluster}{}",
                named.clause()
            ))));
        }
        if ours.is_empty() {
            said.once(
                env.say,
                format!(
                    "waiting for the keeper to place {workload}: it wraps its image again first"
                ),
            );
        }
        if started.elapsed() > PLACEMENT_LIMIT {
            anyhow::bail!(
                "{workload} is not placed on {cluster} after {} minutes: the keeper's status says why",
                PLACEMENT_LIMIT.as_secs() / 60
            );
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// The latest entry of the cluster's first build on `main`.
pub fn latest_build<'a>(
    snapshot: &'a Snapshot,
    cluster: &str,
) -> Option<(&'a str, &'a ChangelogEntry)> {
    let stem = format!("build-{cluster}-");
    snapshot
        .changelog
        .iter()
        .filter(|((c, id), _)| c.as_str() == cluster && id.as_str().starts_with(&stem))
        .max_by_key(|(_, entry)| entry.opened_at.as_jiff())
        .map(|((_, id), entry)| (id.as_str(), entry))
}

/// Acts on one of Tenir's pull requests: `Ok(None)` while it goes on
/// without the person, approved now or before, `Some(why)` when it waits
/// on them.
async fn judge(
    ctx: &Ctx,
    env: &Env<'_>,
    pull: &Pull,
    kind: Kind,
    said: &mut Said,
) -> anyhow::Result<Option<String>> {
    let cluster = &ctx.record.cluster;
    let named = format!("#{} \"{}\"", pull.number, pull.title);
    let waiting = match ctx.record.verdict(&pull.head).await? {
        Verdict::Pending => {
            said.once(env.say, format!("{named} is open, and the gate judges it"));
            return Ok(None);
        }
        Verdict::Passed => {
            said.once(
                env.say,
                format!("{named} passed the gate, and the keeper merges it"),
            );
            return Ok(None);
        }
        Verdict::Failed { report } => {
            anyhow::bail!("the gate failed {named}, {}:\n\n{report}", pull.url)
        }
        Verdict::WaitsForOps { waiting } => waiting,
    };
    if kind == Kind::Done {
        return Ok(Some(format!(
            "{named} waits for ops, where the end of a build passes alone, so onboarding does not approve it. Read it at {}",
            pull.url
        )));
    }
    if ctx.record.approved(pull.number, &pull.head).await? {
        said.once(
            env.say,
            format!("{named} has your approval: the keeper asks the gate to judge it again"),
        );
        return Ok(None);
    }
    let files = ctx.record.files(pull.number).await?;
    let mut outside = ctx.record.outside(&files);
    if kind == Kind::Undo {
        // The undo's one decision, which its entry names.
        let leaf = pull.branch.rsplit('/').next().unwrap_or_default();
        let decision = format!("decisions/{}-", leaf.trim_end_matches("-undo"));
        let decisions = outside.iter().filter(|f| f.starts_with(&decision)).count();
        if decisions == 1 {
            outside.retain(|f| !f.starts_with(&decision));
        }
    }
    if !outside.is_empty() {
        return Ok(Some(format!(
            "{named} waits for ops, and it changes files outside platform/{cluster}/ and changelog/{cluster}/, so onboarding does not approve it: {}. Read it at {}, and approve it on GitHub yourself if you mean to",
            outside.join(", "),
            pull.url
        )));
    }
    let covers = covers(&waiting);
    let (what, about) = match kind {
        Kind::Build => (
            Some(Approval::Build),
            vec![
                format!(
                    "The keeper opened the platform's first build, {named}: {}",
                    pull.url
                ),
                format!(
                    "One approval from you, as ops, covers what in it waits for ops: {covers}."
                ),
            ],
        ),
        Kind::Placement => (
            Some(Approval::Placement),
            vec![
                format!(
                    "The keeper opened the placement of {}/{NAME}, {named}: {}",
                    ctx.team, pull.url
                ),
                format!(
                    "One approval from you, as ops, covers what in it waits for ops: {covers}."
                ),
            ],
        ),
        _ => (
            None,
            vec![
                format!(
                    "A step of the platform's first build failed, and the keeper undoes the build in {named}: {}",
                    pull.url
                ),
                pull.body
                    .split("\n\n")
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                format!(
                    "One approval from you, as ops, covers what in it waits for ops: {covers}. Once it merges, its decision asks you whether to build again."
                ),
            ],
        ),
    };
    let question = format!("Approve {named} in your name, as ops?");
    if let Some(why) = env.approval(what, &about, &question)? {
        return Ok(Some(why));
    }
    ctx.record
        .approve(pull.number, &pull.head, APPROVED)
        .await?;
    (env.tell)(&format!("Approved {named} in your name, as ops."));
    Ok(None)
}

/// What one approval covers, in the gate's words: the changes that wait.
fn covers(waiting: &[String]) -> String {
    const SHOWN: usize = 12;
    let mut text = format!(
        "{} change{}",
        waiting.len(),
        if waiting.len() == 1 { "" } else { "s" }
    );
    let shown: Vec<&str> = waiting.iter().take(SHOWN).map(String::as_str).collect();
    if !shown.is_empty() {
        text.push_str(": ");
        text.push_str(&shown.join("; "));
    }
    if waiting.len() > SHOWN {
        text.push_str(&format!("; and {} more", waiting.len() - SHOWN));
    }
    text
}

/// Names, once for each head, every open pull request other than `ours`
/// that waits for ops.
pub async fn name_others(
    ctx: &Ctx,
    env: &Env<'_>,
    pulls: &[Pull],
    ours: &BTreeSet<u64>,
    named: &mut Named,
) -> anyhow::Result<()> {
    for pull in pulls {
        if ours.contains(&pull.number) || named.heads.contains(&(pull.number, pull.head.clone())) {
            continue;
        }
        if let Verdict::WaitsForOps { .. } = ctx.record.verdict(&pull.head).await? {
            named.heads.insert((pull.number, pull.head.clone()));
            named.left.insert(pull.number, pull.title.clone());
            (env.tell)(&format!(
                "Not approved: #{} \"{}\" waits for ops, and it is not a change that onboarding approves: {}",
                pull.number, pull.title, pull.url
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(title: &str, branch: &str, author: &str) -> Pull {
        Pull {
            number: 3,
            title: title.into(),
            author: author.into(),
            branch: branch.into(),
            head: "abc".into(),
            url: "https://github.com/alice/record/pull/3".into(),
            body: String::new(),
        }
    }

    #[test]
    fn tenir_s_pull_requests_are_known_by_their_author_title_and_branch() {
        let bot = "tenir-alice[bot]";
        let k = |title: &str, branch: &str, author: &str| {
            kind(&pull(title, branch, author), bot, "lab", "growth")
        };
        assert_eq!(
            k(
                "Build the platform on lab: 9 steps of 5 components",
                "tenir/build-lab-0-6-2",
                bot
            ),
            Some(Kind::Build)
        );
        assert_eq!(
            k(
                "Build the platform on lab: 9 steps of 5 components",
                "tenir/build-lab-0-6-2-2",
                bot
            ),
            Some(Kind::Build)
        );
        assert_eq!(
            k(
                "Build the platform on lab: done",
                "tenir/build-lab-0-6-2-done",
                bot
            ),
            Some(Kind::Done)
        );
        assert_eq!(
            k(
                "Build the platform on lab: the ax-server step failed its checks",
                "tenir/build-lab-0-6-2-undo",
                bot
            ),
            Some(Kind::Undo)
        );
        assert_eq!(
            k(
                "Place growth/echo on lab",
                "tenir/place/growth/echo-1a2b3c",
                bot
            ),
            Some(Kind::Placement)
        );
        // Another author, another cluster, another workload: none of these.
        assert_eq!(
            k(
                "Build the platform on lab: 9 steps of 5 components",
                "tenir/build-lab-0-6-2",
                "alice"
            ),
            None
        );
        assert_eq!(
            k(
                "Build the platform on lab-2: 9 steps of 5 components",
                "tenir/build-lab-2-0-6-2",
                bot
            ),
            None
        );
        assert_eq!(
            k(
                "Place growth/other on lab",
                "tenir/place/growth/other-1a2b3c",
                bot
            ),
            None
        );
        assert_eq!(k("The charter: a new team", "charter/teams", bot), None);
    }

    #[test]
    fn what_one_approval_covers_is_counted_and_named_in_the_gate_s_words() {
        assert_eq!(
            covers(&["component lab/ax installed".to_owned()]),
            "1 change: component lab/ax installed"
        );
        let many: Vec<String> = (1..=14).map(|n| format!("step {n}")).collect();
        let text = covers(&many);
        assert!(text.starts_with("14 changes: step 1; step 2;"), "{text}");
        assert!(text.ends_with("step 12; and 2 more"), "{text}");
    }
}
