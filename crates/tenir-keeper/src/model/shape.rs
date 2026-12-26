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
//! sends such calls. A version that is placed later takes its longest call from
//! them, and the text says how long that is.
//!
//! What was proposed is read from the pull requests of one branch for each
//! model, and written down nowhere, so a keeper that starts again repeats
//! nothing:
//!
//! - One that is open is made again when the numbers moved by the same margin,
//!   and closed when they no longer ask for it, or when the team changed one of
//!   its shapes on main.
//! - One to which somebody else pushed is theirs. It merges once it is approved,
//!   and is not made again.
//! - One that was closed, by the team or by Tenir, holds for [`QUIET_DAYS`]: a
//!   class gets no other shape while one that it was closed with is not off what
//!   callers send by the margin.
//!
//! Nothing is proposed while the model is not kept or has two versions, a
//! question about it is open, or something of it is being changed.

mod file;
#[cfg(test)]
mod tests;
mod told;
mod words;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::repo::{merged, run};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange, Revision, State};
use tenir_packs::render::model_proof::load::unprovable;
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::parse::from_yaml;
use tenir_record::traffic::{Shape, Traffic};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Name, RecordPath};

use super::beside::as_it_serves;
use super::live::Asked;
use super::live::lengths::{Day, Days, Lengths};
use super::place::{Seen, accepts, as_accepted};
use super::proving::{From, open_since};
use crate::branch::CLOSED_BY_TENIR;
use crate::execute::Checker;
use crate::in_turn::May;
use crate::{Error, Keeper, RecordSource, Status};
use told::{Is, are_apart, cuts, is, is_off, margin, proposed};
use words::{Change, Off};

/// The kind of these changes, which their branches begin with.
const SHAPE: &str = "shape-model/";
/// For how many days one that was closed is not proposed again.
const QUIET_DAYS: i64 = 30;

/// Some classes, each with the shape that a pull request gives it.
type Shapes = Vec<(Name, Shape)>;

/// The last day that is over, and the pull request that is open.
type At = (Option<Timestamp>, Option<u64>);

/// What the keeper remembers of what the callers of one model send.
#[derive(Debug, Default)]
pub(super) struct Sent {
    days: Days,
    /// The shapes that were declined, so that the host is asked once.
    declined: Option<(At, Shapes)>,
    /// A head, and whether nobody but Tenir pushed it.
    ours: Option<(Revision, bool)>,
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
    /// Its file asks for the version that serves, and for no other.
    is_as_asked: bool,
}

/// What the numbers lead to.
#[derive(Debug, Clone, PartialEq)]
enum Turn {
    Nothing,
    /// The one that is open is over.
    Closes,
    /// These classes get these shapes.
    Proposes(Shapes),
}

fn shape_of<'a>(traffic: &'a Traffic, class: &Name) -> Option<&'a Shape> {
    traffic.get(class.as_str()).map(|class| &class.shape)
}

fn find<'a>(shapes: &'a [(Name, Shape)], class: &Name) -> Option<&'a Shape> {
    let found = shapes.iter().find(|(name, _)| name == class);
    found.map(|(_, shape)| shape)
}

/// The answers on all of `days` of a model with one class.
fn answers(days: &[Day]) -> Option<Lengths> {
    let answers: Option<Vec<Lengths>> = days.iter().map(|day| day.answers).collect();
    answers?.into_iter().reduce(Lengths::and)
}

/// What `days`, from the last one, say of a model whose file has `traffic`.
/// `open` are the shapes of the pull request that is open, and `declined` those
/// that are not asked about again.
fn turn(
    traffic: &Traffic,
    open: Option<&[(Name, Shape)]>,
    declined: &[(Name, Shape)],
    days: &[Day],
    most: u32,
) -> Turn {
    let Some(by) = days.first().map(margin) else {
        return Turn::Nothing;
    };
    let mut next = Vec::new();
    for (class, of) in traffic.iter() {
        match is(class, &of.shape, days) {
            Is::Off(sent) => {
                let mut declined = declined.iter().filter(|(name, _)| name == class);
                if declined.any(|(_, declined)| !is_off(declined, &sent, by)) {
                    continue;
                }
                let shape = proposed(&of.shape, &sent, answers(days).as_ref(), by, most);
                next.extend(shape.map(|shape| (class.clone(), shape)));
            }
            // What is proposed for it stands until the numbers tell.
            Is::Unclear if open.is_some_and(|open| find(open, class).is_some()) => {
                return Turn::Nothing;
            }
            Is::Unclear | Is::AsTheFile => {}
        }
    }
    if cuts(traffic, &next, days) {
        // Only the card says how those differ whose calls would get shorter.
        next.retain(|(class, next)| {
            let now = shape_of(traffic, class).map(Shape::longest_call);
            Some(next.longest_call()) >= now
        });
    }
    let has_moved = |open: &[(Name, Shape)]| {
        traffic.iter().any(|(class, now)| {
            let of = |shapes| find(shapes, class).unwrap_or(&now.shape);
            are_apart(of(open), of(&next), by)
        })
    };
    match open {
        None if next.is_empty() => Turn::Nothing,
        Some(_) if next.is_empty() => Turn::Closes,
        Some(open) if !has_moved(open) => Turn::Nothing,
        _ => Turn::Proposes(next),
    }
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
                gets.card.extend(words::card(&off, last));
            }
        }
        if acted || matches!(may, May::Look(_) | May::TakeBack(_)) {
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
            if let Some(why) = sent.days.blind() {
                self.say_once(format!(
                    "how long the calls of {workload} are cannot be read: {why}"
                ));
            }
            self.placing.sends(&workload, sent);
        }
        Some(Serves {
            workload,
            traffic: &dir.workload.model.as_ref()?.traffic,
            most: version.max_model_len,
            days,
            may_ask: is_kept && !is_changed,
            is_as_asked: as_accepted(model, &as_it_serves(model, dir).workload),
        })
    }

    /// The file `path` as `at` has it.
    async fn file_at(&self, at: &str, path: &str) -> Option<String> {
        let history = self.source.history().await.ok()?;
        run(&history, &["show", &format!("{at}:{path}")]).ok()
    }

    /// The shapes that the pull request at `head` changes, each as it was and as
    /// it is there.
    async fn shapes_of(
        &self,
        main: &Revision,
        head: &Revision,
        path: &str,
    ) -> Result<Vec<(Name, Shape, Shape)>, Error> {
        let history = self.source.history().await?;
        let made_on = run(&history, &["merge-base", &main.0, &head.0]);
        let was = match &made_on {
            Ok(made_on) => self.file_at(made_on.trim(), path).await,
            Err(_) => None,
        };
        let is = self.file_at(&head.0, path).await;
        let (was, is) = (was.as_deref(), is.as_deref());
        let Some((was, is)) = was.and_then(traffic_of).zip(is.and_then(traffic_of)) else {
            return Ok(Vec::new());
        };
        let both = was.iter().filter_map(|(class, was)| {
            let is = shape_of(&is, class).filter(|is| **is != was.shape)?;
            Some((class.clone(), was.shape.clone(), is.clone()))
        });
        Ok(both.collect())
    }

    /// The shapes that nobody is asked about again, since a pull request with
    /// them was closed not long ago. `open` is the number of the one that is open.
    async fn declined(
        &self,
        main: &Revision,
        model: &Serves<'_>,
        branch: &str,
        open: Option<u64>,
    ) -> Result<Shapes, Error> {
        let at = (model.days.first().map(|day| day.to), open);
        let sent = self.placing.sent(&model.workload);
        let known = sent.declined.clone();
        self.placing.sends(&model.workload, sent);
        if let Some((_, declined)) = known.filter(|(of, _)| *of == at) {
            return Ok(declined);
        }
        let quiet = jiff::SignedDuration::from_hours(QUIET_DAYS * 24);
        let since = Timestamp::from_jiff(crate::now().as_jiff() - quiet);
        let path = path_of(&model.workload);
        let mut declined = Vec::new();
        for closed in self.host.declined_since(branch, &since).await? {
            let said = self.host.comments(&closed.change).await?;
            let ours = said.iter().filter(|c| c.author == closed.author);
            let mut why = ours
                .map(|c| c.body.as_str())
                .filter(|said| said.starts_with(CLOSED_BY_TENIR));
            let why = why.next_back();
            for (class, _, shape) in self.shapes_of(main, &closed.head, &path).await? {
                if !why.is_some_and(|why| words::leaves_open(why, &class)) {
                    declined.push((class, shape));
                }
            }
        }
        let mut sent = self.placing.sent(&model.workload);
        sent.declined = Some((at, declined.clone()));
        self.placing.sends(&model.workload, sent);
        Ok(declined)
    }

    /// Whether nobody but Tenir pushed the head of `open`. Nothing while the host
    /// cannot say, which it may a little later.
    async fn is_ours(
        &self,
        model: &Serves<'_>,
        open: &ChangeStatus,
    ) -> Result<Option<bool>, Error> {
        let sent = self.placing.sent(&model.workload);
        let known = sent.ours.clone();
        self.placing.sends(&model.workload, sent);
        if let Some((_, is_ours)) = known.filter(|(head, _)| *head == open.head) {
            return Ok(Some(is_ours));
        }
        let Some(pushers) = self.host.pushers(&open.change).await? else {
            return Ok(None);
        };
        let mut pushers = pushers.iter();
        let is_ours = pushers.all(|by| by.eq_ignore_ascii_case(&open.author));
        let mut sent = self.placing.sent(&model.workload);
        sent.ours = Some((open.head.clone(), is_ours));
        self.placing.sends(&model.workload, sent);
        Ok(Some(is_ours))
    }

    /// The change that gives `model` the shapes of `next`, or nothing where its
    /// file does not take them, or a proof could not send such calls.
    fn change_of(
        &self,
        from: &From<'_>,
        model: &Serves<'_>,
        next: &[(Name, Shape)],
        branch: &str,
    ) -> Option<NewChange> {
        let (workload, path) = (&model.workload, path_of(&model.workload));
        let bytes = from.record.files.get(&path)?;
        let text = String::from_utf8(bytes.clone()).ok()?;
        let shapes = next.iter().filter_map(|(class, next)| {
            let now = shape_of(model.traffic, class)?;
            (now != next).then_some((class, now, next))
        });
        let shapes: Vec<(&Name, &Shape, &Shape)> = shapes.collect();
        let text = file::with_shapes(&text, &shapes);
        let text = text
            .filter(|text| traffic_of(text).is_some_and(|traffic| unprovable(&traffic).is_none()));
        let Some(text) = text else {
            self.say_once(format!(
                "the shapes that the callers of {workload} send cannot be written into its file"
            ));
            return None;
        };
        let changes = off(model).into_iter().filter_map(|off| {
            let next = find(next, off.class)?;
            Some(Change { off, next })
        });
        let changes: Vec<Change<'_>> = changes.collect();
        Some(NewChange {
            branch: branch.to_owned(),
            title: words::title(workload),
            body: words::body(
                workload,
                &path,
                model.traffic,
                &changes,
                &model.days,
                answers(&model.days).as_ref(),
                model.most,
            ),
            files: Files::from([(path, Some(text.into_bytes()))]),
        })
    }

    /// Opens a pull request for `model` from `branch`, where the numbers lead to
    /// one that was not declined.
    async fn proposes(
        &self,
        from: &From<'_>,
        model: &Serves<'_>,
        branch: String,
    ) -> Result<Option<Status>, Error> {
        let turn = |declined: &[_]| turn(model.traffic, None, declined, &model.days, model.most);
        if !model.may_ask || turn(&[]) == Turn::Nothing {
            return Ok(None);
        }
        let declined = self.declined(from.head, model, &branch, None).await?;
        let Turn::Proposes(next) = turn(&declined) else {
            return Ok(None);
        };
        let Some(change) = self.change_of(from, model, &next, &branch) else {
            return Ok(None);
        };
        // What is open now may be closed on this very day.
        let mut sent = self.placing.sent(&model.workload);
        sent.declined = None;
        self.placing.sends(&model.workload, sent);
        // One that the list of those that are open does not have yet.
        let last = self.host.find_change(&branch).await?;
        if last.is_some_and(|last| last.state == State::Open) {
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

    /// Carries `open`, the pull request for `model`, one step on.
    async fn goes_on(
        &self,
        from: &From<'_>,
        may: &May,
        model: &Serves<'_>,
        open: &ChangeStatus,
    ) -> Result<Option<Status>, Error> {
        let path = path_of(&model.workload);
        let pushed = self.is_ours(model, open).await?;
        let is_ours = pushed == Some(true);
        let shapes = self.shapes_of(from.head, &open.head, &path).await?;
        if is_ours && shapes.is_empty() {
            // It cannot be read now.
            return Ok(None);
        }
        // Of one that somebody else pushed to, nothing is Tenir's to change.
        let mut next = Turn::Nothing;
        if is_ours {
            let edited = shapes.iter().filter(|(class, was, _)| {
                // The team's own word about this class.
                shape_of(model.traffic, class) != Some(was)
            });
            let edited: Vec<&Name> = edited.map(|(class, ..)| class).collect();
            if !edited.is_empty() {
                let why = words::edited(&model.workload.team, &edited);
                return self.close_shape(open, &why).await.map(|()| None);
            }
        }
        let shapes: Shapes = shapes.into_iter().map(|(n, _, is)| (n, is)).collect();
        if is_ours && model.may_ask {
            let turn = |declined: &[_]| {
                let (traffic, days) = (model.traffic, &model.days);
                turn(traffic, Some(&shapes), declined, days, model.most)
            };
            next = turn(&[]);
            if matches!(next, Turn::Proposes(_)) {
                let number = Some(open.change.number);
                let branch = &open.change.branch;
                next = turn(&self.declined(from.head, model, branch, number).await?);
            }
        }
        if next == Turn::Closes {
            let why = words::back(&model.days);
            return self.close_shape(open, &why).await.map(|()| None);
        }
        // As it is proposed now, on main as that is now.
        let as_it_is = || {
            let mut change = self.change_of(from, model, &shapes, &open.change.branch)?;
            // Its text stays, with the numbers that it was made by.
            change.body = String::new();
            Some(change)
        };
        let mut fits = true;
        if self.host.behind(&open.head).await? {
            let files = if is_ours {
                as_it_is().map(|change| change.files)
            } else {
                // All that they pushed, as it goes into main.
                let history = self.source.history().await?;
                let into = merged(&history, &from.head.0, &open.head.0)?;
                let mut files = Files::new();
                for path in open.paths.iter().chain(&open.moved_from) {
                    let theirs = match &into {
                        Some(into) => self.file_at(&into.0, path).await,
                        None => None,
                    };
                    files.insert(path.clone(), theirs.map(String::into_bytes));
                }
                Some(files)
            };
            let Some(files) = files else {
                return Ok(None);
            };
            fits = self.fits(from.record, from.head, open, &files).await?;
            if !fits && !is_ours {
                let who = match pushed {
                    Some(_) => "does not write over what somebody else pushed there",
                    None => "could not see who pushed there, so it writes over nothing",
                };
                self.say_once(format!(
                    "#{} was judged on another main or conflicts with it, and Tenir {who}: bring main into it",
                    open.change.number
                ));
            }
        }
        let passed = open.gate == Gate::Passed;
        if passed && !model.is_as_asked {
            // Another shape would have a version tried again that was left out.
            self.say_once(format!(
                "#{} waits while the file of {} asks for another version than the one that serves",
                open.change.number, model.workload
            ));
        }
        if *may == May::Move && passed && fits && model.is_as_asked {
            let revision = self.host.merge(&open.change).await?;
            return Ok(Some(Status::Merged {
                change: open.change.number,
                revision: revision.0,
            }));
        }
        let again = match next {
            Turn::Proposes(next) => self.change_of(from, model, &next, &open.change.branch),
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
