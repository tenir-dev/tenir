// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The rules of the gate (`docs/security-model.md`), applied to each change with the charter of the base
//! revision, the change's author, who pushed to it and its approvals.

use std::collections::BTreeSet;

use tenir_record::actor::WORKLOAD_NAME_MAX_FOR_RUNS;
use tenir_record::agent::egress::{HOSTNAMES_MAX, rule_hostnames};
use tenir_record::agent::template::{
    ENV_CERT_FILE, ENV_NAME_CHARS_MAX, ENV_PORT, IMAGE_CHARS_MAX, KEPT_DIRS_MAX,
    READY_PATH_CHARS_MAX, VOLUMES_MAX, cpu_millicores, memory_bytes,
};
use tenir_record::agent::{
    AGENT_NAME_MAX, ANSWER_LIMIT_SECONDS, Caller, RESUME_LIMIT_SECONDS, TEAM_NAME_MAX,
};
use tenir_record::charter::{Authority, Charter, Sandbox};
use tenir_record::decision::Crew;
use tenir_record::snapshot::{RecordError, Snapshot};
use tenir_record::values::{Login, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{ChangeClass, Id, Name, UndoKind};

use crate::change::{Change, changes};
use crate::classify::{Classified, PackIndex, Subject, classify};
use crate::report::{Outcome, Report, Requirement, RevisionError, Verdict};

/// Who made a change, who pushed to it and who approved it, as the Git host
/// reports them, whether the head's generated files are exactly what its
/// sources render to (`tenir_packs::render::check`), and the moment the
/// change is judged at. The verdict reads no clock: whoever asks for it says
/// what time it is.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// Who opened the pull request.
    pub actor: &'a str,
    /// Everyone who pushed to it, or `None` when the Git host cannot say, as
    /// for a pull request from a fork. Being the author meets a need only
    /// when the actor and every one of them are in that crew, and they are
    /// known; when the charter's bot is among them, the change is judged as
    /// Tenir's.
    pub pushers: Option<&'a [String]>,
    pub approvals: &'a [String],
    pub rendered: bool,
    pub now: tenir_record::values::Timestamp,
}

/// One loaded revision of the record and its errors.
#[derive(Debug, Clone, Copy)]
pub struct Revision<'a> {
    pub snapshot: &'a Snapshot,
    pub errors: &'a [RecordError],
}

/// The verdict on the change from `base` to `head`.
pub fn verdict(
    base: Revision<'_>,
    head: Revision<'_>,
    request: Request<'_>,
    packs: &dyn PackIndex,
) -> Report {
    let judge = Judge {
        base: base.snapshot,
        head: head.snapshot,
        request,
    };
    let verdicts: Vec<Verdict> = classify(&changes(base.snapshot, head.snapshot), packs)
        .iter()
        .map(|c| Verdict {
            change: c.change.to_string(),
            class: c.class,
            undo: c.undo,
            outcome: judge.judge(c),
        })
        .collect();
    // What the head's markers are, which needs the packs: a marker at its
    // component's version is the keeper's settings change's alone.
    let markers = crate::settings::settings_markers(head.snapshot, packs);
    let head_errors: Vec<RecordError> = head.errors.iter().cloned().chain(markers).collect();
    let errors: Vec<RevisionError> = [("base", base.errors), ("head", head_errors.as_slice())]
        .into_iter()
        .flat_map(|(revision, errors)| {
            errors.iter().map(move |e| RevisionError {
                revision,
                path: e.path.clone(),
                field: e.field.clone(),
                message: e.message.clone(),
            })
        })
        .collect();
    // Who pushed is said only when it is not the actor alone.
    let pushed_by = match request.pushers {
        Some(pushers)
            if pushers
                .iter()
                .any(|p| !p.eq_ignore_ascii_case(request.actor)) =>
        {
            let mut seen: Vec<String> = Vec::new();
            for p in pushers {
                if !seen.iter().any(|s| s.eq_ignore_ascii_case(p)) {
                    seen.push(p.clone());
                }
            }
            seen
        }
        _ => Vec::new(),
    };
    Report {
        passed: errors.is_empty() && verdicts.iter().all(Verdict::allowed),
        actor: request.actor.to_owned(),
        pushed_by,
        pushers_unknown: request.pushers.is_none(),
        note: None,
        approvals: request.approvals.to_vec(),
        errors,
        verdicts,
    }
}

/// An approval a change needs: from one crew, as the base charter names it.
struct Need {
    crew: Crew,
    members: Vec<Login>,
    why: String,
}

struct Judge<'a> {
    base: &'a Snapshot,
    head: &'a Snapshot,
    request: Request<'a>,
}

impl Judge<'_> {
    fn judge(&self, c: &Classified) -> Outcome {
        if self.tenirs()
            && let Some(cluster) = self.held_cluster(&c.subject)
        {
            return refused(format!(
                "the charter of {cluster} is held: Tenir makes no change until ops releases it"
            ));
        }
        match &c.subject {
            Subject::Charter { cluster } => self.charter(c, cluster),
            Subject::Workload { workload } => self.workload(c, workload),
            Subject::Decision { id } => self.decision(c, id),
            Subject::Changelog { .. } => match c.change {
                Change::ChangelogAdded { .. } | Change::ChangelogGrew { .. } if self.tenirs() => {
                    allowed("Tenir writes the changelog")
                }
                Change::ChangelogAdded { .. } | Change::ChangelogGrew { .. } => {
                    refused("only Tenir writes the changelog")
                }
                _ => refused("the changelog only grows: an entry is never rewritten or removed"),
            },
            Subject::PlatformNote { .. } if self.tenirs() => {
                allowed("Tenir's own notes in platform.yaml")
            }
            Subject::Platform { .. } | Subject::PlatformNote { .. } | Subject::Build { .. }
                if !self.tenirs() =>
            {
                refused("Tenir writes platform.yaml; people pin components in the charter instead")
            }
            Subject::Build { cluster } => self.build(c, cluster),
            Subject::Platform { cluster } => {
                let Some(charter) = self.base.charters.get(cluster) else {
                    return no_charter(cluster);
                };
                let (Some(class), Some(undo)) = (c.class, c.undo) else {
                    return refused("the change has no class");
                };
                self.by_authority(charter, class, undo, None)
            }
            Subject::PlatformNote { .. } => unreachable!("handled above for both authors"),
            Subject::Generated { .. } if !self.tenirs() => refused(
                "a generated file changes only through its sources, never by hand: pin the component in the charter instead",
            ),
            Subject::Generated { .. } if self.request.rendered => {
                allowed("it is what its sources render to, which the gate checked")
            }
            Subject::Generated { cluster } => match self.base.charters.get(cluster) {
                None => no_charter(cluster),
                Some(charter) => self.decide(
                    vec![self.need(
                        Crew::Ops,
                        charter,
                        "the gate could not check that it is what its sources render to",
                    )],
                    "",
                ),
            },
            Subject::Patch { cluster } => match self.base.charters.get(cluster) {
                None => no_charter(cluster),
                Some(charter) => self.decide(
                    vec![self.need(Crew::Ops, charter, "a local patch always goes to ops")],
                    "",
                ),
            },
            Subject::Gate if self.tenirs() => {
                refused("Tenir never changes the gate's workflow or the owners file")
            }
            Subject::Gate => self.decide(vec![self.ops_of_all("only ops change the gate")], ""),
            Subject::Readme => allowed("the README is free text"),
            Subject::Outside { .. } if self.tenirs() => refused("Tenir writes only the record"),
            Subject::Outside { workflow: true } => self.decide(
                vec![self.ops_of_all(
                    "a workflow can act on the gate, so ops approve changes under .github/",
                )],
                "",
            ),
            Subject::Outside { workflow: false } => allowed("outside the record"),
        }
    }

    /// A first build opens only on a cluster that the base holds empty, with
    /// its changelog entry, new in the head. Its components and steps are
    /// judged as changes of their own; its end is Tenir's note.
    fn build(&self, c: &Classified, cluster: &Name) -> Outcome {
        match &c.change {
            Change::BuildOpened { entry, .. } => {
                if !crate::build::empty(self.base.platforms.get(cluster)) {
                    return refused(format!(
                        "a first build opens only on an empty cluster: {cluster} holds more than Argo CD and Tenir as tenir install applied them, a change under way or a placed workload"
                    ));
                }
                let key = (cluster.clone(), entry.clone());
                if self.base.changelog.contains_key(&key) || !self.head.changelog.contains_key(&key)
                {
                    return refused(format!(
                        "a first build comes with its changelog entry, {entry}, new in the same change"
                    ));
                }
                allowed(
                    "a first build on an empty cluster: each of its steps is judged as a change of its own",
                )
            }
            _ => allowed("Tenir's own note: the build ended"),
        }
    }

    fn charter(&self, c: &Classified, cluster: &Name) -> Outcome {
        if self.tenirs() {
            return refused(
                "Tenir never changes a charter: pins and holds are made in a person's name",
            );
        }
        if let Change::CharterAdded { .. } = c.change {
            if self.base.charters.is_empty() {
                return refused(
                    "the first charter is committed to the default branch before the gate is required (see tenir init)",
                );
            }
            return self.decide(vec![self.ops_of_all("only ops add a charter")], "");
        }
        // Before asking ops what the gate would refuse anyway: the accepted
        // agents that the new charter breaks (design 19.8).
        if let Change::CharterChanged { .. } = c.change {
            let broken = self.agents_broken(cluster);
            if !broken.is_empty() {
                return refused(format!(
                    "the change would break {} accepted agent{}: {}. Change the agent{} first, or choose another value",
                    broken.len(),
                    if broken.len() == 1 { "" } else { "s" },
                    broken.join("; "),
                    if broken.len() == 1 { "" } else { "s" },
                ));
            }
        }
        match self.base.charters.get(cluster) {
            None => no_charter(cluster),
            Some(charter) => self.decide(
                vec![self.need(Crew::Ops, charter, "only ops change the charter")],
                "",
            ),
        }
    }

    /// Whether the base has `w` as a draft, placed, whose charter's draft
    /// period is over by the gate's clock.
    fn draft_ended(&self, charter: &Charter, w: &WorkloadRef) -> bool {
        let Some(dir) = self.base.workloads.get(w) else {
            return false;
        };
        if dir.workload.completeness(dir.scenarios.len()) != Completeness::Draft {
            return false;
        }
        let period = charter
            .allocations
            .get(&Name::new(tenir_record::charter::DRAFT).expect("a valid name"))
            .and_then(|a| a.expires_after.as_ref())
            .map(|d| i64::try_from(d.seconds()).unwrap_or(i64::MAX));
        let placed = self
            .base
            .platforms
            .get(&charter.cluster)
            .and_then(|p| p.workloads.iter().find(|p| &p.workload == w))
            .and_then(|p| p.placed_at);
        match (period, placed) {
            (Some(period), Some(at)) => {
                at.as_jiff().as_second().saturating_add(period)
                    <= self.request.now.as_jiff().as_second()
            }
            _ => false,
        }
    }

    fn workload(&self, c: &Classified, w: &WorkloadRef) -> Outcome {
        let Some(charter) = self.single_charter() else {
            return refused(
                "a workload needs exactly one charter in the record: this release keeps one cluster",
            );
        };
        let team = Crew::Team(w.team.clone());
        if let Change::WorkloadRemoved { .. } = c.change {
            if self.tenirs() && self.draft_ended(charter, w) {
                return allowed("its draft period ended, so Tenir retires it");
            }
            return self.decide(
                vec![self.need(team, charter, "only its team retires a workload")],
                "",
            );
        }
        let Some(dir) = self.head.workloads.get(w) else {
            return refused("the workload is not in the head revision");
        };
        let workload = &dir.workload;
        let kind = workload.workload_type;
        if !charter.allows(kind, Sandbox::Gvisor) {
            return refused(format!(
                "the charter of {} does not allow {kind}s in gVisor sandboxes",
                charter.cluster
            ));
        }
        // Before what it still needs: a name that no draft mends.
        if workload.is_agent() && w.name.as_str().contains("--") {
            return refused(format!(
                "an agent's name may not contain \"--\": its actors are named after it, as <agent>--<hash> ({w})"
            ));
        }
        if workload.is_agent() && w.name.as_str().len() > AGENT_NAME_MAX {
            return refused(format!(
                "an agent's name is at most {AGENT_NAME_MAX} characters, so that its template and actors, named <agent>-<hash> and <agent>--<hash>, stay within the 63 that a Kubernetes name allows ({w} has {})",
                w.name.as_str().len()
            ));
        }
        let missing = workload.missing(dir.scenarios.len());
        if !missing.is_empty() {
            return refused(format!(
                "not ready to accept: it still needs {}",
                missing.join(", ")
            ));
        }
        let resize = matches!(
            &c.change,
            Change::WorkloadChanged { fields, .. } if fields.iter().all(|f| f == "allocation")
        );
        if let Some(why) = self.misplaced(w, dir, resize) {
            return refused(why);
        }
        if let Some(why) = agent_render_limits(w, workload, charter) {
            return refused(why);
        }
        if matches!(c.change, Change::WorkloadDeclared { .. }) && charter.is_held() {
            return refused(format!(
                "the charter of {} is held: no workload is accepted until ops releases it",
                charter.cluster
            ));
        }

        let mut needs = Vec::new();
        if !self.tenirs() {
            needs.push(self.need(team.clone(), charter, "only its team changes a workload"));
        } else if c.class == Some(ChangeClass::WorkloadSameVersion) {
            if let Some(outcome) = self.authority_need(
                charter,
                ChangeClass::WorkloadSameVersion,
                UndoKind::Revert,
                Some(&team),
                &mut needs,
            ) {
                return outcome;
            }
        } else {
            needs.push(self.need(
                team.clone(),
                charter,
                "a new version of a workload is its owner's to accept",
            ));
        }
        let others = self.team_beside(w);
        for (class, why) in beyond_charter(charter, w, workload, &others) {
            let before = needs.len();
            if let Some(Outcome::Refused { why: rule }) =
                self.authority_need(charter, class, UndoKind::Revert, None, &mut needs)
            {
                return refused(format!("{why}, and {rule}"));
            }
            if let Some(need) = needs.get_mut(before) {
                need.why = format!("{why}; {}", need.why);
            }
        }
        let alone = format!("the charter lets Tenir resize {w} inside its allocation alone");
        self.decide(needs, &alone)
    }

    /// The team's other workloads in the head that count against its share:
    /// every one that is more than declared.
    fn team_beside(&self, w: &WorkloadRef) -> Vec<&Workload> {
        self.head
            .workloads
            .iter()
            .filter(|(other, dir)| {
                other.team == w.team
                    && *other != w
                    && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
            })
            .map(|(_, dir)| &dir.workload)
            .collect()
    }

    /// The accepted agents that a change of the charter would break, each
    /// with the rules it would no longer keep (design 5 and 19.8, row T18).
    ///
    /// A charter change reaches an agent's file through what `agent_file`
    /// and the gate's agent rules take from the charter: the credential of
    /// its model (its variable, its host and so the host names of its egress
    /// rule, and whether the charter still defines it), whether the charter
    /// still allows agents, and the team's allocation and cap on sessions.
    /// The header, prefix and key of a credential, the team's reach and its
    /// callers change what the file holds or what the agent was accepted
    /// under, but no rule refuses the agent for them: they stay the
    /// approval's. Each agent is judged with the rules it is judged by when
    /// it changes itself, against the head's charter, and a rule counts only
    /// when the base's charter kept it: an agent that already broke a rule
    /// does not hold up every later change of the charter.
    ///
    /// A task is not judged: the gate does nothing for a task when the
    /// charter changes under it, and this change leaves that as it is.
    fn agents_broken(&self, cluster: &Name) -> Vec<String> {
        let (Some(base), Some(head)) = (
            self.base.charters.get(cluster),
            self.head.charters.get(cluster),
        ) else {
            return Vec::new();
        };
        if self.base.charters.len() != 1 {
            return Vec::new();
        }
        let mut broken = Vec::new();
        for (w, dir) in &self.head.workloads {
            let workload = &dir.workload;
            if !workload.is_agent()
                || workload.completeness(dir.scenarios.len()) == Completeness::Declared
            {
                continue;
            }
            let others = self.team_beside(w);
            let before = agent_charter_rules(base, w, workload, &others);
            for (rule, why) in agent_charter_rules(head, w, workload, &others) {
                if before.iter().all(|(kept, _)| *kept != rule) {
                    broken.push(format!("agent {w}: {why}"));
                }
            }
        }
        broken
    }

    /// What is wrong with the workload that no one's approval mends, as the
    /// rules of an agent and of what it names say: the scenarios that suit
    /// its type, the agents it reaches, its service targets, its tenants and
    /// what "move everyone" asks of its files. An agent's team may drop a
    /// caller or retire the agent on its own: an entry in another workload's
    /// `reach.agents` that this leaves dangling is refused when that workload
    /// next changes.
    ///
    /// `resize` is whether the change touches the allocation alone, as the
    /// keeper's own resize does (design 19.8).
    fn misplaced(
        &self,
        w: &WorkloadRef,
        dir: &tenir_record::snapshot::WorkloadDir,
        resize: bool,
    ) -> Option<String> {
        let workload = &dir.workload;
        for (name, scenario) in &dir.scenarios {
            if let Some(why) = scenario.misfit(workload.workload_type) {
                return Some(format!(
                    "scenario {name} does not suit {} {w}: {why}",
                    article(workload.workload_type.as_str())
                ));
            }
        }
        if workload.is_agent() && !workload.reach.repositories.is_empty() {
            return Some(
                "an agent names reach.repositories, and the first version checks no repository out for an agent: remove it, or a reach that does nothing misleads"
                    .to_owned(),
            );
        }
        if !workload.is_agent()
            && !workload.reach.agents.is_empty()
            && w.name.as_str().len() > WORKLOAD_NAME_MAX_FOR_RUNS
        {
            return Some(format!(
                "it may reach agents, and its name has {} characters where its runs carry at most {WORKLOAD_NAME_MAX_FOR_RUNS} whole: the actor of a scenario or trial run is named <task>--<suffix> in at most 63, an agent tells the task by the name before the last \"--\", and a name is never cut. Shorten the name, or remove reach.agents",
                w.name.as_str().len()
            ));
        }
        if let Some(why) = self.agent_reach(w, workload, resize) {
            return Some(why);
        }
        let serve = workload.serve.as_ref()?;
        if let Some(resume) = &serve.resume_within
            && resume.seconds() > RESUME_LIMIT_SECONDS
        {
            return Some(format!(
                "resumeWithin is {resume}, and a suspended session answers again within {RESUME_LIMIT_SECONDS}s at the longest"
            ));
        }
        if let Some(answer) = &serve.answer_within
            && answer.seconds() > ANSWER_LIMIT_SECONDS
        {
            return Some(format!(
                "answerWithin is {answer}, and an answer takes 5m at the longest"
            ));
        }
        if let Some(outside) = serve
            .tenants_from
            .iter()
            .find(|t| !serve.callers.contains(t))
        {
            return Some(format!(
                "tenantsFrom names {outside}, which is not among the callers: only a caller can be trusted to name the tenant"
            ));
        }
        if serve.move_everyone
            && let Some(before) = self.base.workloads.get(w).map(|b| &b.workload)
            && before.is_agent()
        {
            if !same_files(before.kept_files(), workload.kept_files()) {
                return Some(format!(
                    "it is marked move everyone, but keeps {} where the version it replaces keeps {}: a session moves only to a version that keeps the same files",
                    listed(workload.kept_files()),
                    listed(before.kept_files())
                ));
            }
            // The mark holds for the version it came with and no later one.
            if before.serve.as_ref().is_some_and(|s| s.move_everyone)
                && !before.same_session_version(workload)
            {
                return Some(
                    "it is still marked move everyone, a mark that came with the version it replaces and holds for that version alone: remove moveEveryone from this version, which then moves nobody, or mark it again in a version of its own"
                        .to_owned(),
                );
            }
        }
        None
    }

    /// The agents the workload reaches: each of them is an agent in the
    /// record that lists this workload among its callers.
    ///
    /// A `resize` (a change of the allocation alone) passes every entry that
    /// no longer holds: the agent dropped the workload, was retired, became a
    /// task or is only declared. The agent's team may do each of these on its
    /// own, and the keeper's own resize of the caller would be refused each
    /// time. Any other change of the caller is refused until the entry goes.
    fn agent_reach(&self, w: &WorkloadRef, workload: &Workload, resize: bool) -> Option<String> {
        if resize {
            return None;
        }
        let me = Caller::Workload(w.clone());
        for named in &workload.reach.agents {
            let Some(agent) = self.head.workloads.get(named) else {
                return Some(format!(
                    "it may reach agent {named}, which the record does not hold: remove it from reach.agents"
                ));
            };
            if !agent.workload.is_agent() {
                return Some(format!(
                    "it may reach {named}, which is not an agent: remove it from reach.agents"
                ));
            }
            if agent.workload.completeness(agent.scenarios.len()) == Completeness::Declared {
                return Some(format!(
                    "it may reach agent {named}, which is only declared: it is not accepted yet, and its callers are not settled; remove it from reach.agents until it is"
                ));
            }
            let lists = agent
                .workload
                .serve
                .as_ref()
                .is_some_and(|serve| serve.callers.contains(&me));
            if !lists {
                return Some(format!(
                    "it may reach agent {named}, which does not list {w} among its callers: remove it from reach.agents, or ask its team to list {w} again"
                ));
            }
        }
        None
    }

    fn decision(&self, c: &Classified, id: &Id) -> Outcome {
        match c.change {
            Change::DecisionOpened { .. } if self.tenirs() => allowed("Tenir opens decisions"),
            Change::DecisionOpened { .. } => refused("only Tenir opens decisions"),
            Change::DecisionWithdrawn { .. } if self.tenirs() => {
                allowed("Tenir withdraws a decision whose cause has gone")
            }
            Change::DecisionWithdrawn { .. } => {
                refused("only Tenir withdraws a decision; its crew answers it instead")
            }
            Change::DecisionAnswered { .. } => {
                if self.tenirs() {
                    return refused("Tenir does not answer decisions: the crew that owns one does");
                }
                let Some(decision) = self.head.decisions.get(id) else {
                    return refused("the decision is not in the head revision");
                };
                let Some(charter) = self.base.charters.get(&decision.cluster) else {
                    return no_charter(&decision.cluster);
                };
                let Some(answer) = &decision.answer else {
                    return refused("the decision has no answer");
                };
                let crew = self.need(
                    decision.owner.clone(),
                    charter,
                    "a decision is answered by the crew that owns it",
                );
                if !crew.members.contains(&answer.by) {
                    return refused(format!(
                        "answered in the name of {}, who is not in {}",
                        answer.by, decision.owner
                    ));
                }
                let signer = Need {
                    crew: decision.owner.clone(),
                    members: vec![answer.by.clone()],
                    why: format!("the answer carries {}'s name", answer.by),
                };
                self.decide(vec![crew, signer], "")
            }
            _ => refused("a decision can only be answered, and only once"),
        }
    }

    /// The outcome for a change that Tenir makes under the charter's
    /// authority table. `owner` is the crew to ask for workload classes.
    fn by_authority(
        &self,
        charter: &Charter,
        class: ChangeClass,
        undo: UndoKind,
        owner: Option<&Crew>,
    ) -> Outcome {
        let mut needs = Vec::new();
        if let Some(outcome) = self.authority_need(charter, class, undo, owner, &mut needs) {
            return outcome;
        }
        let alone = match class.authority_class() {
            Some(ac) => format!("authority.{ac} is alone"),
            None => "allowed".to_owned(),
        };
        self.decide(needs, &alone)
    }

    /// Adds the approval that the authority table asks for. Returns the
    /// outcome when the table refuses the change.
    fn authority_need(
        &self,
        charter: &Charter,
        class: ChangeClass,
        undo: UndoKind,
        owner: Option<&Crew>,
        needs: &mut Vec<Need>,
    ) -> Option<Outcome> {
        let Some(ac) = class.authority_class() else {
            if let Some(owner) = owner {
                needs.push(self.need(
                    owner.clone(),
                    charter,
                    "a new version of a workload is its owner's to accept",
                ));
            }
            return None;
        };
        let asked = match (class, owner) {
            (ChangeClass::WorkloadSameVersion | ChangeClass::WorkloadNewVersion, Some(owner)) => {
                owner.clone()
            }
            _ => Crew::Ops,
        };
        match charter.authority(ac) {
            Authority::Never => Some(refused(format!("authority.{ac} is never"))),
            Authority::Alone if undo == UndoKind::None => {
                needs.push(self.need(
                    Crew::Ops,
                    charter,
                    "it cannot be undone, so it always goes to ops",
                ));
                None
            }
            Authority::Alone => None,
            Authority::Ask => {
                needs.push(self.need(asked, charter, &format!("authority.{ac} is ask")));
                None
            }
        }
    }

    fn need(&self, crew: Crew, charter: &Charter, why: &str) -> Need {
        let members = match &crew {
            Crew::Ops => charter.people.ops.clone(),
            Crew::Team(team) => charter.people.teams.get(team).cloned().unwrap_or_default(),
        };
        Need {
            crew,
            members,
            why: why.to_owned(),
        }
    }

    fn ops_of_all(&self, why: &str) -> Need {
        let members: BTreeSet<Login> = self
            .base
            .charters
            .values()
            .flat_map(|c| c.people.ops.iter().cloned())
            .collect();
        Need {
            crew: Crew::Ops,
            members: members.into_iter().collect(),
            why: why.to_owned(),
        }
    }

    /// Allowed when every need is met by the author or by an approval.
    fn decide(&self, needs: Vec<Need>, alone: &str) -> Outcome {
        let mut met = Vec::new();
        let mut unmet = Vec::new();
        for need in needs {
            match self.met_by(&need.members) {
                Some(by) => met.push(format!("{}: {by}", need.crew)),
                None => unmet.push(Requirement {
                    crew: need.crew.to_string(),
                    members: need.members.iter().map(|m| m.as_str().to_owned()).collect(),
                    why: need.why,
                }),
            }
        }
        if !unmet.is_empty() {
            return Outcome::Needs { from: unmet };
        }
        let why = if met.is_empty() {
            alone.to_owned()
        } else {
            met.join("; ")
        };
        Outcome::Allowed { why }
    }

    /// Whether the author, or an approval from someone other than the author
    /// and the bot, comes from one of `members`. Being the author counts
    /// only when everyone who pushed to the change is one of them too, and
    /// the Git host could say who did.
    fn met_by(&self, members: &[Login]) -> Option<String> {
        let actor = self.request.actor;
        let member = |login: &str| members.iter().any(|m| m.matches(login));
        if !self.tenirs()
            && member(actor)
            && let Some(pushers) = self.request.pushers
            && pushers.iter().all(|p| member(p))
        {
            let others: Vec<&str> = pushers
                .iter()
                .filter(|p| !p.eq_ignore_ascii_case(actor))
                .map(String::as_str)
                .collect();
            return Some(if others.is_empty() {
                format!("{actor} is the author")
            } else {
                format!(
                    "{actor} is the author, with pushes by {}",
                    others.join(", ")
                )
            });
        }
        self.request
            .approvals
            .iter()
            .filter(|a| !a.eq_ignore_ascii_case(actor) && !self.is_bot(a))
            .find(|a| members.iter().any(|m| m.matches(a)))
            .map(|a| format!("approved by {a}"))
    }

    /// Whether the change is judged as Tenir's: the charter's bot opened
    /// it, or pushed to it.
    fn tenirs(&self) -> bool {
        self.is_bot(self.request.actor)
            || self
                .request
                .pushers
                .is_some_and(|pushers| pushers.iter().any(|p| self.is_bot(p)))
    }

    fn is_bot(&self, login: &str) -> bool {
        self.base.charters.values().any(|c| c.is_bot(login))
    }

    fn single_charter(&self) -> Option<&Charter> {
        let mut charters = self.base.charters.values();
        match (charters.next(), charters.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    }

    /// The held cluster whose hold stops a change by Tenir to `subject`.
    fn held_cluster(&self, subject: &Subject) -> Option<Name> {
        let held = |cluster: &Name| {
            self.base
                .charters
                .get(cluster)
                .is_some_and(Charter::is_held)
        };
        let any_held = || {
            self.base
                .charters
                .values()
                .find(|c| c.is_held())
                .map(|c| c.cluster.clone())
        };
        match subject {
            Subject::Charter { cluster }
            | Subject::Changelog { cluster }
            | Subject::Platform { cluster }
            | Subject::PlatformNote { cluster }
            | Subject::Build { cluster }
            | Subject::Generated { cluster }
            | Subject::Patch { cluster } => held(cluster).then(|| cluster.clone()),
            Subject::Decision { id } => {
                let decision = self
                    .head
                    .decisions
                    .get(id)
                    .or_else(|| self.base.decisions.get(id))?;
                held(&decision.cluster).then(|| decision.cluster.clone())
            }
            Subject::Workload { .. }
            | Subject::Gate
            | Subject::Readme
            | Subject::Outside { .. } => any_held(),
        }
    }
}

/// What a workload asks for beyond its team's part of the charter, by class.
fn beyond_charter(
    charter: &Charter,
    me: &WorkloadRef,
    workload: &Workload,
    others: &[&Workload],
) -> Vec<(ChangeClass, String)> {
    let team = &me.team;
    let mut out = Vec::new();
    if !charter.people.teams.contains_key(team) {
        out.push((
            ChangeClass::Team,
            format!("{team} is not a team in the charter"),
        ));
    }
    let reach = charter.reach.get(team);
    let mut beyond = Vec::new();
    if let Some(model) = &workload.reach.model
        && !reach.is_some_and(|r| r.credentials.contains(model))
    {
        beyond.push(format!("credential {model}"));
    }
    for host in &workload.reach.hosts {
        if !reach.is_some_and(|r| r.hosts.contains(host)) {
            beyond.push(format!("host {host}"));
        }
    }
    for repo in &workload.reach.repositories {
        if !reach.is_some_and(|r| r.hosts.iter().any(|h| h.as_str() == repo.host())) {
            beyond.push(format!("repository {repo}"));
        }
    }
    if !beyond.is_empty() {
        out.push((
            ChangeClass::Reach,
            format!("beyond {team}'s reach: {}", beyond.join(", ")),
        ));
    }
    if let Some(serve) = &workload.serve {
        let outside: Vec<String> = serve
            .callers
            .iter()
            .filter(|c| !charter.lets_call(team, c))
            .map(Caller::to_string)
            .collect();
        if !outside.is_empty() {
            out.push((
                ChangeClass::Reach,
                format!(
                    "callers beyond what the charter lets call {team}'s agents: {}",
                    outside.join(", ")
                ),
            ));
        }
    }
    // The charter from the caller's side too: an agent that lists this
    // workload as a caller was approved on its own team's terms, and the
    // charter may name fewer callers now.
    let caller = Caller::Workload(me.clone());
    let uncalled: Vec<String> = workload
        .reach
        .agents
        .iter()
        .filter(|agent| !charter.lets_call(&agent.team, &caller))
        .map(ToString::to_string)
        .collect();
    if !uncalled.is_empty() {
        out.push((
            ChangeClass::Reach,
            format!(
                "reaches agents that the charter does not let it call: {}",
                uncalled.join(", ")
            ),
        ));
    }
    if let Some(a) = &workload.allocation {
        match charter.team_allocation(team) {
            None => out.push((ChangeClass::Allocation, format!("{team} has no allocation"))),
            Some(share) => {
                // An agent's `atOnce` counts sessions, which are not runs: the
                // charter's limit on runs at once counts a team's runs, and
                // only a task is one (design 19.8).
                let agent = workload.is_agent();
                let runs = u128::from(a.at_once);
                if a.cpu.millis() * runs > share.cpu.millis()
                    || a.memory.millis() * runs > share.memory.millis()
                    || (!agent && a.at_once > share.at_once)
                {
                    out.push((
                        ChangeClass::Allocation,
                        format!(
                            "{} {} of {} CPU and {} exceed {team}'s allocation of {} CPU, {}{}",
                            a.at_once,
                            if agent { "sessions" } else { "runs" },
                            a.cpu,
                            a.memory,
                            share.cpu,
                            share.memory,
                            if agent {
                                String::new()
                            } else {
                                format!(" and {} runs at once", share.at_once)
                            }
                        ),
                    ));
                } else {
                    // Next to the team's other workloads, at their runs at once.
                    let held = |f: fn(&tenir_record::workload::WorkloadAllocation) -> u128| {
                        others
                            .iter()
                            .filter_map(|o| o.allocation.as_ref())
                            .map(|o| f(o) * u128::from(o.at_once))
                            .sum::<u128>()
                    };
                    let cpu = held(|o| o.cpu.millis()) + a.cpu.millis() * runs;
                    let memory = held(|o| o.memory.millis()) + a.memory.millis() * runs;
                    // Summed in 64 bits: each is a u32, and a team may hold
                    // many that are large.
                    // Only tasks count as runs at once.
                    let at_once: u64 = others
                        .iter()
                        .filter(|o| !o.is_agent())
                        .filter_map(|o| o.allocation.as_ref())
                        .map(|o| u64::from(o.at_once))
                        .sum::<u64>()
                        + if agent { 0 } else { u64::from(a.at_once) };
                    if cpu > share.cpu.millis()
                        || memory > share.memory.millis()
                        || at_once > u64::from(share.at_once)
                    {
                        let mib = |m: u128| m / 1000 / (1 << 20);
                        out.push((
                            ChangeClass::Allocation,
                            format!(
                                "with {team}'s other workloads it takes {}m CPU, {}Mi{}, beyond {team}'s allocation of {} CPU, {}{}",
                                cpu,
                                mib(memory),
                                // An agent's `atOnce` counts sessions, which
                                // are no runs: only tasks count here.
                                if agent {
                                    String::new()
                                } else {
                                    format!(" and {at_once} runs at once")
                                },
                                share.cpu,
                                share.memory,
                                if agent {
                                    String::new()
                                } else {
                                    format!(" and {} runs at once", share.at_once)
                                }
                            ),
                        ));
                    }
                }
            }
        }
    }
    if let Some(serve) = &workload.serve
        && let Some(cap) = charter.team_allocation(team).and_then(|a| a.sessions)
    {
        let alone = serve.sessions_max();
        let beside: u64 = others
            .iter()
            .filter_map(|o| o.serve.as_ref())
            .map(|s| u64::from(s.sessions_max()))
            .sum();
        if u64::from(alone) > u64::from(cap) {
            out.push((
                ChangeClass::Allocation,
                format!("sessions.max {alone} is beyond {team}'s cap of {cap} sessions"),
            ));
        } else if u64::from(alone) + beside > u64::from(cap) {
            out.push((
                ChangeClass::Allocation,
                format!(
                    "with {team}'s other agents it allows {} sessions, beyond {team}'s cap of {cap}",
                    u64::from(alone) + beside
                ),
            ));
        }
    }
    out
}

/// The rules of an accepted agent that read the charter, each with a name
/// that stays the same when the charter changes and the reason it breaks. An
/// empty list: the charter keeps them all.
fn agent_charter_rules(
    charter: &Charter,
    w: &WorkloadRef,
    workload: &Workload,
    others: &[&Workload],
) -> Vec<(&'static str, String)> {
    let mut rules = Vec::new();
    if !charter.allows(workload.workload_type, Sandbox::Gvisor) {
        rules.push((
            "allowed",
            format!(
                "the charter of {} does not allow agents in gVisor sandboxes",
                charter.cluster
            ),
        ));
    }
    if let Some(model) = &workload.reach.model
        && !charter.credentials.contains_key(model)
    {
        rules.push((
            "credential",
            format!("reach.model names {model}, which the charter's credentials do not define"),
        ));
    }
    if let Some(why) = agent_render_limits(w, workload, charter) {
        rules.push(("render", why));
    }
    let share: Vec<String> = beyond_charter(charter, w, workload, others)
        .into_iter()
        .filter(|(class, _)| *class == ChangeClass::Allocation)
        .map(|(_, why)| why)
        .collect();
    if !share.is_empty() {
        rules.push(("allocation", share.join("; ")));
    }
    rules
}

fn article(kind: &str) -> String {
    let an = kind.starts_with(['a', 'e', 'i', 'o', 'u']);
    format!("{} {kind}", if an { "an" } else { "a" })
}

/// What an agent's file could not hold, which the renderer would refuse after
/// the gate accepted it: each limit comes from the constant that the record's
/// own checks of the template hold it to, so that the gate and the render
/// refuse the same agents. A task is not judged here.
fn agent_render_limits(w: &WorkloadRef, workload: &Workload, charter: &Charter) -> Option<String> {
    if !workload.is_agent() {
        return None;
    }
    if let Some(allocation) = &workload.allocation {
        if let Err(why) = memory_bytes(&allocation.memory) {
            return Some(format!("allocation.memory: {why}"));
        }
        if let Err(why) = cpu_millicores(&allocation.cpu) {
            return Some(format!("allocation.cpu: {why}"));
        }
    }
    let team = w.team.as_str();
    if team.len() > TEAM_NAME_MAX {
        return Some(format!(
            "the team's name has {} characters, and its namespace tenir-runs-<team> must stay within the 63 that a Kubernetes name allows: a team's name is at most {TEAM_NAME_MAX} characters",
            team.len()
        ));
    }
    let image = workload.image.as_str();
    if image.len() > IMAGE_CHARS_MAX {
        return Some(format!(
            "the image reference has {} characters, and Agent Substrate's API accepts at most {IMAGE_CHARS_MAX}",
            image.len()
        ));
    }
    if let Some(ready) = workload.serve.as_ref().and_then(|s| s.ready.as_ref())
        && ready.as_str().len() > READY_PATH_CHARS_MAX
    {
        return Some(format!(
            "serve.ready has {} characters, and the wakeup probe's path is at most {READY_PATH_CHARS_MAX} in Agent Substrate's API",
            ready.as_str().len()
        ));
    }
    let kept = workload.kept_files().len();
    if kept > KEPT_DIRS_MAX {
        return Some(format!(
            "keep.files has {kept} directories, and a template has at most {VOLUMES_MAX} volumes, one of them Substrate's trust bundle: keep at most {KEPT_DIRS_MAX}"
        ));
    }
    // The model's host is a rule of its own, as the renderer builds them.
    let credential = workload
        .reach
        .model
        .as_ref()
        .and_then(|m| charter.credentials.get(m));
    if let Some(variable) = credential.and_then(|c| c.env.as_deref()) {
        if variable == ENV_PORT || variable == ENV_CERT_FILE {
            return Some(format!(
                "the model's credential reads its key from {variable}, which the platform sets for every agent: name another variable in the charter's credential, or reach another model"
            ));
        }
        if variable.len() > ENV_NAME_CHARS_MAX {
            return Some(format!(
                "the model's credential names a variable of {} characters, and an agent's template holds a variable name of at most {ENV_NAME_CHARS_MAX}: name a shorter variable in the charter's credential, or reach another model",
                variable.len()
            ));
        }
    }
    let injected = credential.map(|c| c.host.as_str());
    let hosts: BTreeSet<&str> = workload
        .reach
        .hosts
        .iter()
        .map(|h| h.as_str())
        .filter(|h| Some(*h) != injected)
        .collect();
    let names = rule_hostnames(hosts.iter().copied()).len();
    if names > HOSTNAMES_MAX {
        return Some(format!(
            "reach.hosts makes {names} host names once each .svc host is listed with its .cluster.local name, and one rule of Agent Substrate's egress policy holds at most {HOSTNAMES_MAX}"
        ));
    }
    None
}

fn same_files(a: &[tenir_record::agent::KeptDir], b: &[tenir_record::agent::KeptDir]) -> bool {
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

fn listed(files: &[tenir_record::agent::KeptDir]) -> String {
    if files.is_empty() {
        "no files".to_owned()
    } else {
        files
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn allowed(why: impl Into<String>) -> Outcome {
    Outcome::Allowed { why: why.into() }
}

fn refused(why: impl Into<String>) -> Outcome {
    Outcome::Refused { why: why.into() }
}

fn no_charter(cluster: &Name) -> Outcome {
    refused(format!(
        "the base revision has no charter for cluster {cluster}"
    ))
}
