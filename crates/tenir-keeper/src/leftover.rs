// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's own open pull requests that the record no longer leads to. Main
//! can be moved back, and a workload can leave the record, while a pull
//! request about either is open. A workload can also come back, or leave
//! the platform by a person's hand, while Tenir's pull request to take it
//! off is open, and an agent's file can change again while Tenir's pull
//! request to place it again is open. Such a pull request would wait for a
//! person, or place what is no longer accepted, and everything
//! else would wait behind it, so the keeper withdraws it: it says why on
//! the pull request, then closes it. Whatever it cannot tell for certain
//! stays open, and so does every decision that a person answered.

use std::collections::BTreeSet;
use std::path::Path;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{ChangeStatus, GitHost, Revision, State};
use tenir_record::changelog::Outcome;
use tenir_record::values::WorkloadRef;
use tenir_record::{RecordPath, Snapshot};

use crate::execute::{Checker, of_a_component};
use crate::{Error, Keeper, RecordSource};
use crate::{branch, materialise};

/// How many characters of a commit a branch's name holds.
const SHORT: usize = 12;

/// Whether main holds the commit a change was made on, as the host said
/// last: the change's head and main's then, and the answer.
pub(crate) type Made = (Revision, Revision, Option<bool>);

/// Whether a commit of `head`'s history starts with `short`, by the clone
/// that holds the whole history: a name that a person pushes answers
/// nothing here. `None` when the clone cannot say.
fn history_holds(repo: &Path, head: &str, short: &str) -> Option<bool> {
    let git = |args: &[&str]| tenir_githost::repo::run(repo, args).ok();
    if git(&["rev-parse", "--is-shallow-repository"])?.trim() != "false" {
        return None;
    }
    let commits = git(&["rev-list", head])?;
    Some(commits.lines().any(|commit| commit.starts_with(short)))
}

/// The commit that the branch of a decision about a refused one names.
fn refused_commit(rest: &str) -> Option<&str> {
    let short = rest.strip_prefix("repair/decide-refused-")?;
    (short.len() == SHORT && short.bytes().all(|b| b.is_ascii_hexdigit())).then_some(short)
}

/// The workload that the branch of a placement, a placement again, a
/// proof, a switch, a pause or a resume names: `<kind>/<team>/<workload>`,
/// with a suffix after a last dash for all but a pause and a resume.
pub(crate) fn named_workload(rest: &str) -> Option<WorkloadRef> {
    let (kind, named) = rest.split_once('/')?;
    let named = match kind {
        "place" | "place-again" | "prove" | "switch" => named.rsplit_once('-')?.0,
        "pause" | "resume" => named,
        _ => return None,
    };
    WorkloadRef::parse(named).ok()
}

/// The workload that the branch of a change that takes one off the
/// platform names. The record does not hold such a workload, or does not
/// accept it, so the branch is read apart from [`named_workload`].
fn unplaced_workload(rest: &str) -> Option<WorkloadRef> {
    WorkloadRef::parse(rest.strip_prefix("unplace/")?).ok()
}

/// Whether `rest`, a branch under `repair/`, is named after a workload that
/// the record holds. A team's name and a workload's are joined by a dash
/// there, so this errs towards yes.
fn names_a_held_workload(record: &Snapshot, rest: &str) -> bool {
    record
        .workloads
        .keys()
        .any(|w| rest.contains(&format!("{}-{}", w.team, w.name)))
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Withdraws each open pull request of Tenir's that the record no
    /// longer leads to. `reads` is whether the record at `head` reads
    /// without an error: only then does a workload's absence mean anything.
    pub(crate) async fn withdraw_leftovers(
        &self,
        record: &Snapshot,
        reads: bool,
        head: &Revision,
    ) -> Result<(), Error> {
        let open = self.open_now().await?;
        let own: Vec<&ChangeStatus> = open
            .iter()
            .filter(|c| c.change.branch.starts_with(&self.branch_prefix) && self.own(record, c))
            .collect();
        if let Ok(mut on_main) = self.on_main.lock() {
            on_main.retain(|number, _| own.iter().any(|c| c.change.number == *number));
        }
        for change in &own {
            let withdrawn = match self.leftover(record, reads, head, change, &own).await {
                Ok(None) => continue,
                Ok(Some(why)) => self.withdraw_change(change, &why).await,
                Err(e) => Err(e),
            };
            if let Err(e) = withdrawn {
                eprintln!(
                    "tenir keeper: #{} stays open, since the keeper cannot tell whether the record still leads to it, or cannot close it: {e}",
                    change.change.number
                );
            }
        }
        Ok(())
    }

    /// Why the record no longer leads to `change`, one of `own`, Tenir's
    /// open pull requests; nothing when it does, or may.
    async fn leftover(
        &self,
        record: &Snapshot,
        reads: bool,
        head: &Revision,
        change: &ChangeStatus,
        own: &[&ChangeStatus],
    ) -> Result<Option<String>, Error> {
        let Some(rest) = change.change.branch.strip_prefix(&self.branch_prefix) else {
            return Ok(None);
        };
        // A refused commit that main holds keeps its decision, whatever else.
        if let Some(short) = refused_commit(rest) {
            let repo = self.source.repository().await?;
            if history_holds(&repo, &head.0, short) != Some(false)
                || self.answered(record, change).await?
            {
                return Ok(None);
            }
            return Ok(Some(format!(
                "It asks about commit {short}, which main no longer holds, so nothing is left to decide."
            )));
        }
        let why = if let Some(why) = self.settled_by_decline(record, rest, change, own) {
            Some(why)
        } else if let Some(gone) = self.gone(record, reads, rest, change).await? {
            Some(format!(
                "It is about {gone}, which the record no longer holds."
            ))
        } else if let Some(why) = self.nothing_to_take_off(record, reads, rest) {
            Some(why)
        } else if let Some(agent) = materialise::overtaken_again(
            record,
            &self.cluster,
            &self.branch_prefix,
            &change.change.branch,
        )
        .filter(|_| reads)
        {
            Some(format!(
                "It places {agent} again as its file was when it opened, and the file changed since. Tenir places {agent} again as its file is now, in a change of its own, if anything of it is still to place."
            ))
        } else if self.on_main(change, head).await? == Some(false) {
            Some(
                "It was made on a commit that main no longer holds: merging it would bring that history back. Tenir opens it again, on main as it is, if the record still leads to it."
                    .to_owned(),
            )
        } else {
            None
        };
        match why {
            Some(_) if self.answered(record, change).await? => Ok(None),
            why => Ok(why),
        }
    }

    /// A change that a person reopened after the record took its decline,
    /// and the record of a decline whose change a person reopened first.
    fn settled_by_decline(
        &self,
        record: &Snapshot,
        rest: &str,
        change: &ChangeStatus,
        own: &[&ChangeStatus],
    ) -> Option<String> {
        if !of_a_component(rest) {
            return None;
        }
        if let Some(id) = rest.strip_suffix("-declined") {
            let reopened = own.iter().find(|c| {
                c.change.number != change.change.number
                    && c.change
                        .branch
                        .strip_prefix(&self.branch_prefix)
                        .and_then(|r| r.strip_prefix(id))
                        .is_some_and(|r| r.is_empty() || r.starts_with('-'))
            })?;
            return Some(format!(
                "It records that #{} was declined, and #{0} is open again.",
                reopened.change.number
            ));
        }
        let (id, _) = record
            .changelog
            .iter()
            .filter(|((cluster, _), entry)| {
                cluster == &self.cluster && entry.outcome == Some(Outcome::Declined)
            })
            .map(|((_, id), entry)| (id, entry))
            .find(|(id, entry)| {
                rest == id.as_str()
                    || entry
                        .steps
                        .first()
                        .is_some_and(|step| rest == format!("{id}-{}", step.id))
            })?;
        Some(format!(
            "The record holds its decline, in `changelog/{}/{id}.yaml`. Remove that file from main in a pull request, and Tenir opens the change again by itself.",
            self.cluster
        ))
    }

    /// The workloads that `change` is about, when the record holds none of
    /// them any more: by its branch's name, or for a repair and a decision
    /// by what it writes as well.
    async fn gone(
        &self,
        record: &Snapshot,
        reads: bool,
        rest: &str,
        change: &ChangeStatus,
    ) -> Result<Option<String>, Error> {
        if !reads {
            return Ok(None);
        }
        if let Some(workload) = named_workload(rest) {
            return Ok((!record.workloads.contains_key(&workload)).then(|| workload.to_string()));
        }
        let about_a_workload = ["repair/decide-", "repair/repair-", "repair/retire-"]
            .iter()
            .any(|kind| rest.starts_with(kind));
        if !about_a_workload || names_a_held_workload(record, rest) {
            return Ok(None);
        }
        let (at_head, _) = self.source.record(&change.head).await?;
        let mut about = BTreeSet::new();
        for path in &change.paths {
            match RecordPath::parse(path) {
                Ok(RecordPath::Decision { id }) => {
                    about.extend(at_head.decisions.get(&id).and_then(|d| d.about.clone()));
                }
                Ok(RecordPath::ChangelogEntry { cluster, entry }) => {
                    if let Some(entry) = at_head.changelog.get(&(cluster, entry)) {
                        about.extend(entry.workloads.iter().cloned());
                    }
                }
                _ => {}
            }
        }
        if about.is_empty() || about.iter().any(|w| record.workloads.contains_key(w)) {
            return Ok(None);
        }
        let names: Vec<String> = about.iter().map(ToString::to_string).collect();
        Ok(Some(names.join(" and ")))
    }

    /// Why a change that takes a workload off the platform, by the name of
    /// its branch, `rest`, has nothing left to do: the record accepts the
    /// workload again, or main no longer places it. Each is read as the
    /// keeper reads what to take off, so a workload that is still to come
    /// off keeps its change, and one withdrawn is opened again, on main as
    /// it is, once the workload is to come off again.
    fn nothing_to_take_off(&self, record: &Snapshot, reads: bool, rest: &str) -> Option<String> {
        let workload = unplaced_workload(rest).filter(|_| reads)?;
        if record
            .workloads
            .get(&workload)
            .is_some_and(materialise::accepts)
        {
            return Some(format!(
                "It takes {workload} off the platform, and the record accepts {workload} again."
            ));
        }
        let placed = record
            .platforms
            .get(&self.cluster)
            .is_some_and(|platform| platform.workloads.iter().any(|p| p.workload == workload));
        (!placed).then(|| {
            format!(
                "It takes {workload} off the platform, and main no longer places {workload} on {}.",
                self.cluster
            )
        })
    }

    /// Whether a person answered a decision that `change` brings. One whose
    /// decisions do not read may hold an answer.
    async fn answered(&self, record: &Snapshot, change: &ChangeStatus) -> Result<bool, Error> {
        let brings: Vec<_> = change
            .paths
            .iter()
            .filter_map(|path| match RecordPath::parse(path) {
                Ok(RecordPath::Decision { id }) => Some(id),
                _ => None,
            })
            .collect();
        if brings.is_empty() {
            return Ok(false);
        }
        let (at_head, _) = self.source.record(&change.head).await?;
        Ok(brings.iter().any(|id| {
            let answered = |of: &Snapshot| of.decisions.get(id).map(|d| d.answer.is_some());
            answered(&at_head).unwrap_or(true) || answered(record).unwrap_or(false)
        }))
    }

    /// Whether main, at `head`, holds the commit that `change` was made on.
    /// The host is asked once for each head of the two.
    async fn on_main(&self, change: &ChangeStatus, head: &Revision) -> Result<Option<bool>, Error> {
        let number = change.change.number;
        let known = self
            .on_main
            .lock()
            .ok()
            .and_then(|known| known.get(&number).cloned());
        if let Some((of, at, holds)) = known
            && of == change.head
            && at == *head
        {
            return Ok(holds);
        }
        let holds = self.host.made_on_main(change).await?;
        if let Ok(mut known) = self.on_main.lock() {
            known.insert(number, (change.head.clone(), head.clone(), holds));
        }
        Ok(holds)
    }

    /// Says why on `change`, once, and closes it. Nobody declined it, so its
    /// branch is free.
    pub(crate) async fn withdraw_change(
        &self,
        change: &ChangeStatus,
        why: &str,
    ) -> Result<(), Error> {
        let body = format!(
            "{}: the record no longer leads to it. {why}\n\nNobody declined it, so the record holds no decline of it by this.",
            branch::CLOSED_BY_TENIR
        );
        // A close that failed is tried again, and says nothing twice.
        let said = self
            .host
            .comments(&change.change)
            .await?
            .iter()
            .any(|c| c.author == change.author && c.body == body);
        if !said {
            // The change may have merged, or been closed, since the keeper
            // read it: say nothing on it then, as it is not closed by Tenir.
            if self.host.change(&change.change).await?.state != State::Open {
                // The tick's list of open changes must not show it as open.
                self.forget_open();
                eprintln!(
                    "tenir keeper: #{}, {}, was merged or closed by someone else: nothing to close",
                    change.change.number, change.title
                );
                return Ok(());
            }
            self.host.comment(&change.change, &body).await?;
        }
        self.host.close_change(&change.change).await?;
        self.forget_open();
        eprintln!(
            "tenir keeper: closed #{}, {}: {why}",
            change.change.number, change.title
        );
        Ok(())
    }
}
