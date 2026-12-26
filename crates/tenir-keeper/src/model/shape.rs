// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The calls that a team described, held against those that come.
//!
//! A proof sends a model the calls of its file's `traffic.<class>.shape`, and a
//! team can only guess those before anybody calls. Once a model serves, the
//! lengths of what its callers send are in Prometheus ([`lengths`]). When the
//! prompts of a class were off by [`OFF_BY`](super::live::OFF_BY) percent on two
//! days in a row ([`told`]), Tenir proposes another shape, in one pull request on
//! the team's file (`file`). The model's card says it too, and `tenir status`
//! does not.
//!
//! What accepting it does is to change that file. Nothing that serves is held to
//! its shapes, so the model stays kept and stays as it is, and its next proof
//! sends such calls. For that the longest call of a shape is never longer than
//! the version takes.
//!
//! What was proposed is read from the pull requests of one branch for each
//! model, and written down nowhere, so a keeper that starts again repeats
//! nothing:
//!
//! - One that is open is made again when the numbers moved by the same margin,
//!   and closed when they no longer ask for it, or when the team changed the
//!   shape on main.
//! - One that somebody pushed to is theirs. It merges once it is approved, and is
//!   not made again.
//! - One that the team closed holds for [`QUIET_DAYS`], unless the numbers moved
//!   by the margin from what it proposed. A change of the team's own does too.
//!
//! Nothing is proposed while the model is not kept, a question about it is open,
//! or something of it is being changed.

mod file;
#[cfg(test)]
mod tests;
mod told;
mod words;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::repo::run;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange, Revision, State};
use tenir_packs::render::model_proof::load::unprovable;
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::parse::from_yaml;
use tenir_record::traffic::{Shape, Traffic};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;
use tenir_record::{Name, RecordPath};

use super::live::Asked;
use super::live::lengths::{Day, Days};
use super::place::{Seen, accepts, short};
use super::proving::{From, open_since};
use crate::branch::CLOSED_BY_TENIR;
use crate::execute::Checker;
use crate::in_turn::May;
use crate::{Error, Keeper, RecordSource, Status};
use told::{Beside, Is, are_apart, is, proposed};
use words::Off;

/// The kind of these changes, which their branches begin with.
const SHAPE: &str = "shape-model/";
/// For how many days a team that closed one is asked no more.
const QUIET_DAYS: i64 = 30;

/// What the keeper remembers of what the callers of one model send.
#[derive(Debug, Default)]
pub(super) struct Sent {
    days: Days,
    /// The numbers and the file for which its team was found to have decided
    /// already, so that the host is asked once.
    settled: Option<String>,
}

/// A model that serves, and what its callers sent.
struct Serves<'a> {
    workload: WorkloadRef,
    traffic: &'a Traffic,
    /// The longest call that its version takes.
    most: u32,
    days: Vec<Day>,
    /// Its team may be asked now.
    may_ask: bool,
}

/// What the numbers lead to.
#[derive(Debug, Clone, PartialEq)]
enum Turn {
    Nothing,
    /// The one that is open is over.
    Closes,
    /// These classes get these shapes.
    Proposes(Vec<(Name, Shape)>),
}

fn shape_of<'a>(traffic: &'a Traffic, class: &Name) -> Option<&'a Shape> {
    traffic.get(class.as_str()).map(|class| &class.shape)
}

/// What `days`, from the last one, say of a model whose file has `traffic`.
/// `open` is the file of the pull request that is open.
fn turn(traffic: &Traffic, open: Option<&Traffic>, days: &[Day], most: u32) -> Turn {
    let Some(last) = days.first() else {
        return Turn::Nothing;
    };
    let mut next = Vec::new();
    for (class, of) in traffic.iter() {
        let now = &of.shape;
        match is(class, now, days) {
            Is::Off(sent) => {
                let shape = proposed(now, &sent, Beside::of(last, now), most);
                // What the file cannot say better is not asked about again.
                let shape = shape.filter(|shape| words::is_worth(now, shape));
                next.extend(shape.map(|shape| (class.clone(), shape)));
            }
            // What is proposed for it stands until the numbers tell.
            Is::Unclear if open.is_some_and(|open| shape_of(open, class) != Some(now)) => {
                return Turn::Nothing;
            }
            Is::Unclear | Is::AsTheFile => {}
        }
    }
    let Some(open) = open else {
        return if next.is_empty() {
            Turn::Nothing
        } else {
            Turn::Proposes(next)
        };
    };
    if next.is_empty() {
        return Turn::Closes;
    }
    if moved(traffic, open, &next) {
        Turn::Proposes(next)
    } else {
        Turn::Nothing
    }
}

/// Whether `next` says something else by the margin than `open` proposed for a
/// file with `traffic`.
fn moved(traffic: &Traffic, open: &Traffic, next: &[(Name, Shape)]) -> bool {
    traffic.iter().any(|(class, of)| {
        let shape = next.iter().find(|(name, _)| name == class);
        let shape = shape.map_or(&of.shape, |(_, shape)| shape);
        shape_of(open, class).is_none_or(|open| are_apart(open, shape))
    })
}

/// Whether two files give their classes the same shapes.
fn have_the_same(one: &Traffic, other: &Traffic) -> bool {
    let of = |traffic: &Traffic| -> Vec<(Name, Shape)> {
        let classes = traffic.iter();
        classes.map(|(n, c)| (n.clone(), c.shape.clone())).collect()
    };
    of(one) == of(other)
}

fn traffic_of(text: &str) -> Option<Traffic> {
    let file: Workload = from_yaml(text).ok()?;
    Some(file.model?.traffic)
}

fn path_of(workload: &WorkloadRef) -> String {
    let (team, name) = (workload.team.clone(), workload.name.clone());
    RecordPath::Workload { team, name }.to_string()
}

/// The classes of `model` whose calls are not as its file says.
fn off<'a>(model: &'a Serves<'_>) -> Vec<Off<'a>> {
    let classes = model.traffic.iter();
    let off = classes.filter_map(|(class, of)| match is(class, &of.shape, &model.days) {
        Is::Off(sent) => Some(Off {
            class,
            now: &of.shape,
            sent,
        }),
        _ => None,
    });
    off.collect()
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Holds the shapes of all models that serve against what their callers
    /// send, and carries the pull requests about them one step on. `may` is as
    /// for the models' other changes, of which this tick has `acted` on one.
    pub(super) async fn shapes(
        &self,
        from: &From<'_>,
        may: &May,
        acted: bool,
        seen: &mut Seen,
    ) -> Result<Option<Status>, Error> {
        let mut models = Vec::new();
        for model in &from.platform.models {
            models.extend(self.serves(from, model, seen).await);
        }
        for model in &models {
            let off = off(model);
            if let (Some(last), false) = (model.days.first(), off.is_empty())
                && let Some(gets) = seen.gets.get_mut(&model.workload)
            {
                gets.card.push(words::card(&off, last));
            }
        }
        if acted || matches!(may, May::Look(_)) {
            return Ok(None);
        }
        let of_these = format!("{}{SHAPE}{}/", self.branch_prefix, self.cluster);
        let all = self.open_now().await?;
        let is_one = |change: &ChangeStatus| {
            change.change.branch.starts_with(&of_these) && self.own(from.record, change)
        };
        for change in all.iter().filter(|change| is_one(change)) {
            let of_it = change.change.branch.strip_prefix(&of_these);
            // One that is only being changed may serve again.
            let gone = of_it.is_none_or(|of_it| {
                let mut placed = from.platform.models.iter();
                !placed.any(|m| {
                    let dir = from.record.workloads.get(&m.workload());
                    m.workload().to_string() == of_it && !m.stopped && dir.is_some_and(accepts)
                })
            });
            if gone {
                let why = of_it.and_then(|of_it| WorkloadRef::parse(of_it).ok());
                let why = why.map_or_else(String::new, |workload| words::gone(&workload));
                self.close_shape(change, &why).await?;
            }
        }
        for model in &mut models {
            let path = path_of(&model.workload);
            let branch = format!("{of_these}{}", model.workload);
            // Whoever changes that file changes the model.
            model.may_ask &= !all
                .iter()
                .any(|change| change.change.branch != branch && change.paths.contains(&path));
            let open = all
                .iter()
                .find(|change| change.change.branch == branch && self.own(from.record, change));
            let done = match open {
                Some(open) => self.goes_on(from, may, model, open).await?,
                None => self.proposes(from, model, branch).await?,
            };
            if done.is_some() {
                return Ok(done);
            }
        }
        Ok(None)
    }

    /// `model`, when its team accepts it and one version of it serves, with the
    /// days that are known.
    async fn serves<'a>(
        &self,
        from: &From<'a>,
        model: &'a PlacedModel,
        seen: &Seen,
    ) -> Option<Serves<'a>> {
        let workload = model.workload();
        let dir = from.record.workloads.get(&workload);
        let dir = dir.filter(|dir| accepts(dir))?;
        let [version] = model.versions.as_slice() else {
            return None;
        };
        if version.phase != ModelPhase::Serving || model.stopped {
            return None;
        }
        let is_changed = from.under_change || seen.leads.iter().any(|l| l.workload == workload);
        let is_kept = seen.gets.get(&workload).is_some_and(|gets| gets.kept);
        let since = open_since(from.record, &self.cluster, model, version);
        let asked = Asked::of(model, |_| since)?;
        let mut days = Vec::new();
        if let Some(address) = super::prometheus(from.charter, from.platform)
            && let Some(Ok(prometheus)) = from.on.prometheus(&address)
        {
            let mut sent = self.placing.sent(&workload);
            let known = sent.days.look(&prometheus, &asked, version.max_model_len);
            days = known.await.to_vec();
            self.placing.sends(&workload, sent);
        }
        Some(Serves {
            workload,
            traffic: &dir.workload.model.as_ref()?.traffic,
            most: version.max_model_len,
            days,
            may_ask: is_kept && !is_changed,
        })
    }

    /// The file `path` as `at` has it.
    async fn file_at(&self, at: &str, path: &str) -> Option<String> {
        let history = self.source.history().await.ok()?;
        run(&history, &["show", &format!("{at}:{path}")]).ok()
    }

    /// The change that gives `model` the shapes of `next`, or nothing where its
    /// file does not take them, or a proof could not send such calls.
    fn change_of(
        &self,
        text: &str,
        model: &Serves<'_>,
        next: &[(Name, Shape)],
        branch: &str,
    ) -> Option<NewChange> {
        let next = next.iter().filter_map(|(class, next)| {
            let now = shape_of(model.traffic, class)?;
            (now != next).then_some((class, now, next))
        });
        let next: Vec<(&Name, &Shape, &Shape)> = next.collect();
        let (workload, path) = (&model.workload, path_of(&model.workload));
        let text = file::with_shapes(text, &next);
        let text = text
            .filter(|text| traffic_of(text).is_some_and(|traffic| unprovable(&traffic).is_none()));
        let Some(text) = text else {
            self.say_once(format!(
                "the shapes that the callers of {workload} send cannot be written into its file"
            ));
            return None;
        };
        let off = off(model).into_iter();
        let off: Vec<Off<'_>> = off
            .filter(|of| next.iter().any(|(class, ..)| *class == of.class))
            .collect();
        Some(NewChange {
            branch: branch.to_owned(),
            title: words::title(workload),
            body: words::body(workload, &path, &off, &next, &model.days),
            files: Files::from([(path, Some(text.into_bytes()))]),
        })
    }

    /// The text of the file of `model` on main.
    fn text_of(from: &From<'_>, model: &Serves<'_>) -> Option<String> {
        let bytes = from.record.files.get(&path_of(&model.workload))?;
        String::from_utf8(bytes.clone()).ok()
    }

    /// Opens a pull request for `model` from `branch`, where the numbers lead to
    /// one and its team has not decided about it already.
    async fn proposes(
        &self,
        from: &From<'_>,
        model: &Serves<'_>,
        branch: String,
    ) -> Result<Option<Status>, Error> {
        if !model.may_ask {
            return Ok(None);
        }
        let Turn::Proposes(next) = turn(model.traffic, None, &model.days, model.most) else {
            return Ok(None);
        };
        let text = Self::text_of(from, model);
        let change = text.and_then(|text| self.change_of(&text, model, &next, &branch));
        let Some(change) = change else {
            return Ok(None);
        };
        let of = short(&(model.days.first().map(|day| day.to), model.traffic));
        let mut sent = self.placing.sent(&model.workload);
        if sent.settled.as_ref() != Some(&of) {
            let decided = self.is_decided(model, &branch, &next).await;
            sent.settled = matches!(decided, Ok(true)).then(|| of.clone());
            self.placing.sends(&model.workload, sent);
            if decided? {
                return Ok(None);
            }
        } else {
            self.placing.sends(&model.workload, sent);
            return Ok(None);
        }
        // What an earlier one left behind.
        if self.host.has_branch(&branch).await? {
            self.host.delete_branch(&branch).await?;
        }
        let title = change.title.clone();
        let opened = self.host.open_change(change).await?;
        self.forget_open();
        Ok(Some(Status::Opened {
            change: opened.number,
            title,
        }))
    }

    /// Whether the team has closed the last pull request from `branch`, or has
    /// written a shape of its own instead, not long ago, and `next` is still what
    /// that one proposed.
    async fn is_decided(
        &self,
        model: &Serves<'_>,
        branch: &str,
        next: &[(Name, Shape)],
    ) -> Result<bool, Error> {
        let Some(last) = self.host.find_change(branch).await? else {
            return Ok(false);
        };
        match last.state {
            State::Open => return Ok(true),
            State::Merged => return Ok(false),
            State::Closed => {}
        }
        if self.host.made_on_main(&last).await? == Some(false) {
            return Ok(false);
        }
        let said = self.host.comments(&last.change).await?;
        let mut ours = said
            .iter()
            .filter(|c| c.author == last.author && c.body.starts_with(CLOSED_BY_TENIR));
        if ours
            .next_back()
            .is_some_and(|c| !c.body.contains(words::EDITED))
        {
            return Ok(false);
        }
        let quiet = jiff::SignedDuration::from_hours(QUIET_DAYS * 24);
        let is_over = last
            .closed_at
            .is_some_and(|at| crate::now().as_jiff().duration_since(at.as_jiff()) >= quiet);
        if is_over {
            return Ok(false);
        }
        let path = path_of(&model.workload);
        let then = self.file_at(&last.head.0, &path).await;
        let then = then.and_then(|text| traffic_of(&text));
        let moved = |then: &Traffic| {
            let mut next = next.iter();
            next.any(|(class, next)| shape_of(then, class).is_none_or(|t| are_apart(t, next)))
        };
        Ok(!then.is_some_and(|then| moved(&then)))
    }

    /// Carries `open`, the pull request for `model`, one step on.
    async fn goes_on(
        &self,
        from: &From<'_>,
        may: &May,
        model: &Serves<'_>,
        open: &ChangeStatus,
    ) -> Result<Option<Status>, Error> {
        let path = path_of(&model.workload);
        let (Some(text), Some(theirs)) = (
            Self::text_of(from, model),
            self.file_at(&open.head.0, &path).await,
        ) else {
            return Ok(None);
        };
        let Some(proposed) = traffic_of(&theirs) else {
            return Ok(None);
        };
        // Of one that somebody pushed to, nothing is Tenir's to change.
        let is_ours = self.is_one_commit(from.head, &open.head).await;
        if is_ours && self.team_edited(from, model, open, &path).await? {
            let why = words::edited(&model.workload.team);
            return self.close_shape(open, &why).await.map(|()| None);
        }
        let turn = turn(model.traffic, Some(&proposed), &model.days, model.most);
        if is_ours && turn == Turn::Closes && model.may_ask {
            let why = words::back(&model.days);
            return self.close_shape(open, &why).await.map(|()| None);
        }
        // As it is proposed now, on main as that is now.
        let as_it_is = || {
            let next = proposed.iter();
            let next: Vec<(Name, Shape)> =
                next.map(|(n, c)| (n.clone(), c.shape.clone())).collect();
            let mut change = self.change_of(&text, model, &next, &open.change.branch)?;
            // Its text stays, with the numbers that it was made by.
            change.body = String::new();
            Some(change)
        };
        let mut fits = true;
        if self.host.behind(&open.head).await? {
            let files = if is_ours {
                as_it_is().map(|change| change.files)
            } else {
                Some(Files::from([(path, Some(theirs.into_bytes()))]))
            };
            let Some(files) = files else {
                return Ok(None);
            };
            fits = self.fits(from.record, from.head, open, &files).await?;
        }
        if *may == May::Move && open.gate == Gate::Passed && fits {
            let revision = self.host.merge(&open.change).await?;
            return Ok(Some(Status::Merged {
                change: open.change.number,
                revision: revision.0,
            }));
        }
        let again = match turn {
            Turn::Proposes(next) if is_ours && model.may_ask => {
                self.change_of(&text, model, &next, &open.change.branch)
            }
            _ => None,
        };
        let renews = again.is_some();
        let again = again.or_else(|| as_it_is().filter(|_| is_ours && !fits));
        let Some(again) = again else {
            // An approval has the gate judge it again.
            self.waiting(open.clone()).await;
            return Ok(None);
        };
        let title = again.title.clone();
        self.host
            .rebuild_change(&open.change, &open.head, again)
            .await?;
        self.forget_open();
        if renews {
            let approved = if open.approvals.is_empty() {
                ""
            } else {
                " An approval given before has to be given again."
            };
            let says = format!(
                "What callers send has moved on, so Tenir wrote the shape and the numbers anew.{approved}"
            );
            self.host.comment(&open.change, &says).await?;
        } else {
            self.say_built_again(open).await;
        }
        Ok(Some(Status::Rebuilt {
            change: open.change.number,
            title,
        }))
    }

    /// Whether the shapes on main are others than those that `open` was made
    /// from.
    async fn team_edited(
        &self,
        from: &From<'_>,
        model: &Serves<'_>,
        open: &ChangeStatus,
        path: &str,
    ) -> Result<bool, Error> {
        let history = self.source.history().await?;
        let Ok(made_on) = run(&history, &["merge-base", &from.head.0, &open.head.0]) else {
            return Ok(false);
        };
        let then = self.file_at(made_on.trim(), path).await;
        let then = then.and_then(|text| traffic_of(&text));
        Ok(then.is_some_and(|then| !have_the_same(&then, model.traffic)))
    }

    /// Whether the pull request at `at` has the one commit alone that Tenir makes
    /// each of these from. Of any other, somebody wrote a part.
    async fn is_one_commit(&self, main: &Revision, at: &Revision) -> bool {
        let Ok(history) = self.source.history().await else {
            return false;
        };
        let range = format!("{}..{}", main.0, at.0);
        let count = run(&history, &["rev-list", "--count", "--no-merges", &range]);
        count.is_ok_and(|count| count.trim() == "1")
    }

    /// Says `why` on `change`, in one sentence, and closes it.
    async fn close_shape(&self, change: &ChangeStatus, why: &str) -> Result<(), Error> {
        let says = format!("{CLOSED_BY_TENIR}: {why}");
        // A close that failed is tried again, and says nothing twice.
        let said = self.host.comments(&change.change).await?;
        let mut said = said.iter();
        if !said.any(|c| c.author == change.author && c.body == says) {
            self.host.comment(&change.change, &says).await?;
        }
        self.host.close_change(&change.change).await?;
        self.forget_open();
        Ok(())
    }
}
