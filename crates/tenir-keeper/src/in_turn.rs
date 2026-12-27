// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Models and services beside everything else that changes main: when one of
//! their changes may merge, and what the status says of one that waits for
//! something else.
//!
//! A placement of a task or an agent and a model's or a service's own change
//! write next to each other in `platform.yaml`, and main may move past either
//! while it is open. One rule holds for both (`Keeper::fits`): it stays as it
//! is, with its approvals, while merging it gives what Tenir would write now
//! and the gate would still judge it by the same charter. The gate judges by
//! the charter of the main that the pull request was last pushed on, also when
//! it runs again. Otherwise it is built again on the same pull request, where
//! the gate judges it anew, and an approval given before counts for it no more.
//! So no model's and no service's change merges while a placement has one
//! approval and still lacks another.

use std::collections::BTreeSet;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange, Revision};
use tenir_record::platform::Platform;
use tenir_record::values::WorkloadRef;
use tenir_record::{RecordPath, Snapshot};

use crate::execute::{self, Checker};
use crate::for_models::acted;
use crate::plan::{self, Part};
use crate::{Error, Keeper, RecordSource, Status};

/// Why the gate does not pass a change, as its report says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unpassed {
    /// An approval is missing: whose, such as `ops (avery)`.
    Lacks(String),
    /// It refuses the change, and why.
    Refuses(String),
    /// The report gives neither.
    Unsaid,
}

impl Unpassed {
    /// What `report`, which `tenir verify` wrote, says.
    pub fn read(report: &str) -> Self {
        let mut errors = report.lines().skip_while(|l| l.trim() != "errors:");
        // `<revision> <path>: <message>`, without the revision.
        let error = errors.nth(1).and_then(|l| l.trim().split_once(' '));
        if let Some((_, error)) = error {
            return Self::Refuses(sentence(error));
        }
        // `refused  <change> [<class>, undo <undo>]: <why>`
        let mut refused = report.lines().map(str::trim);
        if let Some(refused) = refused.find_map(|l| l.strip_prefix("refused  ")) {
            let why = refused
                .split_once("]: ")
                .or_else(|| refused.split_once(": "))
                .map_or(refused, |(_, why)| why);
            return Self::Refuses(sentence(why));
        }
        let mut crews: Vec<&str> = Vec::new();
        for line in report.lines() {
            let Some((_, from)) = line.split_once("approval from ") else {
                continue;
            };
            let crew = from.split_once(": ").map_or(from, |(crew, _)| crew).trim();
            if !crews.contains(&crew) {
                crews.push(crew);
            }
        }
        if crews.is_empty() {
            Self::Unsaid
        } else {
            Self::Lacks(crews.join(" and "))
        }
    }

    fn words(&self) -> String {
        match self {
            Self::Lacks(crews) => format!("which waits for {crews} to approve it"),
            Self::Refuses(why) => format!("which the gate refuses: {why}"),
            Self::Unsaid => "which the gate does not pass: the pull request says why".to_owned(),
        }
    }
}

/// The first sentence of `text`, without its full stop.
fn sentence(text: &str) -> String {
    let first = text.split_once(". ").map_or(text, |(first, _)| first);
    first.trim().trim_end_matches('.').to_owned()
}

/// Whether the models, or the services, may change main in a tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum May {
    Move,
    /// Their pull requests open, and are built again, and none merges until
    /// this is over.
    NotMerge(String),
    /// They are only looked at, and their fetches go on, until this is over.
    /// The one change that goes on is the one that takes the callers of a model
    /// back to the version before: it touches that model alone, and until it is
    /// merged they get worse than they are promised.
    TakeBack(String),
    /// Not even that one moves: this tick has changed the record already, so
    /// what it looks at is not main any more.
    Look(String),
}

impl May {
    /// While `status` of a change that goes first holds, which they come
    /// `after`.
    pub(crate) fn beside(status: &Status, after: String) -> Self {
        if acted(status) {
            Self::Look(after)
        } else {
            Self::TakeBack(after)
        }
    }

    /// What they wait for.
    pub(crate) fn after(&self) -> Option<&str> {
        match self {
            Self::Move => None,
            Self::NotMerge(after) | Self::TakeBack(after) | Self::Look(after) => Some(after),
        }
    }
}

/// What a tick that ends before the models' turn leaves to look at them with.
pub(crate) struct Look {
    pub record: Snapshot,
    pub head: Revision,
    pub open: Vec<ChangeStatus>,
}

/// `now` with what a placement of a task or an agent changed between `then`,
/// which it was made on, and `theirs`. Nothing where it changed something
/// else too, where `now` is not as `then` in what it changed, or where `now`
/// has it all.
fn carried_over(now: &Platform, then: &Platform, theirs: &Platform) -> Option<Platform> {
    let rest = |platform: &Platform| Platform {
        workloads: Vec::new(),
        agents: Vec::new(),
        ..platform.clone()
    };
    if rest(then) != rest(theirs) {
        return None;
    }
    let mut next = now.clone();
    macro_rules! carry {
        ($list:ident) => {
            let lists = [&then.$list, &theirs.$list];
            let named: BTreeSet<&WorkloadRef> = lists
                .into_iter()
                .flat_map(|list| list.iter().map(|e| &e.workload))
                .collect();
            for workload in named {
                let of = |platform: &Platform| {
                    let entries = platform.$list.iter().filter(|e| e.workload == *workload);
                    entries.cloned().collect::<Vec<_>>()
                };
                let entries = of(theirs);
                if of(then) == entries {
                    continue;
                }
                if of(now) != of(then) {
                    return None;
                }
                next.$list.retain(|e| e.workload != *workload);
                next.$list.extend(entries);
            }
            next.$list.sort_by(|a, b| a.workload.cmp(&b.workload));
        };
    }
    carry!(workloads);
    carry!(agents);
    (next != *now).then_some(next)
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Whether the record has a model that is accepted or placed, or leads to
    /// a change of what models run on. Without one, nothing here asks the
    /// host anything.
    fn has_models(&self, record: &Snapshot) -> bool {
        if self.for_models.is_none() {
            return false;
        }
        let platform = record.platforms.get(&self.cluster);
        let placed = platform.is_some_and(|p| {
            let mut components = p.components.iter();
            !p.models.is_empty()
                || components.any(|c| c.change.is_some() && plan::is_for_models(c.pack.as_str()))
        });
        let mut workloads = record.workloads.values();
        placed || workloads.any(crate::model::place::accepts) || {
            let plan = self.part(Part::Models, record);
            !plan.components.is_empty() || !plan.settings.is_empty()
        }
    }

    /// Whether something changes main beside the placements of tasks and
    /// agents: a model, a service, or what models run on.
    fn has_others(&self, record: &Snapshot) -> bool {
        self.has_services(record) || self.has_models(record)
    }

    /// What a tick that may end before the models' turn looks at them with.
    pub(crate) fn look(
        &self,
        record: &Snapshot,
        head: &Revision,
        open: &[ChangeStatus],
    ) -> Option<Look> {
        (self.placing.on.is_some() && self.has_models(record)).then(|| Look {
            record: record.clone(),
            head: head.clone(),
            open: open.to_vec(),
        })
    }

    /// The models in a tick that ended with `status` before their turn: their
    /// fetches go on, and their status says what they wait for. The status of
    /// the change that takes the callers of one back, where the tick made one.
    pub(crate) async fn models_wait(&self, look: Look, status: &Status) -> Option<Status> {
        let Look { record, head, open } = look;
        let platform = self.platform_of(&record);
        let after = self.after(&platform, status).await;
        let (models, _) = self.by_kind(open);
        let may = May::beside(status, after);
        let placed = self.place_models(&record, &head, &platform, models, may, None);
        let placed = Box::pin(placed).await;
        self.or_failed("the models", placed).filter(acted)
    }

    /// What `status`, of a change that goes first, is about, for a model that
    /// comes after it: a name, and what that waits for.
    pub(crate) async fn after(&self, platform: &Platform, status: &Status) -> String {
        let under_way = |pack: &str| {
            let called = plan::called(pack);
            format!("the change of {called}, which is under way")
        };
        match status {
            Status::Waiting { change, .. } | Status::AwaitingIssuer { change, .. } => {
                let open = self.open_now().await.unwrap_or_default();
                match open.iter().find(|c| c.change.number == *change) {
                    Some(found) => self.gate_words(found).await,
                    None => format!("#{change}"),
                }
            }
            Status::Opened { change, .. } => format!("#{change}, which Tenir has just opened"),
            Status::Rebuilt { change, .. } => {
                format!("#{change}, which Tenir has just built again")
            }
            Status::Merged { change, .. } => format!("#{change}, which has just merged"),
            Status::HeldBack { component } => {
                format!(
                    "the change of {}, which waits for ops to decide about it",
                    plan::called(component)
                )
            }
            Status::Declined {
                title, way_back, ..
            } => {
                format!("\"{title}\", which was closed without a merge: {way_back}")
            }
            Status::AwaitingImages { change, .. } => format!(
                "the change of {change}, which waits for ops to copy its images into the registry"
            ),
            Status::Foreign { component, .. } => format!(
                "{}, which the cluster has already and which is not Tenir's: ops decide what becomes of it",
                plan::called(component)
            ),
            _ if platform.build.is_some() => {
                "the first build of the platform, which is under way".to_owned()
            }
            Status::Checking { component, .. } => under_way(component),
            _ => {
                let mut components = platform.components.iter();
                match components.find(|c| c.change.is_some()) {
                    Some(component) => under_way(component.pack.as_str()),
                    None => "what Tenir changes on the platform now".to_owned(),
                }
            }
        }
    }

    /// `change` by its number, and what it waits for: `#7, which waits for ops
    /// (avery) to approve it`.
    pub(crate) async fn gate_words(&self, change: &ChangeStatus) -> String {
        let at = format!("#{}", change.change.number);
        match change.gate {
            Gate::Passed => format!("{at}, which the gate has passed"),
            Gate::Pending => match self.gate.of(change.change.number) {
                Some(words) => format!("{at}, and {words}"),
                None => format!("{at}, which the gate has not passed yet"),
            },
            Gate::Failed { .. } => {
                let why = self.unpassed(change).await;
                format!("{at}, {}", why.words())
            }
        }
    }

    /// Why the gate did not pass `change`, from its whole report.
    pub(crate) async fn unpassed(&self, change: &ChangeStatus) -> Unpassed {
        match self.host.gate_report(change).await {
            Ok(report) => report.as_deref().map_or(Unpassed::Unsaid, Unpassed::read),
            Err(why) => {
                self.say_once(format!(
                    "the gate's report on #{} could not be read: {why}",
                    change.change.number
                ));
                Unpassed::Unsaid
            }
        }
    }

    /// The first of `open` that places a task or an agent, has an approval and
    /// has not merged yet: a model's change that merged now could cost it that
    /// approval. One that the gate refuses holds nothing, since only another
    /// commit mends it.
    pub(crate) async fn half_approved(
        &self,
        record: &Snapshot,
        open: &[ChangeStatus],
    ) -> Option<String> {
        let approved = |c: &&ChangeStatus| self.places_a_workload(c) && !c.approvals.is_empty();
        let approved: Vec<&ChangeStatus> = open.iter().filter(approved).collect();
        if approved.is_empty() || !self.has_others(record) {
            return None;
        }
        for change in approved {
            let refused = matches!(change.gate, Gate::Failed { .. })
                && matches!(self.unpassed(change).await, Unpassed::Refuses(_));
            if !refused {
                return Some(self.gate_words(change).await);
            }
        }
        None
    }

    /// Whether the gate judged `change` by what main, which is `record` at
    /// `head`, has now: the charter with its people, the gate's workflow, and
    /// the release that the gate follows. Not where that cannot be read. It
    /// judged against main as of the last push to `change`.
    async fn judged_by_the_same(
        &self,
        record: &Snapshot,
        head: &Revision,
        change: &ChangeStatus,
    ) -> bool {
        let was = async {
            let mut base = change.base.clone();
            if base.0.is_empty() {
                let history = self.source.history().await?;
                let made_on = ["merge-base", &head.0, &change.head.0];
                base.0 = tenir_githost::repo::run(&history, &made_on)?
                    .trim()
                    .to_owned();
            }
            self.source.record(&base).await
        };
        let Ok((was, _)) = was.await else {
            return false;
        };
        let workflow = RecordPath::GateWorkflow.to_string();
        let release = |of: &Snapshot| of.platforms.get(&self.cluster).map(|p| p.release.clone());
        was.charters == record.charters
            && was.files.get(&workflow) == record.files.get(&workflow)
            && release(&was) == release(record)
    }

    /// Whether `change` can stay as it is, though main moved past it: the gate
    /// would judge it by the same today, and merging it into main, which is
    /// `record` at `head`, gives what Tenir would write there now: main with
    /// `files`. Not where the two conflict. A file of main's that is out of
    /// date by itself is none of `change`'s.
    pub(crate) async fn fits(
        &self,
        record: &Snapshot,
        head: &Revision,
        change: &ChangeStatus,
        files: &Files,
    ) -> Result<bool, Error> {
        if !self.judged_by_the_same(record, head, change).await {
            return Ok(false);
        }
        let history = self.source.history().await?;
        let Some(tree) = tenir_githost::repo::merged(&history, &head.0, &change.head.0)? else {
            return Ok(false);
        };
        let (merged, _) = self.source.record(&tree).await?;
        let mut now = record.files.clone();
        for (path, bytes) in files {
            match bytes {
                Some(bytes) => now.insert(path.clone(), bytes.clone()),
                None => now.remove(path),
            };
        }
        let paths: BTreeSet<&String> = merged.files.keys().chain(now.keys()).collect();
        let mut others = paths
            .into_iter()
            .filter(|path| merged.files.get(*path) != now.get(*path))
            .peekable();
        if others.peek().is_none() {
            return Ok(true);
        }
        let Some(platform) = record.platforms.get(&self.cluster) else {
            return Ok(false);
        };
        let stale = execute::platform_files(record, &self.cluster, &self.packs, platform)
            .map_err(Error::Change)?;
        Ok(others.all(|path| {
            merged.files.get(path) == record.files.get(path)
                && stale.get(path).is_some_and(|b| b.as_ref() == now.get(path))
        }))
    }

    /// Says on `change` why its head is another one now.
    pub(crate) async fn say_built_again(&self, change: &ChangeStatus) {
        let approvals = if change.approvals.is_empty() {
            ""
        } else {
            ", and an approval given before has to be given again"
        };
        let why = format!(
            "Main moved on and this did not fit it any more, so Tenir built it again on main as it is now{approvals}."
        );
        if let Err(e) = self.host.comment(&change.change, &why).await {
            self.say_once(format!("#{}: {why} ({e})", change.change.number));
        }
    }

    /// Says so on `change`, which was built again on main, where people had
    /// approved it: they approved what it was before.
    pub(crate) async fn say_approvals_went(&self, change: &ChangeStatus) {
        if !change.approvals.is_empty() {
            self.say_built_again(change).await;
        }
    }

    /// Builds `change`, a placement of a task or an agent, again on main where
    /// main moved past it and it does not fit any more. The pull request stays
    /// the same one, and says why. Where it cannot be told, or cannot be done,
    /// nothing changes, so that a placement that passed still merges, but
    /// never on what the gate said under another charter.
    pub(crate) async fn built_again(
        &self,
        record: &Snapshot,
        head: &Revision,
        change: &ChangeStatus,
    ) -> Result<Option<Status>, Error> {
        if !self.places_a_workload(change) || !self.has_others(record) {
            return Ok(None);
        }
        let why = match self.on_main_again(record, head, change).await {
            Ok(again) => return Ok(again),
            Err(why) => why,
        };
        let number = change.change.number;
        if change.gate == Gate::Passed && !self.judged_by_the_same(record, head, change).await {
            return Err(Error::Change(format!(
                "#{number} passed before the charter or the gate changed, and could not be built again on main: {why}. Where this lasts, close it, and Tenir opens what is due now"
            )));
        }
        self.say_once(format!("#{number} was not built again on main: {why}"));
        Ok(None)
    }

    async fn on_main_again(
        &self,
        record: &Snapshot,
        head: &Revision,
        change: &ChangeStatus,
    ) -> Result<Option<Status>, Error> {
        if !self.host.behind(&change.head).await? {
            return Ok(None);
        }
        let (theirs, _) = self.source.record(&change.head).await?;
        let history = self.source.history().await?;
        let made_on = ["merge-base", &head.0, &change.head.0];
        let made_on = tenir_githost::repo::run(&history, &made_on)?;
        let (then, _) = self
            .source
            .record(&Revision(made_on.trim().to_owned()))
            .await?;
        let of = |record: &Snapshot| record.platforms.get(&self.cluster).cloned();
        let next = match (of(record), of(&then), of(&theirs)) {
            (Some(now), Some(then), Some(theirs)) => carried_over(&now, &then, &theirs),
            _ => None,
        };
        let Some(next) = next else {
            return Err(Error::Change(
                "main has something else of its workload by now, or it changes more than that"
                    .into(),
            ));
        };
        let files = execute::platform_files(record, &self.cluster, &self.packs, &next)
            .map_err(Error::Change)?;
        if self.fits(record, head, change, &files).await? {
            return Ok(None);
        }
        let title = change.title.clone();
        let again = NewChange {
            branch: change.change.branch.clone(),
            title: title.clone(),
            body: String::new(),
            files,
        };
        self.host
            .rebuild_change(&change.change, &change.head, again)
            .await?;
        self.say_built_again(change).await;
        Ok(Some(Status::Rebuilt {
            change: change.change.number,
            title,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `tenir verify` writes it into the check on GitHub.
    const WAITS: &str = "tenir verify: failed: 2 of 4 changes are not allowed yet\n\
        author: tenir[bot]; approvals: none\n\
        \n\
        changes:\n  \
          allowed  generated platform/lab/system/namespace.yaml added: it is what its sources render to\n  \
          waiting  model growth/answers placed on lab [team, undo revert]:\n             \
                     approval from ops (avery): authority.team is ask\n             \
                     approval from growth (alice, bob): authority.workload is ask\n  \
          waiting  model growth/answers's volume [team, undo revert]:\n             \
                     approval from ops (avery): authority.team is ask\n";

    #[test]
    fn a_report_names_whose_approval_is_missing() {
        let read = Unpassed::read(WAITS);
        assert_eq!(
            read,
            Unpassed::Lacks("ops (avery) and growth (alice, bob)".into())
        );
        assert_eq!(
            read.words(),
            "which waits for ops (avery) and growth (alice, bob) to approve it"
        );
    }

    #[test]
    fn a_report_s_refusal_goes_before_an_approval() {
        let refused = WAITS.replace(
            "  allowed  generated",
            "  refused  charter lab changed [charter, undo revert]: only ops change the charter. Ask them\n  allowed  generated",
        );
        assert_eq!(
            Unpassed::read(&refused),
            Unpassed::Refuses("only ops change the charter".into())
        );
        let errors = WAITS.replace(
            "\nchanges:",
            "\nerrors:\n  abc123 platform/lab/platform.yaml: models: models are not ready in this release\n\nchanges:",
        );
        assert_eq!(
            Unpassed::read(&errors),
            Unpassed::Refuses(
                "platform/lab/platform.yaml: models: models are not ready in this release".into()
            )
        );
        assert_eq!(
            Unpassed::read("Not every change is allowed yet"),
            Unpassed::Unsaid
        );
    }
}
