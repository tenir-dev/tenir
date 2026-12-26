// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The rules of the gate (`docs/security-model.md`), applied to each change with the charter of the base
//! revision, the change's author, who pushed to it and its approvals.

use std::collections::{BTreeMap, BTreeSet};

use tenir_record::actor::{WORKLOAD_NAME_MAX_FOR_RUNS, tenir_atespace};
use tenir_record::agent::egress::{HOSTNAMES_MAX, rule_hostnames};
use tenir_record::agent::template::{
    ENV_CERT_FILE, ENV_NAME_CHARS_MAX, ENV_PORT, IMAGE_CHARS_MAX, KEPT_DIRS_MAX,
    READY_PATH_CHARS_MAX, VOLUMES_MAX, cpu_millicores, memory_bytes,
};
use tenir_record::agent::{
    AGENT_NAME_MAX, ANSWER_LIMIT_SECONDS, Caller, RESUME_LIMIT_SECONDS, TASK_TEMPLATE_END,
    TEAM_NAME_MAX,
};
use tenir_record::charter::{Authority, Charter, Sandbox, WorkloadType};
use tenir_record::decision::{Crew, Decision};
use tenir_record::snapshot::{RecordError, Snapshot};
use tenir_record::values::{Date, ImageRef, Login, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{ChangeClass, Id, Name, UndoKind};

use crate::change::{Change, changes};
use crate::classify::{Classified, PackIndex, Subject, classify};
use crate::report::{Outcome, Report, Requirement, RevisionError, Verdict};

/// What the gate adds to each approval it asks for in a pull request of
/// Tenir's that someone else opened or pushed to, before their names, so that
/// who approves it reads that they approve what others did there too.
pub const NOT_TENIRS_ALONE: &str = "the pull request is not Tenir's alone";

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
    /// known. When the charter's bot is among them, the change is judged as
    /// Tenir's, and when anyone else may be too, as theirs as well.
    pub pushers: Option<&'a [String]>,
    pub approvals: &'a [String],
    pub rendered: bool,
    pub now: tenir_record::values::Timestamp,
}

/// One of the commits that, one after the other, made the base into the
/// head, and who brought it.
#[derive(Debug, Clone, Copy)]
pub struct Step<'a> {
    pub request: Request<'a>,
    /// The paths it changed, but for those that a later step put back as the
    /// base has them.
    pub paths: &'a BTreeSet<String>,
    /// The decisions that it and another step changed, as it left them, and
    /// `None` for one it removed. One that does not read is not here.
    pub decisions: &'a BTreeMap<Id, Option<Decision>>,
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
    verdict_of_steps(base, head, request, &[], packs)
}

/// The verdict on the change from `base` to `head` that `steps` made, oldest
/// first, the last of them the commit `request` is about; no steps when that
/// commit made all of it.
///
/// Who brought the last commit does not thereby bring what came before it.
/// A person does vouch for main as they leave it: what they may change as its
/// author passes whoever wrote it first. Tenir vouches for its own steps
/// alone, and so does an approval, since it was given for what the last
/// commit shows. What else is there passes when each of those who brought a
/// part of it may make the whole of that change, by their own request.
pub fn verdict_of_steps(
    base: Revision<'_>,
    head: Revision<'_>,
    request: Request<'_>,
    steps: &[Step<'_>],
    packs: &dyn PackIndex,
) -> Report {
    judged(base, head, request, steps, packs, &[])
}

/// [`verdict_as_if_served`], for models alone.
#[doc(hidden)]
pub fn verdict_as_if_models_were_served(
    base: Revision<'_>,
    head: Revision<'_>,
    request: Request<'_>,
    packs: &dyn PackIndex,
) -> Report {
    verdict_as_if_served(base, head, request, packs, &[WorkloadType::Model])
}

/// The verdict that [`verdict`] will give once something runs the types in
/// `served`: all of it but the refusals of [`crate::models`] for a model and
/// of [`crate::services`] for a service. It is for the tests of the rules
/// about these types alone. No command, no setting and no field of the record
/// leads here, and `tenir verify` runs the same cases and refuses every one
/// of them.
#[doc(hidden)]
pub fn verdict_as_if_served(
    base: Revision<'_>,
    head: Revision<'_>,
    request: Request<'_>,
    packs: &dyn PackIndex,
    served: &[WorkloadType],
) -> Report {
    judged(base, head, request, &[], packs, served)
}

fn judged(
    base: Revision<'_>,
    head: Revision<'_>,
    request: Request<'_>,
    steps: &[Step<'_>],
    packs: &dyn PackIndex,
    served: &[WorkloadType],
) -> Report {
    let changes = classify(&changes(base.snapshot, head.snapshot), packs);
    // A head that asks for a type that nothing runs yet is refused, before
    // anything else is said of it.
    let mut errors = Vec::new();
    if !served.contains(&WorkloadType::Model) {
        errors.extend(crate::models::refusals(head.snapshot));
    }
    if !served.contains(&WorkloadType::Service) {
        errors.extend(crate::services::refusals(head.snapshot));
    }
    errors.extend(head.errors.iter().cloned());
    let head = Revision {
        errors: &errors,
        ..head
    };
    let judge = Judge {
        base: base.snapshot,
        head: head.snapshot,
        changes: &changes,
        steps,
        step: steps.last(),
        request,
        as_others: false,
    };
    let verdicts: Vec<Verdict> = changes
        .iter()
        .map(|c| Verdict {
            change: c.change.to_string(),
            class: c.class,
            undo: c.undo,
            outcome: judge.judge_steps(c),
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

#[derive(Clone, Copy)]
struct Judge<'a> {
    base: &'a Snapshot,
    head: &'a Snapshot,
    /// All that differs between the two.
    changes: &'a [Classified],
    /// The commits that made it, where more than one may have, and the one of
    /// them that `request` is about.
    steps: &'a [Step<'a>],
    step: Option<&'a Step<'a>>,
    request: Request<'a>,
    /// Whether a pull request of Tenir's is judged as if the others who had
    /// a hand in it had made all of it.
    as_others: bool,
}

impl Judge<'_> {
    /// What the pull request changes beside `back`, the change that takes the
    /// callers of a model back. Tenir merges that one while others wait, so
    /// it holds only what tells of it: the model's changelog entry, the questions
    /// about it that it opens or withdraws, and the generated files. What another
    /// commit brought to main is judged for itself, and is not held against it.
    fn beside_the_way_back(&self, back: &Change) -> Vec<String> {
        let Change::ModelTakenBack {
            cluster, workload, ..
        } = back
        else {
            return Vec::new();
        };
        let tells = |c: &Change| match c {
            Change::ChangelogAdded { cluster: of, entry } => {
                let entry = self.head.changelog.get(&(of.clone(), entry.clone()));
                of == cluster && entry.is_some_and(|e| e.workloads == [workload.clone()])
            }
            Change::DecisionOpened { id } | Change::DecisionWithdrawn { id } => {
                let asked = self.head.decisions.get(id);
                asked.is_some_and(|d| d.cluster == *cluster && d.about.as_ref() == Some(workload))
            }
            Change::Generated { .. } => true,
            _ => false,
        };
        let others = self.changes.iter().filter(|c| c.change != *back);
        others
            .filter(|c| !tells(&c.change) && self.is_of_its_step(c))
            .map(|c| c.change.to_string())
            .collect()
    }

    /// Whether the commit that is judged made `c`, or nobody knows which did.
    fn is_of_its_step(&self, c: &Classified) -> bool {
        let made = |step: &Step<'_>| step.paths.iter().any(|path| c.is_at(path));
        self.step.is_none_or(made) || !self.steps.iter().any(made)
    }

    /// The outcome of a change that the steps made: see [`verdict_of_steps`].
    fn judge_steps(&self, c: &Classified) -> Outcome {
        let steps = self.steps;
        let made_by: Vec<&Step<'_>> = steps
            .iter()
            .filter(|step| step.paths.iter().any(|path| c.is_at(path)))
            .collect();
        let by_the_last_alone = match (steps.last(), &made_by[..]) {
            (None, _) => true,
            (Some(last), [only]) => std::ptr::eq(last, *only),
            _ => false,
        };
        if by_the_last_alone {
            return self.judge(c);
        }
        let as_author = Judge {
            request: Request {
                approvals: &[],
                ..self.request
            },
            ..*self
        }
        .judge(c);
        if !self.tenirs() && matches!(as_author, Outcome::Allowed { .. }) {
            return as_author;
        }
        let mut whys: Vec<String> = Vec::new();
        let mut not_allowed = None;
        for step in &made_by {
            let judge = Judge {
                request: step.request,
                step: Some(step),
                ..*self
            };
            match judge.judge(c) {
                Outcome::Allowed { why } if whys.contains(&why) => {}
                Outcome::Allowed { why } => whys.push(why),
                outcome => not_allowed = not_allowed.or(Some(outcome)),
            }
        }
        if not_allowed.is_none() && !whys.is_empty() {
            return allowed(whys.join("; "));
        }
        if let Subject::Decision { id } = &c.subject
            && self.each_step_of_a_decision(id, &made_by)
        {
            return allowed("each who wrote in the decision may write what they wrote");
        }
        if !self.tenirs() {
            return as_author;
        }
        not_allowed.unwrap_or_else(|| {
            refused("it is not of Tenir's own commit, and nobody is known who brought it")
        })
    }

    /// Whether each of `steps` did to the decision `id` what its own request
    /// allows, from the base's to the head's: Tenir opened it, say, and its
    /// crew answered it. People and authority are the base charter's
    /// throughout.
    fn each_step_of_a_decision(&self, id: &Id, steps: &[&Step<'_>]) -> bool {
        let with = |decision: &Option<Decision>| Snapshot {
            charters: self.base.charters.clone(),
            decisions: decision
                .iter()
                .map(|decision| (id.clone(), decision.clone()))
                .collect(),
            ..Snapshot::default()
        };
        let mut was = self.base.decisions.get(id).cloned();
        for step in steps {
            let Some(is) = step.decisions.get(id) else {
                return false;
            };
            let (base, head) = (with(&was), with(is));
            let judge = Judge {
                base: &base,
                head: &head,
                changes: &[],
                steps: &[],
                step: None,
                request: step.request,
                as_others: false,
            };
            let may = changes(&base, &head).into_iter().all(|change| {
                let change = Classified {
                    change,
                    subject: Subject::Decision { id: id.clone() },
                    class: None,
                    undo: None,
                };
                matches!(judge.judge(&change), Outcome::Allowed { .. })
            });
            if !may {
                return false;
            }
            was.clone_from(is);
        }
        was.as_ref() == self.head.decisions.get(id)
    }

    /// The outcome of a change that one request made. Who pushed is known,
    /// and not what each of them changed. So once someone else had a hand in
    /// a pull request of Tenir's, or may have, a change there passes only
    /// when it would as Tenir's and as theirs.
    fn judge(&self, c: &Classified) -> Outcome {
        let as_tenirs = self.judge_as_one(c);
        // Nobody has a say in what a generated file holds.
        let is_settled = matches!(as_tenirs, Outcome::Refused { .. })
            || (self.request.rendered && matches!(c.subject, Subject::Generated { .. }));
        if !self.tenirs() || is_settled {
            return as_tenirs;
        }
        let who = match self.others() {
            Some(others) if others.is_empty() => return as_tenirs,
            Some(others) => others.join(", "),
            None => "who pushed is not known".to_owned(),
        };
        let mut outcome = both(as_tenirs, self.judge_as_theirs(c));
        if let Outcome::Needs { from } = &mut outcome {
            for need in from {
                need.why = format!("{}, and {NOT_TENIRS_ALONE} ({who})", need.why);
            }
        }
        outcome
    }

    /// The outcome of a change of a pull request of Tenir's, as if the others
    /// who had a hand in it had made it. What only Tenir may write, nobody
    /// can have approved as theirs, so ops approve that it is there.
    fn judge_as_theirs(&self, c: &Classified) -> Outcome {
        let as_theirs = Judge {
            as_others: true,
            ..*self
        }
        .judge_as_one(c);
        let Outcome::Refused { .. } = as_theirs else {
            return as_theirs;
        };
        let why = "only Tenir writes this";
        let charter = self
            .cluster_of(&c.subject)
            .and_then(|cluster| self.base.charters.get(cluster));
        let ops = match charter {
            Some(charter) => self.need(Crew::Ops, charter, why),
            None => self.ops_of_all(why),
        };
        self.decide(vec![ops], "")
    }

    fn judge_as_one(&self, c: &Classified) -> Outcome {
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
            Subject::Changelog { .. } => match &c.change {
                Change::ChangelogAdded { .. } | Change::ChangelogGrew { .. } if self.tenirs() => {
                    allowed("Tenir writes the changelog")
                }
                Change::ChangelogAdded { .. } | Change::ChangelogGrew { .. } => {
                    refused("only Tenir writes the changelog")
                }
                Change::ChangelogRemoved { cluster, entry } => {
                    self.take_back_decline(cluster, entry)
                }
                _ => refused(
                    "the changelog only grows: an entry is never rewritten, and only a declined one is removed, by ops",
                ),
            },
            Subject::PlatformNote { .. }
                if self.tenirs()
                    && matches!(&c.change, Change::RetiredModelNoted { cluster, workload, .. }
                        if self.retires_later(cluster, workload)) =>
            {
                refused(
                    "the model was not retired yet on the day that its note gives: with that day, the note would stay longer than the 30 days it is for",
                )
            }
            Subject::PlatformNote { .. }
                if self.tenirs()
                    && matches!(&c.change, Change::FormerCallerNoted { cluster, workload, caller, .. }
                        if self.dropped_later(cluster, workload, caller)) =>
            {
                refused(
                    "the caller was not dropped yet on the day that its note gives: with that day, the note would stay longer than the 30 days it is for",
                )
            }
            Subject::PlatformNote { .. }
                if self.tenirs()
                    && matches!(&c.change, Change::ModelTakenBack { .. })
                    && !self.beside_the_way_back(&c.change).is_empty() =>
            {
                refused(format!(
                    "the change that takes the callers of a model back holds nothing but what tells of it, since it does not wait behind the changes that are open, and this one has more: {}",
                    self.beside_the_way_back(&c.change).join("; ")
                ))
            }
            Subject::PlatformNote { .. } if self.tenirs() => {
                allowed("Tenir's own notes in platform.yaml")
            }
            Subject::PlatformNote { .. }
                if matches!(c.change, Change::RetiredModelNoted { .. }) =>
            {
                refused(
                    "Tenir writes the note of a retired model, by which its former callers read that it is gone, and drops it by itself. Nobody can call a model by it: a caller is added under serve.callers of a model's own file",
                )
            }
            Subject::PlatformNote { .. }
                if matches!(c.change, Change::FormerCallerNoted { .. }) =>
            {
                refused(
                    "Tenir writes the note of a caller that a model dropped, by which it reads that it may not call the model, and drops it by itself. Nobody can call a model by it: a caller is added under serve.callers of a model's own file",
                )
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
                let mut needs = Vec::new();
                if let Some(outcome) = self.authority_need(charter, class, undo, None, &mut needs) {
                    return outcome;
                }
                // No setting of the table pays for a proof.
                needs.extend(
                    crate::model::proof_without_budget(charter, self.base, self.head, &c.change)
                        .map(|why| self.need(Crew::Ops, charter, &why)),
                );
                // Nor does any allow what only the volume's class can.
                needs.extend(
                    crate::model::volume_grows(charter, self.base, self.head, &c.change)
                        .map(|why| self.need(Crew::Ops, charter, &why)),
                );
                let alone = match class.authority_class() {
                    Some(ac) => format!("authority.{ac} is alone"),
                    None => "allowed".to_owned(),
                };
                self.decide(needs, &alone)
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
        // agents whose file the new charter could no longer render.
        if let Change::CharterChanged { .. } = c.change {
            let broken = self.agents_broken(cluster);
            if !broken.is_empty() {
                return refused(format!(
                    "the change would leave {} accepted agent{} that Tenir could no longer render: {}. Ops can keep the charter's value as it is, or change it so that the agent{} still render{}",
                    broken.len(),
                    if broken.len() == 1 { "" } else { "s" },
                    broken.join(". "),
                    if broken.len() == 1 { "" } else { "s" },
                    if broken.len() == 1 { "s" } else { "" },
                ));
            }
            // They hold GPUs by what the charter says, so ops do not take
            // that away under them by mistake.
            let broken = crate::model::broken_by_charter(self.base, self.head, cluster);
            // Nor does the cluster change the volumes of the models' files.
            let volumes = crate::model::volumes_broken(self.base, self.head, cluster);
            // Nor has a copy room for more than its memory.
            let tiers = crate::model::tiers_broken(self.base, self.head, cluster);
            let why: Vec<String> = broken.into_iter().chain(volumes).chain(tiers).collect();
            if !why.is_empty() {
                return refused(why.join(". "));
            }
        }
        if let Change::CharterRemoved { .. } = c.change
            && let Some(why) = crate::model::charter_needed(self.base, self.head, cluster)
        {
            return refused(why);
        }
        let Some(charter) = self.base.charters.get(cluster) else {
            return no_charter(cluster);
        };
        // What ops read, whether one of them approves the change or made it.
        let mut kept = crate::model::callers_kept(self.base, self.head, cluster);
        kept.extend(crate::model::moved_by_charter(
            self.base, self.head, cluster,
        ));
        let with_kept = |why: String| [&[why], kept.as_slice()].concat().join("; ");
        let why = with_kept("only ops change the charter".to_owned());
        match self.decide(vec![self.need(Crew::Ops, charter, &why)], "") {
            Outcome::Allowed { why } => allowed(with_kept(why)),
            outcome => outcome,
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

    /// Whether the head's note of the retired model `w` gives a day that is
    /// still to come.
    fn retires_later(&self, cluster: &Name, w: &WorkloadRef) -> bool {
        self.head
            .platforms
            .get(cluster)
            .into_iter()
            .flat_map(|p| &p.retired_models)
            .any(|r| &r.workload() == w && self.is_to_come(&r.retired))
    }

    /// The same of its note of `caller`, which the model `w` dropped.
    fn dropped_later(&self, cluster: &Name, w: &WorkloadRef, caller: &Caller) -> bool {
        self.head
            .platforms
            .get(cluster)
            .into_iter()
            .flat_map(|p| &p.former_callers)
            .any(|f| &f.workload() == w && &f.caller == caller && self.is_to_come(&f.dropped))
    }

    /// Whether `day` is still to come. The clocks of Tenir and of the gate may
    /// differ by some minutes at midnight, so tomorrow is let through.
    fn is_to_come(&self, day: &Date) -> bool {
        let tomorrow = self.request.now.as_jiff() + std::time::Duration::from_secs(24 * 60 * 60);
        day.as_str() > tomorrow.strftime("%Y-%m-%d").to_string().as_str()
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
        let sandbox = kind.sandbox();
        if !charter.allows(kind, sandbox) {
            let cluster = &charter.cluster;
            return refused(match sandbox {
                Sandbox::Gvisor => {
                    format!("the charter of {cluster} does not allow {kind}s in gVisor sandboxes")
                }
                // A team that asks for a model reads what ops have to write.
                Sandbox::None => format!(
                    "the charter of {cluster} does not allow {kind}s: ask ops to add {{ type: {kind}, sandbox: {} }} to mayRun in charter/{cluster}.yaml, in a pull request of its own",
                    sandbox.as_str()
                ),
            });
        }
        // Before what it still needs: a name that no draft mends.
        if kind.has_sessions() && w.name.as_str().contains("--") {
            return refused(format!(
                "an agent's name may not contain \"--\": its actors are named after it, as <agent>--<hash> ({w})"
            ));
        }
        if kind.has_sessions() && w.name.as_str().ends_with(TASK_TEMPLATE_END) {
            return refused(format!(
                "an agent's name may not end in \"{TASK_TEMPLATE_END}\": a task's template in the same atespace is named that way, and the session driver would take it for the agent's ({w})"
            ));
        }
        // A name that no draft mends either: the team's.
        if let Some(holds) = tenir_atespace(w.team.as_str()).filter(|_| kind.has_sessions()) {
            return refused(format!(
                "team {team} may not have an agent: a team that has agents gets an Agent Substrate atespace named after it, which its session driver edits, and {team} is an atespace Tenir names itself, {holds}. Ops can give the team another name in the charter",
                team = w.team
            ));
        }
        // The same atespaces from the caller's side: a run or a session of
        // such a team is an actor there, whose token the session driver would
        // read as one of Tenir's own, so it may not call an agent, nor be
        // listed as a caller.
        if let Some(holds) =
            tenir_atespace(w.team.as_str()).filter(|_| !workload.reach.agents.is_empty())
        {
            return refused(format!(
                "team {team} may not reach agents: its runs and sessions are actors of the atespace {team}, which Tenir names itself, {holds}. Ops can give the team another name in the charter",
                team = w.team
            ));
        }
        if let Some(holds) =
            tenir_atespace(w.team.as_str()).filter(|_| !workload.reach.models.is_empty())
        {
            return refused(format!(
                "team {team} may not reach models: its runs and sessions are actors of the atespace {team}, which Tenir names itself, {holds}. Ops can give the team another name in the charter",
                team = w.team
            ));
        }
        // What calls a service is a service's pod, which is in no atespace.
        let mut callers = callers_of(workload)
            .iter()
            .filter(|_| kind != WorkloadType::Service);
        let reserved = callers.find_map(|c| match c {
            Caller::Workload(r) => tenir_atespace(r.team.as_str()).map(|holds| (r, holds)),
            Caller::Pod { .. } | Caller::Namespace(_) => None,
        });
        if let Some((caller, holds)) = reserved {
            let team = &caller.team;
            let why = if kind == WorkloadType::Model {
                format!("Tenir keeps the name {team} for itself, as the place {holds}")
            } else {
                format!(
                    "its runs and sessions are actors of the atespace {team}, which Tenir names itself, {holds}"
                )
            };
            return refused(format!(
                "it lists {caller} among its callers, and team {team} may not call {kind}s: {why}"
            ));
        }
        if kind.has_sessions() && w.name.as_str().len() > AGENT_NAME_MAX {
            return refused(format!(
                "an agent's name is at most {AGENT_NAME_MAX} characters, so that its template and actors, named <agent>-<hash> and <agent>--<hash>, stay within the 63 that a Kubernetes name allows ({w} has {})",
                w.name.as_str().len()
            ));
        }
        // Before what it still needs: files that would not stay there.
        let source = workload.model.as_ref().map(|m| &m.source);
        if let Some(why) = source.and_then(crate::model::from_a_volume_of_tenir) {
            return refused(format!(
                "model.source {why}. Its team writes the hf:// source that they came from in workloads/{w}/workload.yaml instead, or keeps files of its own in a volume with another name"
            ));
        }
        let missing = workload.missing(dir.scenarios.len());
        if !missing.is_empty() {
            let how = workload.model.as_ref().map_or_else(String::new, |model| {
                crate::model::how_to_complete(w, model, charter)
            });
            return refused(format!(
                "not ready to accept: it still needs {}{how}",
                missing.join(", ")
            ));
        }
        // An agent's image reaches the charter's registry by Tenir's stage
        // of a declared image, by its digest: a file that names one from
        // elsewhere was written by hand, and is refused. A charter that
        // names no registry refuses nothing here.
        let brings_image = !matches!(
            &c.change,
            Change::WorkloadChanged { fields, .. } if !fields.iter().any(|f| f == "image")
        );
        let outside = match kind {
            WorkloadType::Agent if brings_image => image_outside_registry(workload, charter),
            WorkloadType::Agent
            | WorkloadType::Task
            | WorkloadType::Model
            | WorkloadType::Service => None,
        };
        if let Some(why) = outside {
            return refused(why);
        }
        let resize = matches!(
            &c.change,
            Change::WorkloadChanged { fields, .. } if fields.iter().all(|f| f == "allocation")
        );
        if let Some(why) = self.misplaced(w, dir, resize) {
            return refused(why);
        }
        if let Some(why) = crate::model::misplaced(charter, self.head, dir) {
            return refused(why);
        }
        // Before ops are asked about the reach: no approval makes an agent's
        // file render when its model's credential is not defined.
        if let Some(why) = agent_credential_undefined(workload, charter) {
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
        let others: Vec<&Workload> = self
            .head
            .workloads
            .iter()
            .filter(|(other, dir)| {
                other.team == w.team
                    && *other != w
                    && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
            })
            .map(|(_, dir)| &dir.workload)
            .collect();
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

    /// The accepted agents whose file a change of the charter would make
    /// impossible to render, one entry for each agent with all its reasons.
    ///
    /// `agent_file` reads one thing from the charter: the credential of the
    /// agent's model. So the gate refuses only for that: the credential's
    /// variable, its host (which sets the agent's host names) and a
    /// credential the charter no longer defines. A team's allocation, its
    /// cap on sessions, a charter that stops allowing agents and a team
    /// removed from the charter do not touch the file. They are ops' own
    /// document, and the gate does for an agent what it does for a task: the
    /// change goes to ops, and the agent is judged at its own next change.
    ///
    /// Each limit is its own rule, and counts only when the base's charter
    /// kept it: an agent that already broke a limit does not hide a new fault
    /// of another one, and does not hold up every later change of the charter.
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
            if !workload.workload_type.has_sessions()
                || workload.completeness(dir.scenarios.len()) == Completeness::Declared
            {
                continue;
            }
            // The base lists every fault, a knock-on one too: a fault that the
            // base's missing credential only hid is not new when the head
            // defines the credential again.
            let before = agent_charter_faults(base, w, workload, false);
            let new: Vec<String> = agent_charter_faults(head, w, workload, true)
                .into_iter()
                .filter(|(rule, _)| before.iter().all(|(kept, _)| kept != rule))
                .map(|(_, why)| why)
                .collect();
            if !new.is_empty() {
                broken.push(format!("agent {w}: {}", new.join("; ")));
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
    /// keeper's own resize does.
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
        match workload.workload_type {
            WorkloadType::Agent if !workload.reach.repositories.is_empty() => {
                return Some(
                    "an agent names reach.repositories, and the first version checks no repository out for an agent: remove it, or a reach that does nothing misleads"
                        .to_owned(),
                );
            }
            WorkloadType::Task
                if !workload.reach.agents.is_empty()
                    && w.name.as_str().len() > WORKLOAD_NAME_MAX_FOR_RUNS =>
            {
                return Some(format!(
                    "it may reach agents, and its name has {} characters where its runs carry at most {WORKLOAD_NAME_MAX_FOR_RUNS} whole: the actor of a scenario or trial run is named <task>--<suffix> in at most 63, an agent tells the task by the name before the last \"--\", and a name is never cut. Shorten the name, or remove reach.agents",
                    w.name.as_str().len()
                ));
            }
            WorkloadType::Task
                if !workload.reach.models.is_empty()
                    && w.name.as_str().len() > WORKLOAD_NAME_MAX_FOR_RUNS =>
            {
                return Some(format!(
                    "it may reach models, and its name has {} characters where its runs carry at most {WORKLOAD_NAME_MAX_FOR_RUNS} whole: the actor of a scenario run is named <task>--<suffix> in at most 63, the door in front of models tells the task by the name before the last \"--\", and a name is never cut. Shorten the name, or remove reach.models",
                    w.name.as_str().len()
                ));
            }
            WorkloadType::Agent
            | WorkloadType::Task
            | WorkloadType::Model
            | WorkloadType::Service => {}
        }
        if let Some(why) = self.agent_reach(w, workload, resize) {
            return Some(why);
        }
        if let Some(why) = self.model_reach(w, workload, resize) {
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
            && before.workload_type.has_sessions()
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
            if !agent.workload.workload_type.has_sessions() {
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

    /// The models of the platform that the workload reaches, held to the same
    /// as the agents ([`Self::agent_reach`]): each is a model in the record
    /// that lists this workload among its callers, and a `resize` passes.
    fn model_reach(&self, w: &WorkloadRef, workload: &Workload, resize: bool) -> Option<String> {
        if resize {
            return None;
        }
        let me = Caller::Workload(w.clone());
        for named in &workload.reach.models {
            let Some(model) = self.head.workloads.get(named) else {
                let mut platforms = self.head.platforms.values();
                let retired = platforms
                    .find_map(|p| p.retired_models.iter().find(|r| r.workload() == *named));
                let gone = retired.map_or_else(
                    || "which the record does not hold".to_owned(),
                    |r| format!("which was retired on {}", r.retired.as_str()),
                );
                return Some(format!(
                    "it may reach model {named}, {gone}: remove it from reach.models"
                ));
            };
            let Some(serves) = &model.workload.model else {
                return Some(format!(
                    "it may reach {named}, which is not a model: remove it from reach.models"
                ));
            };
            if model.workload.completeness(model.scenarios.len()) == Completeness::Declared {
                return Some(format!(
                    "it may reach model {named}, which is only declared: it is not accepted yet, and its callers are not settled; remove it from reach.models until it is"
                ));
            }
            if !serves.callers.contains(&me) {
                return Some(format!(
                    "it may reach model {named}, which does not list {w} among its callers: workloads/{named}/workload.yaml needs {w} under serve.callers, which its team adds, or remove {named} from reach.models"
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
            Change::DecisionRemoved { .. } => self.take_back_leave(id),
            _ => refused(
                "a decision can only be answered, and only once; the one way back is to remove a decision answered leave",
            ),
        }
    }

    /// Ops take a `leave` back by removing the decision's file: the crew that
    /// owns the decision, never Tenir. Nothing else of a decision is removed.
    fn take_back_leave(&self, id: &Id) -> Outcome {
        let Some(decision) = self.base.decisions.get(id) else {
            return refused("the decision is not in the base revision");
        };
        if !decision
            .answer
            .as_ref()
            .is_some_and(|a| a.option.as_str() == "leave")
        {
            return refused(
                "only a decision answered leave is removed, to take the answer back: an open decision, another answer and a withdrawal stay in the record",
            );
        }
        if self.tenirs() {
            return refused(
                "Tenir does not take an answer back: the crew that owns the decision removes it",
            );
        }
        let Some(charter) = self.base.charters.get(&decision.cluster) else {
            return no_charter(&decision.cluster);
        };
        let crew = self.need(
            decision.owner.clone(),
            charter,
            "a leave is taken back by the crew that owns the decision",
        );
        self.decide(vec![crew], "")
    }

    /// Ops take a decline back by removing the changelog entry, as its own
    /// words tell them to: the rule is the one for answering an ops
    /// decision, ops of the cluster, never Tenir.
    fn take_back_decline(&self, cluster: &Name, entry: &Id) -> Outcome {
        let declined = self
            .base
            .changelog
            .get(&(cluster.clone(), entry.clone()))
            .is_some_and(|e| e.outcome == Some(tenir_record::changelog::Outcome::Declined));
        if !declined {
            return refused(
                "the changelog only grows: only a declined entry is removed, by ops, to take the decline back",
            );
        }
        if self.tenirs() {
            return refused("Tenir does not take a decline back: ops remove the declined entry");
        }
        let Some(charter) = self.base.charters.get(cluster) else {
            return no_charter(cluster);
        };
        let ops = self.need(Crew::Ops, charter, "a decline is taken back by ops");
        self.decide(vec![ops], "")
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
            && let Some(others) = self.others()
            && !others.is_empty()
            && others.iter().all(|by| member(by))
        {
            let pushed: Vec<&str> = others
                .into_iter()
                .filter(|p| !p.eq_ignore_ascii_case(actor))
                .collect();
            return Some(if self.is_bot(actor) {
                format!("pushed by {}", pushed.join(", "))
            } else if pushed.is_empty() {
                format!("{actor} is the author")
            } else {
                format!(
                    "{actor} is the author, with pushes by {}",
                    pushed.join(", ")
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
        let is_tenirs = self.is_bot(self.request.actor)
            || self
                .request
                .pushers
                .is_some_and(|pushers| pushers.iter().any(|p| self.is_bot(p)));
        is_tenirs && !self.as_others
    }

    /// Everyone but the bot who opened the change or pushed to it, when the
    /// Git host could say who pushed.
    fn others(&self) -> Option<Vec<&str>> {
        let pushers = self.request.pushers?.iter().map(String::as_str);
        let mut others: Vec<&str> = Vec::new();
        for login in std::iter::once(self.request.actor).chain(pushers) {
            if !self.is_bot(login) && !others.iter().any(|o| o.eq_ignore_ascii_case(login)) {
                others.push(login);
            }
        }
        Some(others)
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
        match self.cluster_of(subject) {
            Some(cluster) => held(cluster).then(|| cluster.clone()),
            None if matches!(subject, Subject::Decision { .. }) => None,
            None => any_held(),
        }
    }

    /// The cluster whose part of the record `subject` is, if it is of one.
    fn cluster_of<'s>(&'s self, subject: &'s Subject) -> Option<&'s Name> {
        match subject {
            Subject::Charter { cluster }
            | Subject::Changelog { cluster }
            | Subject::Platform { cluster }
            | Subject::PlatformNote { cluster }
            | Subject::Build { cluster }
            | Subject::Generated { cluster }
            | Subject::Patch { cluster } => Some(cluster),
            Subject::Decision { id } => {
                let decisions = [&self.head.decisions, &self.base.decisions];
                let decision = decisions.iter().find_map(|of| of.get(id))?;
                Some(&decision.cluster)
            }
            Subject::Workload { .. }
            | Subject::Gate
            | Subject::Readme
            | Subject::Outside { .. } => None,
        }
    }
}

/// What a change that has to pass in both of two ways still needs.
fn both(one: Outcome, other: Outcome) -> Outcome {
    match (one, other) {
        (refused @ Outcome::Refused { .. }, _) | (_, refused @ Outcome::Refused { .. }) => refused,
        (Outcome::Needs { mut from }, Outcome::Needs { from: more }) => {
            for need in more {
                if !from.iter().any(|asked| asked.crew == need.crew) {
                    from.push(need);
                }
            }
            Outcome::Needs { from }
        }
        (needs @ Outcome::Needs { .. }, _) | (_, needs @ Outcome::Needs { .. }) => needs,
        (Outcome::Allowed { why }, Outcome::Allowed { why: also }) => {
            let same = why == also;
            allowed(if same { why } else { format!("{why}; {also}") })
        }
    }
}

/// Who may call the workload: the callers of an agent or of a model.
fn callers_of(workload: &Workload) -> &[Caller] {
    match (&workload.model, &workload.service, &workload.serve) {
        (Some(model), _, _) => &model.callers,
        (None, Some(service), _) => &service.serve.callers,
        (None, None, Some(serve)) => &serve.callers,
        (None, None, None) => &[],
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
    let outside: Vec<String> = callers_of(workload)
        .iter()
        .filter(|c| !charter.lets_call(team, c))
        .map(Caller::to_string)
        .collect();
    if !outside.is_empty() {
        out.push((
            ChangeClass::Reach,
            format!(
                "callers beyond what the charter lets call {team}'s {}s: {}",
                workload.workload_type,
                outside.join(", ")
            ),
        ));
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
    let uncalled: Vec<String> = workload
        .reach
        .models
        .iter()
        .filter(|model| !charter.lets_call(&model.team, &caller))
        .map(ToString::to_string)
        .collect();
    if !uncalled.is_empty() {
        out.push((
            ChangeClass::Reach,
            format!(
                "reaches models that the charter does not let it call: {}",
                uncalled.join(", ")
            ),
        ));
    }
    if let Some(model) = &workload.model {
        out.extend(crate::model::beyond_share(charter, team, model, others));
    }
    // A model has no allocation of this kind: its CPU and memory come with
    // each GPU, from the charter's `gpus`, and are none of the team's.
    if let Some(a) = &workload.allocation {
        match charter.team_allocation(team) {
            None => out.push((ChangeClass::Allocation, format!("{team} has no allocation"))),
            Some(share) => {
                // An agent's `atOnce` counts sessions, which are not runs: the
                // charter's limit on runs at once counts a team's runs, and
                // only a task is one.
                let counts_runs = workload.workload_type.has_runs();
                let unit = match workload.workload_type {
                    WorkloadType::Task => "runs",
                    WorkloadType::Agent => "sessions",
                    WorkloadType::Model | WorkloadType::Service => "copies",
                };
                let runs = u128::from(a.at_once);
                if a.cpu.millis() * runs > share.cpu.millis()
                    || a.memory.millis() * runs > share.memory.millis()
                    || (counts_runs && a.at_once > share.at_once)
                {
                    out.push((
                        ChangeClass::Allocation,
                        format!(
                            "{} {} of {} CPU and {} exceed {team}'s allocation of {} CPU, {}{}",
                            a.at_once,
                            unit,
                            a.cpu,
                            a.memory,
                            share.cpu,
                            share.memory,
                            if counts_runs {
                                format!(" and {} runs at once", share.at_once)
                            } else {
                                String::new()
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
                        .filter(|o| o.workload_type.has_runs())
                        .filter_map(|o| o.allocation.as_ref())
                        .map(|o| u64::from(o.at_once))
                        .sum::<u64>()
                        + if counts_runs { u64::from(a.at_once) } else { 0 };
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
                                if counts_runs {
                                    format!(" and {at_once} runs at once")
                                } else {
                                    String::new()
                                },
                                share.cpu,
                                share.memory,
                                if counts_runs {
                                    format!(" and {} runs at once", share.at_once)
                                } else {
                                    String::new()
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

/// What the charter makes impossible to render for an accepted agent, each
/// fault with a rule name that stays the same when the charter changes.
/// An empty list: the agent's file renders.
///
/// With `without_knock_on`, a fault that only follows from another is not
/// listed: with no credential defined, the model's host has a rule of its own
/// and the host names grow by it, which is the missing credential's
/// consequence. The base is listed without it, so that a fault the missing
/// credential only hid is not new when the head defines the credential.
fn agent_charter_faults(
    charter: &Charter,
    w: &WorkloadRef,
    workload: &Workload,
    without_knock_on: bool,
) -> Vec<(&'static str, String)> {
    let mut faults = Vec::new();
    if let Some(model) = &workload.reach.model
        && let Err(why) = charter.credential_of(model)
    {
        faults.push(("credential", why));
    }
    let undefined = !faults.is_empty();
    for (rule, why) in agent_render_faults(w, workload, charter) {
        if undefined && without_knock_on && rule == "hostnames" {
            continue;
        }
        if rule == "hostnames" {
            // For a change of the charter the cause is the credential's host,
            // and ops can mend it: say both.
            let names = agent_hostnames(workload, charter);
            let moved = match workload
                .reach
                .model
                .as_ref()
                .and_then(|m| charter.credentials.get(m))
            {
                Some(c) => format!(
                    "the credential's host is now {}, so a host that the agent lists and the credential no longer covers has a rule of its own",
                    c.host
                ),
                None => "the model's credential is not defined, so its host has a rule of its own"
                    .to_owned(),
            };
            faults.push((rule, format!(
                "reach.hosts makes {names} host names once each .svc host is listed with its .cluster.local name, and one rule of Agent Substrate's egress policy holds at most {HOSTNAMES_MAX}: {moved}. Keep the credential's host, or choose one that keeps the count within {HOSTNAMES_MAX}"
            )));
            continue;
        }
        faults.push((rule, why));
    }
    faults
}

/// The words for an agent's image outside the charter's registry, where the
/// charter names one.
fn image_outside_registry(workload: &Workload, charter: &Charter) -> Option<String> {
    let registry = charter.registry()?;
    let under = format!("{}/", registry.wraps().as_str().trim_end_matches('/'));
    let image = workload.image.as_ref()?;
    (!image.as_str().starts_with(&under)).then(|| {
        format!(
            "the agent's image {} is not in the charter's registry, {}: declare the image instead, with tenir declare --agent, and Tenir copies it there by its digest and drafts the agent's file",
            image,
            registry.wraps()
        )
    })
}

/// The words for an agent whose model's credential the charter does not
/// define: its file could not be rendered, and no one's approval mends that.
/// It asks the charter the way the renderer does.
fn agent_credential_undefined(workload: &Workload, charter: &Charter) -> Option<String> {
    if !workload.workload_type.has_sessions() {
        return None;
    }
    let model = workload.reach.model.as_ref()?;
    let why = charter.credential_of(model).err()?;
    Some(format!(
        "{why}, so the agent's file could not be rendered and no approval mends that: reach a model whose credential the charter defines, or ask ops to define {model} in the charter first"
    ))
}

fn article(kind: &str) -> String {
    let an = kind.starts_with(['a', 'e', 'i', 'o', 'u']);
    format!("{} {kind}", if an { "an" } else { "a" })
}

/// What an agent's file could not hold, which the renderer would refuse after
/// the gate accepted it: each limit comes from the constant that the record's
/// own checks of the template hold it to, so that the gate and the render
/// refuse the same agents. A task is not judged here.
fn agent_render_faults(
    w: &WorkloadRef,
    workload: &Workload,
    charter: &Charter,
) -> Vec<(&'static str, String)> {
    let mut faults = Vec::new();
    if !workload.workload_type.has_sessions() {
        return faults;
    }
    if let Some(allocation) = &workload.allocation {
        if let Err(why) = memory_bytes(&allocation.memory) {
            faults.push(("allocation.memory", format!("allocation.memory: {why}")));
        }
        if let Err(why) = cpu_millicores(&allocation.cpu) {
            faults.push(("allocation.cpu", format!("allocation.cpu: {why}")));
        }
    }
    let team = w.team.as_str();
    if team.len() > TEAM_NAME_MAX {
        faults.push(("team-name", format!(
            "the team's name has {} characters, and its namespace tenir-runs-<team> must stay within the 63 that a Kubernetes name allows: a team's name is at most {TEAM_NAME_MAX} characters",
            team.len()
        )));
    }
    if let Some(image) = workload.image.as_ref().map(ImageRef::as_str)
        && image.len() > IMAGE_CHARS_MAX
    {
        faults.push(("image", format!(
            "the image reference has {} characters, and Agent Substrate's API accepts at most {IMAGE_CHARS_MAX}",
            image.len()
        )));
    }
    if let Some(ready) = workload.serve.as_ref().and_then(|s| s.ready.as_ref())
        && ready.as_str().len() > READY_PATH_CHARS_MAX
    {
        faults.push(("ready", format!(
            "serve.ready has {} characters, and the wakeup probe's path is at most {READY_PATH_CHARS_MAX} in Agent Substrate's API",
            ready.as_str().len()
        )));
    }
    let kept = workload.kept_files().len();
    if kept > KEPT_DIRS_MAX {
        faults.push(("keep", format!(
            "keep.files has {kept} directories, and a template has at most {VOLUMES_MAX} volumes, one of them Substrate's trust bundle: keep at most {KEPT_DIRS_MAX}"
        )));
    }
    // The model's host is a rule of its own, as the renderer builds them.
    let credential = workload
        .reach
        .model
        .as_ref()
        .and_then(|m| charter.credentials.get(m));
    if let Some(variable) = credential.and_then(|c| c.env.as_deref()) {
        if variable == ENV_PORT || variable == ENV_CERT_FILE {
            faults.push(("variable-reserved", format!(
                "the model's credential reads its key from {variable}, which the platform sets for every agent: name another variable in the charter's credential, or reach another model"
            )));
        }
        if variable.len() > ENV_NAME_CHARS_MAX {
            faults.push(("variable-length", format!(
                "the model's credential names a variable of {} characters, and an agent's template holds a variable name of at most {ENV_NAME_CHARS_MAX}: name a shorter variable in the charter's credential, or reach another model",
                variable.len()
            )));
        }
    }
    let names = agent_hostnames(workload, charter);
    if names > HOSTNAMES_MAX {
        faults.push(("hostnames", format!(
            "reach.hosts makes {names} host names once each .svc host is listed with its .cluster.local name, and one rule of Agent Substrate's egress policy holds at most {HOSTNAMES_MAX}"
        )));
    }
    faults
}

/// How many host names the agent's own egress rule holds: the model's host
/// has a rule of its own, as the renderer builds them.
fn agent_hostnames(workload: &Workload, charter: &Charter) -> usize {
    let injected = workload
        .reach
        .model
        .as_ref()
        .and_then(|m| charter.credentials.get(m))
        .map(|c| c.host.as_str());
    let hosts: BTreeSet<&str> = workload
        .reach
        .hosts
        .iter()
        .map(|h| h.as_str())
        .filter(|h| Some(*h) != injected)
        .collect();
    rule_hostnames(hosts.iter().copied()).len()
}

/// The first thing an agent's file could not hold, as the workload's own
/// change is judged.
fn agent_render_limits(w: &WorkloadRef, workload: &Workload, charter: &Charter) -> Option<String> {
    agent_render_faults(w, workload, charter)
        .into_iter()
        .next()
        .map(|(_, why)| why)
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

#[cfg(test)]
mod tests {
    use super::*;

    const CHARTER: &str =
        include_str!("../../../fixtures/records/trees/agents-accepted/charter/lab.yaml");
    const DIGEST_BOT: &str = include_str!(
        "../../../fixtures/records/trees/agents-accepted/workloads/growth/digest-bot/workload.yaml"
    );

    fn charter(growth_openai: &str) -> Charter {
        let text = CHARTER.replace(
            "growth-openai: { host: api.openai.com, env: OPENAI_API_KEY }",
            &format!("growth-openai: {growth_openai}"),
        );
        tenir_record::parse::from_yaml(&text).expect("the charter reads")
    }

    fn rules(charter: &Charter) -> Vec<&'static str> {
        let w = WorkloadRef::parse("growth/digest-bot").unwrap();
        let workload: Workload =
            tenir_record::parse::from_yaml(DIGEST_BOT).expect("the workload reads");
        agent_charter_faults(charter, &w, &workload, true)
            .into_iter()
            .map(|(rule, _)| rule)
            .collect()
    }

    /// Where the charter names a registry, an agent's image outside it is
    /// refused with what to do; a charter that names none refuses nothing.
    #[test]
    fn an_agent_s_image_outside_the_charter_s_registry_is_refused_only_where_it_names_one() {
        let mut workload: Workload =
            tenir_record::parse::from_yaml(DIGEST_BOT).expect("the workload reads");
        let mut with = charter("{ host: api.openai.com, env: OPENAI_API_KEY }");
        assert_eq!(image_outside_registry(&workload, &with), None);
        workload.image = Some(
            tenir_record::values::ImageRef::parse(&format!(
                "docker.io/acme/digest-bot@sha256:{}",
                "61".repeat(32)
            ))
            .unwrap(),
        );
        let why = image_outside_registry(&workload, &with).expect("refused");
        assert!(why.contains("declare the image instead"), "{why}");
        with.registry = None;
        with.must_reuse.registry = None;
        assert_eq!(image_outside_registry(&workload, &with), None);
    }

    #[test]
    fn no_fault_in_the_charter_of_the_tree() {
        assert_eq!(
            rules(&charter("{ host: api.openai.com, env: OPENAI_API_KEY }")),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn each_limit_is_its_own_rule_so_an_old_fault_does_not_hide_a_new_one() {
        // The host moves: api.openai.com gets a rule of its own, 257 names.
        let before = rules(&charter("{ host: api.example.net, env: OPENAI_API_KEY }"));
        assert_eq!(before, ["hostnames"]);
        // Then the variable becomes PORT as well: a second rule, which the
        // base's fault does not cover.
        let after = rules(&charter("{ host: api.example.net, env: PORT }"));
        assert_eq!(after, ["variable-reserved", "hostnames"]);
        assert!(after.iter().any(|rule| !before.contains(rule)));
    }

    #[test]
    fn a_credential_the_charter_does_not_define_is_the_only_cause() {
        let mut gone = charter("{ host: api.openai.com, env: OPENAI_API_KEY }");
        gone.credentials.clear();
        // The host names that grow with the missing credential follow from it.
        assert_eq!(rules(&gone), ["credential"]);
    }

    /// A task that may reach agents has a name its runs can carry whole: the
    /// actor of one of its runs is named after it, and a name is never cut.
    #[test]
    fn a_task_that_reaches_agents_has_a_name_that_its_runs_carry_whole() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let task = WorkloadRef::parse("claims/escalations").unwrap();
        let dir = record.workloads[&task].clone();
        assert!(!dir.workload.reach.agents.is_empty());
        let mut why_of = |name: String| {
            let w = WorkloadRef::parse(&format!("claims/{name}")).unwrap();
            record.workloads.insert(w.clone(), dir.clone());
            let judge = Judge {
                base: &record,
                head: &record,
                changes: &[],
                steps: &[],
                step: None,
                request: Request {
                    actor: "carol",
                    pushers: None,
                    approvals: &[],
                    rendered: false,
                    now: tenir_record::values::Timestamp::parse("2026-11-21T09:00:00Z").unwrap(),
                },
                as_others: false,
            };
            // A resize leaves the agents it reaches to their own rules.
            judge.misplaced(&w, &record.workloads[&w], true)
        };
        assert_eq!(why_of("a".repeat(WORKLOAD_NAME_MAX_FOR_RUNS)), None);
        let why = why_of("a".repeat(WORKLOAD_NAME_MAX_FOR_RUNS + 1)).expect("refused");
        assert!(
            why.starts_with("it may reach agents, and its name has 34 characters where its runs carry at most 33 whole"),
            "{why}"
        );
    }
}
