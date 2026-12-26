// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The local host, for the suite: a bare repository on disk, pull requests
//! as branches with their metadata beside it, the gate run in this process,
//! and approvals that the test gives. The gate judges each time a pull
//! request is read, or, as GitHub's workflow does, only when it runs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tenir_record::RecordPath;
use tenir_record::values::Timestamp;

use crate::gate_run::GateRun;
use crate::repo::{Identity, Workdir, run};
use crate::{
    AlreadyOpen, Brought, ChangeRef, ChangeStatus, Changed, Comment, Declined, Error, Files, Gate,
    GitHost, NewChange, Revision, State, is_under,
};

pub const MAIN: &str = "main";

/// What the gate sees of a change.
pub struct GateInput<'a> {
    /// The bare repository.
    pub repository: &'a Path,
    pub base: &'a Revision,
    pub head: &'a Revision,
    pub actor: &'a str,
    /// Who pushed to it: whoever opened it, and each who pushed onto it
    /// since.
    pub pushers: &'a [String],
    pub approvals: &'a [String],
    pub paths: &'a [String],
}

pub type GateFn = dyn Fn(&GateInput<'_>) -> Gate + Send + Sync;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pull {
    number: u64,
    branch: String,
    title: String,
    body: String,
    state: State,
    approvals: Vec<String>,
    comments: Vec<Comment>,
    /// Who opened it; the host's actor when empty.
    #[serde(default)]
    author: String,
    /// Who pushed to its branch. The opener, who pushed its first commit,
    /// counts whether or not it is here.
    #[serde(default)]
    pushed: Vec<String>,
    /// When it was merged, once it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_at: Option<Timestamp>,
    /// When it was closed without a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_at: Option<Timestamp>,
    /// The commit its merge made on the main branch, once it is merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_as: Option<Revision>,
    /// The gate's last verdict and the head it judged, when the gate judges
    /// only when it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<(Revision, Gate)>,
    /// Its branch's head as it was last opened or pushed to: a closed pull
    /// request keeps it when its branch is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head: Option<Revision>,
    /// Main's head as the branch was last opened or pushed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<Revision>,
    /// The heads at which the gate was asked to run again, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gate_runs: Vec<Revision>,
}

impl Pull {
    /// Counts `login` among who pushed.
    fn pushed_by(&mut self, login: &str) {
        if !self.pushed.iter().any(|p| p.eq_ignore_ascii_case(login)) {
            self.pushed.push(login.to_owned());
        }
    }
}

pub struct LocalHost {
    bare: PathBuf,
    pulls: PathBuf,
    work: Workdir,
    actor: String,
    gate: Box<GateFn>,
    lock: Mutex<()>,
    /// Whether the gate judges only when it runs, as GitHub's does.
    on_runs: bool,
    /// Why the gate judges nothing now, as when the account that pays for
    /// its runs is at its limit.
    stands_still: Mutex<Option<GateRun>>,
    /// What the host says of who brought a commit, in place of what it
    /// knows.
    said: Mutex<BTreeMap<String, Option<Brought>>>,
    /// The pull requests whose comments the host refuses, as a host that
    /// fails would.
    refuses: Mutex<std::collections::BTreeSet<u64>>,
    /// The pull requests whose comments the host does not let be read, as
    /// a host that fails a read.
    unread: Mutex<std::collections::BTreeSet<u64>>,
    /// How many times the comments of each pull request were read.
    comments_read: Mutex<BTreeMap<u64, usize>>,
    /// What a pull request's status says when the gate fails it, in place of
    /// the gate's report.
    title: Option<String>,
}

/// A pull request as the gate sees it now.
struct Seen {
    base: Revision,
    head: Revision,
    changed: Changed,
    author: String,
    pushers: Vec<String>,
}

/// What a pull request of `head` into `base` changes.
pub fn changed(repository: &Path, base: &str, head: &str) -> Result<Changed, Error> {
    let range = format!("{base}...{head}");
    let diff = run(repository, &["diff", "--name-status", "-M", "-z", &range])?;
    let mut changed = Changed::default();
    let mut parts = diff.split('\0');
    while let (Some(how), Some(path)) = (parts.next(), parts.next()) {
        if how.starts_with('R')
            && let Some(now) = parts.next()
        {
            changed.moved_from.push(path.to_owned());
            changed.paths.push(now.to_owned());
        } else {
            changed.paths.push(path.to_owned());
        }
    }
    Ok(changed)
}

impl LocalHost {
    /// Creates a host under `root`: a bare repository, `record.git`, whose
    /// main branch holds `files`, a working copy and the pull requests' metadata.
    pub fn create(
        root: &Path,
        files: &Files,
        actor: &str,
        identity: Identity,
        gate: Box<GateFn>,
    ) -> Result<Self, Error> {
        let bare = root.join("record.git");
        std::fs::create_dir_all(&bare)?;
        run(&bare, &["init", "-q", "--bare", "--initial-branch", MAIN])?;
        // A push starts a clean-up in the background, which moves objects while
        // a clone of the same folder reads them.
        run(&bare, &["config", "receive.autogc", "false"])?;
        let seed = root.join("seed");
        std::fs::create_dir_all(&seed)?;
        run(&seed, &["init", "-q", "--initial-branch", MAIN])?;
        let seeded = Workdir::open(&seed, identity.clone());
        seeded.commit(files, "The record")?;
        run(&seed, &["push", "-q", &bare.display().to_string(), MAIN])?;
        std::fs::remove_dir_all(&seed)?;
        std::fs::create_dir_all(root.join("pulls"))?;
        Self::open(root, actor, identity, gate)
    }

    /// Opens a host that `create` made.
    pub fn open(
        root: &Path,
        actor: &str,
        identity: Identity,
        gate: Box<GateFn>,
    ) -> Result<Self, Error> {
        let bare = root.join("record.git");
        let work_dir = root.join("work");
        let work = if work_dir.exists() {
            Workdir::open(&work_dir, identity)
        } else {
            Workdir::clone(&bare.display().to_string(), &work_dir, identity)?
        };
        Ok(Self {
            bare,
            pulls: root.join("pulls"),
            work,
            actor: actor.to_owned(),
            gate,
            lock: Mutex::new(()),
            on_runs: false,
            stands_still: Mutex::new(None),
            said: Mutex::new(BTreeMap::new()),
            refuses: Mutex::new(std::collections::BTreeSet::new()),
            unread: Mutex::new(std::collections::BTreeSet::new()),
            comments_read: Mutex::new(BTreeMap::new()),
            title: None,
        })
    }

    /// The same host, its gate judging as GitHub's workflow does: when a
    /// pull request opens or is pushed to, when main moves, and when it is
    /// asked to run again. Between those its last verdict stands, so an
    /// approval alone changes nothing.
    #[must_use]
    pub fn judging_on_runs(mut self) -> Self {
        self.on_runs = true;
        self
    }

    /// From now on no run of the gate judges anything, for the reason given,
    /// or its runs judge again. What it has not judged meanwhile stays so
    /// until it runs again.
    pub fn gate_stands_still(&self, why: Option<GateRun>) {
        *self.stands_still.lock().expect("the gate") = why;
    }

    /// The same host, where a status says `title` of every change that the
    /// gate fails, as GitHub says the title of the check. The gate's report
    /// is what [`GitHost::gate_report`] reads.
    #[must_use]
    pub fn failing_as(mut self, title: &str) -> Self {
        self.title = Some(title.to_owned());
        self
    }

    /// The heads at which the gate was asked to run again on a pull
    /// request, oldest first.
    pub fn gate_runs(&self, change: &ChangeRef) -> Result<Vec<Revision>, Error> {
        let _held = self.lock.lock().expect("the lock");
        Ok(self.load(change.number)?.gate_runs)
    }

    /// From now on, says `brought` of who brought `revision`, in place of
    /// what it knows: `None` as GitHub does of a merge it has not tied to
    /// its pull request yet, and a login for a push it names.
    pub fn say_brought(&self, revision: &str, brought: Option<Brought>) {
        self.said
            .lock()
            .expect("what is said")
            .insert(revision.to_owned(), brought);
    }

    /// How many times the comments of `change` were read.
    pub fn comments_read(&self, change: &ChangeRef) -> usize {
        self.comments_read
            .lock()
            .expect("the reads")
            .get(&change.number)
            .copied()
            .unwrap_or(0)
    }

    /// Refuses every comment on `change` from now on, or takes them again.
    pub fn refuse_comments(&self, change: &ChangeRef, refuse: bool) {
        let mut refuses = self.refuses.lock().expect("the refusals");
        if refuse {
            refuses.insert(change.number);
        } else {
            refuses.remove(&change.number);
        }
    }

    /// Fails every read of `change`'s comments from now on, or reads them
    /// again.
    pub fn refuse_reading_comments(&self, change: &ChangeRef, refuse: bool) {
        let mut unread = self.unread.lock().expect("the refusals");
        if refuse {
            unread.insert(change.number);
        } else {
            unread.remove(&change.number);
        }
    }

    /// Says again what it knows of who brought `revision`.
    pub fn say_what_it_knows(&self, revision: &str) {
        self.said.lock().expect("what is said").remove(revision);
    }

    /// Where clients, such as the GitOps engine, clone the record from.
    pub fn repository(&self) -> &Path {
        &self.bare
    }

    /// Approves a pull request as `login`.
    pub fn approve(&self, change: &ChangeRef, login: &str) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        if !pull.approvals.iter().any(|a| a == login) {
            pull.approvals.push(login.to_owned());
        }
        self.save(&pull)
    }

    /// Closes a pull request without merging it.
    pub fn close(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        pull.state = State::Closed;
        pull.closed_at = Some(Timestamp::now());
        self.save(&pull)
    }

    /// Opens a closed pull request again, as a person does on GitHub: while
    /// its branch is there as it was, and no other pull request is open
    /// from it.
    pub fn reopen(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        let refuse = |why: &str| {
            Err(Error::Host(format!(
                "pull request #{} cannot be reopened: {why}",
                change.number
            )))
        };
        if pull.state != State::Closed {
            return refuse("it is not closed");
        }
        if self.revision(&pull.branch).ok() != pull.head {
            return refuse("its branch is gone, or is not as it was");
        }
        for number in self.numbers()? {
            let other = self.load(number)?;
            if other.branch == pull.branch && other.state == State::Open {
                return refuse("another is open from its branch");
            }
        }
        pull.state = State::Open;
        pull.closed_at = None;
        self.run(&mut pull)?;
        self.save(&pull)
    }

    /// Moves main to `revision`, as a person's force push does.
    pub fn move_main(&self, revision: &Revision) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        run(
            &self.bare,
            &["update-ref", &format!("refs/heads/{MAIN}"), &revision.0],
        )
        .map(drop)
    }

    /// Keeps what the host knows of a push to a pull request's branch: its
    /// head, and main's then.
    fn pushed(&self, pull: &mut Pull) -> Result<(), Error> {
        pull.head = Some(self.revision(&pull.branch)?);
        pull.base = Some(self.revision(MAIN)?);
        Ok(())
    }

    /// Opens a pull request as `author`, as a person does on GitHub: what an
    /// earlier request left on the branch is dealt with as there.
    pub fn open_change_as(&self, change: NewChange, author: &str) -> Result<ChangeRef, Error> {
        let _held = self.lock.lock().expect("the lock");
        self.make_way(&change)?;
        self.open_new(change, author)
    }

    /// Makes way for a person's request on its branch: an open pull request
    /// answers it, a branch that a pull request which is over left behind
    /// goes, and one that holds other commits stays.
    fn make_way(&self, change: &NewChange) -> Result<(), Error> {
        let mut over = BTreeMap::new();
        for number in self.numbers()? {
            let pull = self.load(number)?;
            if pull.branch != change.branch {
                continue;
            }
            if pull.state != State::Open {
                over.extend(pull.head.map(|head| (head, number)));
                continue;
            }
            let head = self.revision(&pull.branch)?;
            let mut files = Files::new();
            for path in change.files.keys() {
                let at = format!("{}:{path}", head.0);
                let there = run(&self.bare, &["cat-file", "-e", &at]).is_ok();
                let text = there
                    .then(|| run(&self.bare, &["show", &at]))
                    .transpose()?
                    .map(String::into_bytes);
                files.insert(path.clone(), text);
            }
            return Err(Error::AlreadyOpen(Box::new(AlreadyOpen {
                number,
                url: None,
                title: pull.title,
                author: pull.author,
                head,
                files,
            })));
        }
        let Ok(tip) = self.revision(&change.branch) else {
            return Ok(());
        };
        let beyond = run(
            &self.bare,
            &["rev-list", "--count", &tip.0, &format!("^{MAIN}")],
        )?;
        if let Some(number) = over.get(&tip) {
            // As GitHub does, the pull request keeps its commits.
            let kept = format!("refs/pull/{number}/head");
            run(&self.bare, &["update-ref", &kept, &tip.0])?;
        }
        if over.contains_key(&tip) || beyond.trim() == "0" {
            return self.work.delete_remote(&change.branch);
        }
        Err(Error::HoldsWork {
            branch: change.branch.clone(),
            url: None,
        })
    }

    /// Opens a pull request from a branch that is not there yet.
    fn open_new(&self, change: NewChange, author: &str) -> Result<ChangeRef, Error> {
        self.work.fetch()?;
        self.work.branch_from(&change.branch, MAIN)?;
        self.work.commit(&change.files, &change.title)?;
        self.work.push(&change.branch)?;
        let number = self.numbers()?.last().copied().unwrap_or(0) + 1;
        let mut pull = Pull {
            number,
            branch: change.branch.clone(),
            title: change.title,
            body: change.body,
            state: State::Open,
            approvals: Vec::new(),
            comments: Vec::new(),
            author: author.to_owned(),
            pushed: vec![author.to_owned()],
            merged_at: None,
            closed_at: None,
            merged_as: None,
            verdict: None,
            head: None,
            base: None,
            gate_runs: Vec::new(),
        };
        self.pushed(&mut pull)?;
        self.run(&mut pull)?;
        self.save(&pull)?;
        Ok(ChangeRef {
            number,
            branch: change.branch,
        })
    }

    /// Adds a commit of `files` to a pull request's branch as `login`, as a
    /// person who pushes onto it does, and counts them among who pushed.
    pub fn push_to_change_as(
        &self,
        change: &ChangeRef,
        files: Files,
        login: &str,
    ) -> Result<(), Error> {
        self.push(change, files, login, None)
    }

    /// The same, only while the branch is still at `head`: otherwise it
    /// commits nothing, and says that the pull request changed.
    pub fn push_to_change_on(
        &self,
        change: &ChangeRef,
        files: Files,
        login: &str,
        head: &Revision,
    ) -> Result<(), Error> {
        self.push(change, files, login, Some(head))
    }

    fn push(
        &self,
        change: &ChangeRef,
        files: Files,
        login: &str,
        on: Option<&Revision>,
    ) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        if let Some(on) = on
            && self.revision(&pull.branch)? != *on
        {
            let at = format!("pull request #{}", change.number);
            return Err(Error::Host(crate::drafted::head_moved_words(&at)));
        }
        self.work.fetch()?;
        self.work.checkout(&pull.branch)?;
        // A push that changes nothing is not made: on GitHub it would run
        // the gate again, and here it would count its pusher.
        if self
            .work
            .commit_changes(&files, &format!("{} (more)", pull.title))?
            .is_none()
        {
            return Ok(());
        }
        self.work.push(&pull.branch)?;
        pull.pushed_by(login);
        self.pushed(&mut pull)?;
        self.run(&mut pull)?;
        self.save(&pull)
    }

    /// Brings main into the branch of `change` with a merge, as `login`
    /// would with GitHub's "Update branch": the gate then judges the pull
    /// request's own changes over main as it is. Whether it moved the
    /// branch: a branch that holds main already is left as it is. A merge
    /// that stops on a conflict is aborted and nothing is pushed: the error
    /// says to bring main in by hand.
    pub fn bring_main_as(&self, change: &ChangeRef, login: &str) -> Result<bool, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        self.work.fetch()?;
        self.work.checkout(&pull.branch)?;
        let before = self.work.rev_parse("HEAD")?;
        let after = match self
            .work
            .merge(MAIN, &format!("Merge branch '{MAIN}' into {}", pull.branch))
        {
            Ok(after) => after,
            Err(Error::Conflict(_)) => {
                return Err(Error::Host(conflict_words(change.number)));
            }
            Err(e) => return Err(e),
        };
        if after == before {
            return Ok(false);
        }
        self.work.push(&pull.branch)?;
        pull.pushed_by(login);
        self.pushed(&mut pull)?;
        self.run(&mut pull)?;
        self.save(&pull)?;
        Ok(true)
    }

    /// Comments on a pull request as `author`, as a person would on the
    /// host.
    pub fn comment_as(&self, change: &ChangeRef, author: &str, body: &str) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        pull.comments.push(Comment::new(author, body));
        self.save(&pull)
    }

    /// Edits the comment at `index`, the oldest first, as `editor`, as
    /// anyone who may write to a repository on GitHub may edit any comment,
    /// Tenir's own included. As on the host, the body is then `editor`'s:
    /// the comment counts as its author's no longer, unless its author
    /// edits it.
    pub fn edit_comment_as(
        &self,
        change: &ChangeRef,
        index: usize,
        editor: &str,
        body: &str,
    ) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        let comment = pull.comments.get_mut(index).ok_or_else(|| {
            Error::Host(format!(
                "pull request #{} has no comment {index}",
                change.number
            ))
        })?;
        let posted_by = comment.posted_by.take();
        let posted_by = posted_by.unwrap_or_else(|| comment.author.clone());
        comment.posted_by = Some(posted_by).filter(|by| by != editor);
        comment.author = editor.to_owned();
        comment.body = body.to_owned();
        self.save(&pull)
    }

    fn path(&self, number: u64) -> PathBuf {
        self.pulls.join(format!("{number}.json"))
    }

    fn load(&self, number: u64) -> Result<Pull, Error> {
        let text =
            std::fs::read_to_string(self.path(number)).map_err(|_| Error::NoSuchChange(number))?;
        serde_json::from_str(&text).map_err(|e| Error::Host(format!("pull request #{number}: {e}")))
    }

    fn save(&self, pull: &Pull) -> Result<(), Error> {
        let text = serde_json::to_string_pretty(pull).map_err(|e| Error::Host(e.to_string()))?;
        std::fs::write(self.path(pull.number), text)?;
        Ok(())
    }

    fn numbers(&self) -> Result<Vec<u64>, Error> {
        let mut numbers: Vec<u64> = std::fs::read_dir(&self.pulls)?
            .filter_map(|e| e.ok()?.path().file_stem()?.to_str()?.parse().ok())
            .collect();
        numbers.sort_unstable();
        Ok(numbers)
    }

    fn revision(&self, branch: &str) -> Result<Revision, Error> {
        let out = run(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")])?;
        Ok(Revision(out.trim().to_owned()))
    }

    fn seen(&self, pull: &Pull) -> Result<Seen, Error> {
        let base = self.revision(MAIN)?;
        let head = match (self.revision(&pull.branch), &pull.head) {
            (Err(_), Some(head)) if pull.state != State::Open => head.clone(),
            (head, _) => head?,
        };
        let changed = changed(&self.bare, &base.0, &head.0)?;
        let author = if pull.author.is_empty() {
            self.actor.clone()
        } else {
            pull.author.clone()
        };
        let mut pushers = vec![author.clone()];
        for login in &pull.pushed {
            if !pushers.iter().any(|p| p.eq_ignore_ascii_case(login)) {
                pushers.push(login.clone());
            }
        }
        Ok(Seen {
            base,
            head,
            changed,
            author,
            pushers,
        })
    }

    fn judge(&self, pull: &Pull, seen: &Seen) -> Gate {
        (self.gate)(&GateInput {
            repository: &self.bare,
            base: &seen.base,
            head: &seen.head,
            actor: &seen.author,
            pushers: &seen.pushers,
            approvals: &pull.approvals,
            paths: &seen.changed.paths,
        })
    }

    /// A run of the gate on an open pull request, when the gate judges only
    /// when it runs: its verdict is kept with the head it judged.
    fn run(&self, pull: &mut Pull) -> Result<(), Error> {
        let judges = self.stands_still.lock().expect("the gate").is_none();
        if self.on_runs && judges && pull.state == State::Open {
            let seen = self.seen(pull)?;
            pull.verdict = Some((seen.head.clone(), self.judge(pull, &seen)));
        }
        Ok(())
    }

    /// What the gate says of a pull request now.
    fn verdict(&self, pull: &Pull, seen: &Seen) -> Gate {
        match pull.state {
            State::Open if self.on_runs => match &pull.verdict {
                Some((judged, gate)) if *judged == seen.head => gate.clone(),
                _ => Gate::Pending,
            },
            State::Open => self.judge(pull, seen),
            State::Merged | State::Closed => Gate::Pending,
        }
    }

    fn status(&self, pull: &Pull) -> Result<ChangeStatus, Error> {
        let seen = self.seen(pull)?;
        let gate = match (self.verdict(pull, &seen), &self.title) {
            (Gate::Failed { .. }, Some(title)) => Gate::Failed {
                summary: title.clone(),
            },
            (gate, _) => gate,
        };
        Ok(ChangeStatus {
            change: ChangeRef {
                number: pull.number,
                branch: pull.branch.clone(),
            },
            title: pull.title.clone(),
            author: seen.author,
            state: pull.state,
            head: seen.head,
            base: pull.base.clone().unwrap_or_default(),
            gate,
            approvals: pull.approvals.clone(),
            paths: seen.changed.paths,
            moved_from: seen.changed.moved_from,
            merged_at: pull.merged_at,
        })
    }
}

impl GitHost for LocalHost {
    async fn head(&self) -> Result<Revision, Error> {
        let _held = self.lock.lock().expect("the lock");
        self.revision(MAIN)
    }

    async fn open_change(&self, change: NewChange) -> Result<ChangeRef, Error> {
        let _held = self.lock.lock().expect("the lock");
        self.open_new(change, &self.actor)
    }

    async fn push_to_change(&self, change: &ChangeRef, files: Files) -> Result<(), Error> {
        self.push_to_change_as(change, files, &self.actor)
    }

    async fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(on.number)?;
        if pull.state != State::Open || pull.branch != change.branch {
            return Err(Error::Host(format!(
                "#{} is {:?} from {}, not open from {}",
                pull.number, pull.state, pull.branch, change.branch
            )));
        }
        self.work.fetch()?;
        self.work.branch_from(&pull.branch, MAIN)?;
        self.work.commit(&change.files, &change.title)?;
        self.work.push_replacing(&pull.branch, head)?;
        pull.title = change.title;
        if !change.body.is_empty() {
            pull.body = change.body;
        }
        pull.approvals.clear();
        pull.pushed_by(&self.actor);
        self.pushed(&mut pull)?;
        self.run(&mut pull)?;
        self.save(&pull)
    }

    async fn behind(&self, head: &Revision) -> Result<bool, Error> {
        let _held = self.lock.lock().expect("the lock");
        let missing = run(
            &self.bare,
            &["rev-list", "--count", &format!("{}..{MAIN}", head.0)],
        )?;
        Ok(missing.trim() != "0")
    }

    async fn made_on_main(&self, change: &ChangeStatus) -> Result<Option<bool>, Error> {
        let _held = self.lock.lock().expect("the lock");
        if change.base.0.is_empty() {
            return Ok(None);
        }
        let made_on = run(&self.bare, &["merge-base", &change.base.0, &change.head.0])?;
        let beyond = run(
            &self.bare,
            &["rev-list", "--count", made_on.trim(), &format!("^{MAIN}")],
        )?;
        Ok(Some(beyond.trim() == "0"))
    }

    async fn change(&self, change: &ChangeRef) -> Result<ChangeStatus, Error> {
        let _held = self.lock.lock().expect("the lock");
        let pull = self.load(change.number)?;
        self.status(&pull)
    }

    async fn gate_report(&self, change: &ChangeStatus) -> Result<Option<String>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let pull = self.load(change.change.number)?;
        Ok(match self.verdict(&pull, &self.seen(&pull)?) {
            Gate::Failed { summary } => Some(summary),
            Gate::Pending | Gate::Passed => None,
        })
    }

    async fn find_change(&self, branch: &str) -> Result<Option<ChangeStatus>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut found = None;
        for number in self.numbers()? {
            let pull = self.load(number)?;
            if pull.branch == branch {
                found = Some(pull);
            }
        }
        found.map(|pull| self.status(&pull)).transpose()
    }

    async fn declined_since(
        &self,
        branch: &str,
        since: &Timestamp,
    ) -> Result<Vec<Declined>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut declined = Vec::new();
        for number in self.numbers()? {
            let pull = self.load(number)?;
            let is_late = pull.closed_at.as_ref().is_some_and(|at| at >= since);
            if pull.branch == branch && pull.state == State::Closed && is_late {
                declined.push(Declined {
                    author: self.seen(&pull)?.author,
                    change: ChangeRef {
                        number,
                        branch: pull.branch,
                    },
                    head: pull.head.unwrap_or_default(),
                });
            }
        }
        Ok(declined)
    }

    async fn pushers(&self, change: &ChangeRef) -> Result<Option<Vec<String>>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let pull = self.load(change.number)?;
        Ok(Some(self.seen(&pull)?.pushers))
    }

    async fn has_branch(&self, branch: &str) -> Result<bool, Error> {
        let _held = self.lock.lock().expect("the lock");
        self.work.remote_has(branch)
    }

    async fn delete_branch(&self, branch: &str) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        self.work.delete_remote(branch)
    }

    async fn open_changes(&self, under: &RecordPath) -> Result<Vec<ChangeStatus>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut open = Vec::new();
        for number in self.numbers()? {
            let pull = self.load(number)?;
            if pull.state != State::Open {
                continue;
            }
            let status = self.status(&pull)?;
            if status.paths.iter().any(|p| is_under(p, under)) {
                open.push(status);
            }
        }
        Ok(open)
    }

    async fn all_open_changes(&self) -> Result<Vec<ChangeStatus>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut open = Vec::new();
        for number in self.numbers()? {
            let pull = self.load(number)?;
            if pull.state == State::Open {
                open.push(self.status(&pull)?);
            }
        }
        Ok(open)
    }

    async fn comments(&self, change: &ChangeRef) -> Result<Vec<Comment>, Error> {
        *self
            .comments_read
            .lock()
            .expect("the reads")
            .entry(change.number)
            .or_insert(0) += 1;
        if self
            .unread
            .lock()
            .expect("the refusals")
            .contains(&change.number)
        {
            return Err(Error::Host(format!(
                "the comments of pull request #{} cannot be read now",
                change.number
            )));
        }
        let _held = self.lock.lock().expect("the lock");
        Ok(self.load(change.number)?.comments)
    }

    async fn merge(&self, change: &ChangeRef) -> Result<Revision, Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        let status = self.status(&pull)?;
        let refuse = |why: String| Error::NotMergeable {
            number: change.number,
            why,
        };
        match (&status.state, &status.gate) {
            (State::Open, Gate::Passed) => {}
            (State::Open, Gate::Failed { summary }) => {
                return Err(refuse(format!("the gate failed: {summary}")));
            }
            (State::Open, Gate::Pending) => return Err(refuse("the gate has not run".into())),
            (state, _) => return Err(refuse(format!("it is {state:?}").to_lowercase())),
        }
        self.work.fetch()?;
        self.work.checkout(MAIN)?;
        let merged = self.work.merge(
            &pull.branch,
            &format!(
                "Merge pull request #{} from {}\n\n{}",
                pull.number, pull.branch, pull.title
            ),
        )?;
        self.work.push(MAIN)?;
        pull.state = State::Merged;
        pull.merged_at = Some(Timestamp::now());
        pull.merged_as = Some(merged.clone());
        self.save(&pull)?;
        // Main moved, so GitHub's workflow judges every open pull request
        // again.
        if self.on_runs {
            for number in self.numbers()? {
                let mut other = self.load(number)?;
                if other.state == State::Open {
                    self.run(&mut other)?;
                    self.save(&other)?;
                }
            }
        }
        Ok(merged)
    }

    /// As on GitHub, a merged pull request stays merged.
    async fn close_change(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        if pull.state == State::Merged {
            return Err(Error::Host(format!(
                "pull request #{} is merged, so it cannot be closed",
                pull.number
            )));
        }
        pull.state = State::Closed;
        pull.closed_at = Some(Timestamp::now());
        self.save(&pull)
    }

    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        if self
            .refuses
            .lock()
            .expect("the refusals")
            .contains(&change.number)
        {
            return Err(Error::Host(format!(
                "pull request #{} takes no comment now",
                change.number
            )));
        }
        // As GitHub does.
        if body.chars().count() > crate::COMMENT_CHARS_MAX {
            return Err(Error::Host(format!(
                "the comment is longer than {} characters",
                crate::COMMENT_CHARS_MAX
            )));
        }
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        pull.comments.push(Comment::new(&self.actor, body));
        self.save(&pull)
    }

    /// The pull request merged as `revision`. A commit pushed straight to
    /// main has none, and this host cannot say who pushed it.
    async fn brought(&self, revision: &Revision) -> Result<Option<Brought>, Error> {
        if let Some(said) = self.said.lock().expect("what is said").get(&revision.0) {
            return Ok(said.clone());
        }
        let _held = self.lock.lock().expect("the lock");
        for number in self.numbers()? {
            let pull = self.load(number)?;
            if pull.merged_as.as_ref() != Some(revision) {
                continue;
            }
            let actor = if pull.author.is_empty() {
                self.actor.clone()
            } else {
                pull.author.clone()
            };
            let mut pushers = vec![actor.clone()];
            for login in &pull.pushed {
                if !pushers.iter().any(|p| p.eq_ignore_ascii_case(login)) {
                    pushers.push(login.clone());
                }
            }
            return Ok(Some(Brought {
                actor,
                pushers: Some(pushers),
                approvals: pull.approvals.clone(),
                at: pull.merged_at,
                change: Some(pull.number),
                from: None,
                made_on: pull.base.as_ref().map(|base| base.0.clone()),
            }));
        }
        Ok(None)
    }

    /// Keeps the request, and runs the gate when it judges only when it
    /// runs; otherwise every read of the pull request judges it already.
    async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
        let _held = self.lock.lock().expect("the lock");
        let mut pull = self.load(change.number)?;
        pull.gate_runs.push(self.revision(&pull.branch)?);
        self.run(&mut pull)?;
        self.save(&pull)
    }

    /// Why its gate stands still, of a pull request it has not judged, or was
    /// asked to judge again.
    async fn gate_run(&self, change: &ChangeStatus) -> Result<Option<GateRun>, Error> {
        let _held = self.lock.lock().expect("the lock");
        let waits = change.gate == Gate::Pending
            || self
                .load(change.change.number)?
                .gate_runs
                .contains(&change.head);
        let why = self.stands_still.lock().expect("the gate").clone();
        Ok(why.filter(|_| waits))
    }
}

/// What `tenir accept` says when main cannot be brought into a declaration
/// without a conflict.
pub fn conflict_words(number: u64) -> String {
    format!(
        "main cannot be brought into pull request #{number}: its changes and main's conflict. Bring main into its branch by hand, resolving the conflict, then accept again; nothing was pushed, and the checkout is as it was"
    )
}
