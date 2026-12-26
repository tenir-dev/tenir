// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! GitHub, as Tenir's app: it signs in as the app's installation on the
//! record repository, pushes branches through git with the installation's
//! token, and reads and merges pull requests through the REST API. A pull
//! request merges only when the check `tenir/verify`, which another app
//! posts, has passed at its head.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use octocrab::service::middleware::retry::{RateLimitMetrics, RetryConfig};
use octocrab::{OctoBody, Octocrab, Page};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Value, json};
use tenir_record::RecordPath;
use tenir_record::values::Timestamp;
use tokio::sync::Mutex;

use crate::drafted::{self, Answers, Draft, File, Newest, Touched};
use crate::gate_look::{FRESH, Look, Seen};
use crate::gate_run::{AskedRun, GateRun};
use crate::patience::{Missed, Outage, why_unanswered};
use crate::person_branch::{self, Start};
use crate::repo::{Identity, Workdir};
use crate::{
    Brought, ChangeRef, ChangeStatus, Changed, Comment, Declined, Error, Files, Gate, GitHost,
    NewChange, Revision, State, is_under,
};

const MAIN: &str = "main";

/// The app that Tenir acts as.
#[derive(Clone)]
pub struct App {
    /// The app's ID, or its client ID, which GitHub also takes as the issuer.
    pub id: String,
    pub installation: u64,
    pub private_key_pem: String,
}

#[derive(Clone)]
pub struct Config {
    /// `https://api.github.com`, or a test server.
    pub api: String,
    /// The repository's clone URL, such as `https://github.com/acme/record.git`.
    pub remote: String,
    pub owner: String,
    pub repo: String,
    pub app: App,
    /// Where the working copy of the record lives.
    pub workdir: PathBuf,
    pub identity: Identity,
    /// The gate's check, `tenir/verify`.
    pub check: String,
    /// The id of the app that posts the gate's check: the `tenir-verify`
    /// app. A check of the same name from any other app, such as a workflow
    /// job in a pushed branch, is not the gate's.
    pub check_app: u64,
    /// The gate's workflow file, `tenir-verify.yml`.
    pub workflow: String,
}

/// How long one call to GitHub may take: a GitHub that never answers ends
/// in an error.
pub const CALL_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct GitHub {
    config: Config,
    token: Mutex<Option<(String, SystemTime)>>,
    limit: std::time::Duration,
    rate_limit: RateLimit,
    /// What was read of the gate's runs, and asked of them.
    runs: Mutex<Seen>,
}

/// Until when the installation's requests wait for GitHub's reset, once
/// GitHub answered that the rate limit of Tenir's app is reached. The client
/// keeps it, and its clones read it, such as the keeper's status.
#[derive(Debug, Clone, Default)]
pub struct RateLimit(std::sync::Arc<std::sync::Mutex<Option<SystemTime>>>);

impl RateLimit {
    /// When the wait ends, while it has not ended yet.
    pub fn until(&self) -> Option<SystemTime> {
        let at = (*self.0.lock().ok()?)?;
        (at > SystemTime::now()).then_some(at)
    }

    /// Requests wait until `at`, as GitHub named it.
    pub fn waits_until(&self, at: SystemTime) {
        if let Ok(mut until) = self.0.lock() {
            *until = Some(at);
        }
    }
}

impl GitHub {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            token: Mutex::new(None),
            limit: CALL_LIMIT,
            rate_limit: RateLimit::default(),
            runs: Mutex::new(Seen::default()),
        }
    }

    /// Until when the client's requests wait for GitHub's reset, as it
    /// learns it.
    pub fn rate_limit(&self) -> RateLimit {
        self.rate_limit.clone()
    }

    /// The same host, each call to GitHub having `limit`.
    #[must_use]
    pub fn within(mut self, limit: std::time::Duration) -> Self {
        self.limit = limit;
        self
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The working copy's folder, as the last fetch left it.
    pub fn workdir_path(&self) -> &std::path::Path {
        &self.config.workdir
    }

    /// The working copy, fetched from GitHub now, for reading the record.
    pub async fn fetched(&self) -> Result<PathBuf, Error> {
        let work = self.workdir().await?;
        work.fetch()?;
        Ok(work.dir().to_owned())
    }

    fn base(&self) -> String {
        format!("/repos/{}/{}", self.config.owner, self.config.repo)
    }

    /// The installation's token, kept until five minutes before it expires.
    async fn token(&self) -> Result<String, Error> {
        let mut cached = self.token.lock().await;
        if let Some((token, until)) = cached.as_ref()
            && *until > SystemTime::now() + Duration::from_secs(300)
        {
            return Ok(token.clone());
        }
        let jwt = jwt(&self.config.app, SystemTime::now())?;
        let app = Octocrab::builder()
            .base_uri(self.config.api.as_str())
            .map_err(host)?
            .personal_token(jwt)
            .set_connect_timeout(Some(self.limit))
            .set_read_timeout(Some(self.limit))
            .set_write_timeout(Some(self.limit))
            .build()
            .map_err(host)?;
        let route = format!(
            "/app/installations/{}/access_tokens",
            self.config.app.installation
        );
        let answer: Value = app.post(route, None::<&()>).await.map_err(host)?;
        let token = answer["token"]
            .as_str()
            .ok_or_else(|| Error::Host("GitHub gave no installation token".into()))?
            .to_owned();
        let until = SystemTime::now() + Duration::from_secs(3600);
        *cached = Some((token.clone(), until));
        Ok(token)
    }

    async fn client(&self) -> Result<Octocrab, Error> {
        self.client_with(waits_for_the_reset(&self.rate_limit))
            .await
    }

    async fn client_with(&self, again: RetryConfig) -> Result<Octocrab, Error> {
        let token = self.token().await?;
        Octocrab::builder()
            .base_uri(self.config.api.as_str())
            .map_err(host)?
            .personal_token(token)
            .set_connect_timeout(Some(self.limit))
            .set_read_timeout(Some(self.limit))
            .set_write_timeout(Some(self.limit))
            .add_retry_config(again)
            .build()
            .map_err(host)
    }

    /// Every page of a list, a hundred at a time, as one array: a list that
    /// is longer than a page is read whole.
    async fn every_page(&self, url: &str) -> Result<Value, Error> {
        let joiner = if url.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1.. {
            let found = self
                .get(format!("{url}{joiner}per_page=100&page={page}"))
                .await?;
            let items = found.as_array().cloned().unwrap_or_default();
            let full = items.len() == 100;
            all.extend(items);
            if !full {
                break;
            }
        }
        Ok(Value::Array(all))
    }

    async fn get(&self, route: String) -> Result<Value, Error> {
        self.client()
            .await?
            .get(route, None::<&()>)
            .await
            .map_err(host)
    }

    /// The working copy, cloned on first use, authenticated with the token.
    async fn workdir(&self) -> Result<Workdir, Error> {
        let token = self.token().await?;
        let basic = STANDARD.encode(format!("x-access-token:{token}"));
        let header = Some(format!("Authorization: Basic {basic}"));
        let dir = &self.config.workdir;
        if dir.join(".git").exists() {
            Ok(Workdir::open(dir, self.config.identity.clone()).with_header(header))
        } else {
            Workdir::clone_with(
                &self.config.remote,
                dir,
                self.config.identity.clone(),
                header,
            )
        }
    }

    /// GitHub's comparison of `head` with `base`, or `None` when GitHub does
    /// not know one of the two.
    async fn compared(&self, base: &str, head: &str) -> Result<Option<Compared>, Error> {
        let route = format!("{}/compare/{base}...{head}", self.base());
        let answer: Result<Value, _> = self.client().await?.get(route, None::<&()>).await;
        match answer {
            Ok(compared) => Ok(Some(Compared {
                unrelated: false,
                ahead_by: compared["ahead_by"].as_u64(),
                merge_base: compared["merge_base_commit"]["sha"]
                    .as_str()
                    .map(str::to_owned),
            })),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(source
                    .message
                    .starts_with("No common ancestor")
                    .then_some(Compared {
                        unrelated: true,
                        ahead_by: None,
                        merge_base: None,
                    }))
            }
            Err(e) => Err(host(e)),
        }
    }

    /// Whether main holds `commit`.
    async fn main_holds(&self, commit: &str) -> Result<Option<bool>, Error> {
        Ok(self.compared(MAIN, commit).await?.and_then(|compared| {
            if compared.unrelated {
                return Some(false);
            }
            compared.ahead_by.map(|by| by == 0)
        }))
    }

    /// Asks for a run of the gate on one pull request, or on every open one,
    /// and keeps which run that is, so that its end is read as theirs.
    async fn ask_the_gate(&self, number: Option<u64>) -> Result<(), Error> {
        // Asked once: GitHub may have started a run that it did not answer.
        let asked = run_workflow(
            &self.client_with(RetryConfig::None).await?,
            &self.base(),
            &self.config.workflow,
            number,
        )
        .await?;
        self.runs.lock().await.asked(number, asked);
        Ok(())
    }

    /// The runs of the gate's check on the commit `head`.
    async fn checks(&self, head: &str) -> Result<Value, Error> {
        self.get(format!(
            "{}/commits/{head}/check-runs?check_name={}&app_id={}",
            self.base(),
            self.config.check,
            self.config.check_app
        ))
        .await
    }

    /// The logins that pushed to `branch`, as [`pushed`] reads them: of `pull`
    /// alone, when it is given, up to its merge.
    async fn pushed_to(
        &self,
        branch: &str,
        pull: Option<&Value>,
    ) -> Result<Option<Vec<String>>, Error> {
        let route = format!(
            "{}/activity?ref={}&direction=desc&per_page=100",
            self.base(),
            url_encoded(&format!("refs/heads/{branch}"))
        );
        // The activity's pages go by a cursor, not by a number.
        let client = self.client().await?;
        let mut page: Page<Value> = client.get(route, None::<&()>).await.map_err(host)?;
        let mut activity = page.take_items();
        while let Some(mut next) = client.get_page(&page.next).await.map_err(host)? {
            activity.append(&mut next.take_items());
            page = next;
        }
        let time = |of: &str| Timestamp::parse(pull?[of].as_str()?).ok();
        let head = pull.and_then(|pull| pull["head"]["sha"].as_str());
        Ok(pushed(
            &activity,
            time("created_at"),
            time("merged_at"),
            head,
        ))
    }

    /// The last entry of main's activity that left main at `revision`, among
    /// the newest hundred.
    async fn moved_main(&self, revision: &Revision) -> Result<Option<Value>, Error> {
        let route = format!(
            "{}/activity?ref={}&direction=desc&per_page=100",
            self.base(),
            url_encoded(&format!("refs/heads/{MAIN}"))
        );
        let activity = self.get(route).await?;
        Ok(activity
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["after"].as_str() == Some(revision.0.as_str()))
            .cloned())
    }

    async fn status(&self, number: u64) -> Result<ChangeStatus, Error> {
        let base = self.base();
        let pull = self.get(format!("{base}/pulls/{number}")).await?;
        let head = pull["head"]["sha"].as_str().unwrap_or_default().to_owned();
        let state = match (pull["state"].as_str(), pull["merged"].as_bool()) {
            (Some("open"), _) => State::Open,
            (_, Some(true)) => State::Merged,
            _ => State::Closed,
        };
        let gate = gate(&self.checks(&head).await?, self.config.check_app);
        let reviews = self
            .every_page(&format!("{base}/pulls/{number}/reviews"))
            .await?;
        let approvals = approvals(&of_head(&reviews, &head));
        let mut changed = Changed::default();
        for page in 1.. {
            let files = self
                .get(format!(
                    "{base}/pulls/{number}/files?per_page=100&page={page}"
                ))
                .await?;
            let files = files.as_array().map(Vec::as_slice).unwrap_or_default();
            changed.add(files);
            if files.len() < 100 {
                break;
            }
        }
        Ok(ChangeStatus {
            change: ChangeRef {
                number,
                branch: pull["head"]["ref"].as_str().unwrap_or_default().to_owned(),
            },
            title: pull["title"].as_str().unwrap_or_default().to_owned(),
            author: pull["user"]["login"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            state,
            head: Revision(head),
            base: Revision(pull["base"]["sha"].as_str().unwrap_or_default().to_owned()),
            gate,
            approvals,
            paths: changed.paths,
            moved_from: changed.moved_from,
            merged_at: pull["merged_at"]
                .as_str()
                .and_then(|at| Timestamp::parse(at).ok()),
        })
    }
}

impl Changed {
    /// The changed files of a page, as GitHub's REST API lists them.
    fn add(&mut self, files: &[Value]) {
        for file in files {
            let named = |field: &str| file[field].as_str().map(str::to_owned);
            self.paths.extend(named("filename"));
            // One that was copied is still where it was.
            if file["status"] != "copied" {
                self.moved_from.extend(named("previous_filename"));
            }
        }
    }
}

/// What GitHub's comparison of two commits says.
struct Compared {
    /// Whether the two have no commit in common.
    unrelated: bool,
    /// How many commits the head has that the base lacks.
    ahead_by: Option<u64>,
    /// The latest commit that both hold.
    merge_base: Option<String>,
}

impl GitHost for GitHub {
    async fn head(&self) -> Result<Revision, Error> {
        let reference = self
            .get(format!("{}/git/ref/heads/{MAIN}", self.base()))
            .await?;
        reference["object"]["sha"]
            .as_str()
            .map(|sha| Revision(sha.to_owned()))
            .ok_or_else(|| Error::Host("the main branch has no commit".into()))
    }

    async fn open_change(&self, change: NewChange) -> Result<ChangeRef, Error> {
        let work = self.workdir().await?;
        work.fetch()?;
        work.branch_from(&change.branch, MAIN)?;
        work.commit(&change.files, &change.title)?;
        work.push(&change.branch)?;
        let body = json!({ "title": change.title, "head": change.branch, "base": MAIN, "body": change.body });
        let pull: Value = self
            .client()
            .await?
            .post(format!("{}/pulls", self.base()), Some(&body))
            .await
            .map_err(host)?;
        let number = pull["number"]
            .as_u64()
            .ok_or_else(|| Error::Host("GitHub gave no pull request number".into()))?;
        Ok(ChangeRef {
            number,
            branch: change.branch,
        })
    }

    async fn push_to_change(&self, change: &ChangeRef, files: Files) -> Result<(), Error> {
        let work = self.workdir().await?;
        work.fetch()?;
        work.checkout(&change.branch)?;
        // A keeper that restarts halfway through a draft pushes it again.
        let message = format!("Update pull request #{}", change.number);
        let head = work.rev_parse("HEAD")?;
        if work.commit_changes(&files, &message)?.is_none() {
            return Ok(());
        }
        // Only on the branch as it was read: a branch that someone deleted
        // since would be made anew as Tenir's, with what others pushed to it.
        work.push_replacing(&change.branch, &head)
    }

    async fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> Result<(), Error> {
        if on.branch != change.branch {
            return Err(Error::Host(format!(
                "#{} is from {}, not {}",
                on.number, on.branch, change.branch
            )));
        }
        let work = self.workdir().await?;
        work.fetch()?;
        work.branch_from(&change.branch, MAIN)?;
        work.commit(&change.files, &change.title)?;
        work.push_replacing(&change.branch, head)?;
        let mut body = json!({ "title": change.title });
        if !change.body.is_empty() {
            body["body"] = json!(change.body);
        }
        let _: Value = self
            .client()
            .await?
            .patch(format!("{}/pulls/{}", self.base(), on.number), Some(&body))
            .await
            .map_err(host)?;
        Ok(())
    }

    async fn behind(&self, head: &Revision) -> Result<bool, Error> {
        let compared = self
            .get(format!("{}/compare/{MAIN}...{}", self.base(), head.0))
            .await?;
        compared["behind_by"]
            .as_u64()
            .map(|by| by > 0)
            .ok_or_else(|| Error::Host("GitHub's comparison gave no behind_by".into()))
    }

    /// GitHub keeps main's head as the pull request was last pushed to. Main
    /// holds it in an unbroken history, so one request answers most often;
    /// when it does not, the commit the pull request was made on may still
    /// be main's, since main may have moved on between the two.
    async fn made_on_main(&self, change: &ChangeStatus) -> Result<Option<bool>, Error> {
        if change.base.0.is_empty() {
            return Ok(None);
        }
        if self.main_holds(&change.base.0).await? == Some(true) {
            return Ok(Some(true));
        }
        let Some(made_on) = self
            .compared(&change.base.0, &change.head.0)
            .await?
            .and_then(|compared| compared.merge_base)
        else {
            return Ok(None);
        };
        self.main_holds(&made_on).await
    }

    async fn change(&self, change: &ChangeRef) -> Result<ChangeStatus, Error> {
        self.status(change.number).await
    }

    /// The gate's workflow writes its whole report into the check's summary.
    async fn gate_report(&self, change: &ChangeStatus) -> Result<Option<String>, Error> {
        let checks = self.checks(&change.head.0).await?;
        let run = latest(&checks, self.config.check_app);
        Ok(run
            .filter(|run| matches!(verdict(run), Gate::Failed { .. }))
            .map(report))
    }

    async fn find_change(&self, branch: &str) -> Result<Option<ChangeStatus>, Error> {
        let pulls = self
            .get(format!(
                "{}/pulls?state=all&head={}:{branch}&per_page=1",
                self.base(),
                self.config.owner
            ))
            .await?;
        match pulls
            .as_array()
            .and_then(|p| p.first())
            .and_then(|p| p["number"].as_u64())
        {
            Some(number) => Ok(Some(self.status(number).await?)),
            None => Ok(None),
        }
    }

    async fn declined_since(
        &self,
        branch: &str,
        since: &Timestamp,
    ) -> Result<Vec<Declined>, Error> {
        let (base, owner) = (self.base(), &self.config.owner);
        let route = format!("{base}/pulls?state=closed&head={owner}:{branch}");
        let pulls = self.every_page(&route).await?;
        let mut declined = Vec::new();
        for pull in pulls.as_array().into_iter().flatten() {
            let closed = pull["closed_at"].as_str().map(Timestamp::parse);
            let is_late = closed.is_some_and(|at| at.is_ok_and(|at| at >= *since));
            if !is_late || pull["merged_at"].is_string() {
                continue;
            }
            let of = |field: &Value| field.as_str().unwrap_or_default().to_owned();
            let number = pull["number"].as_u64().unwrap_or_default();
            self.workdir().await?.fetch_pull(number)?;
            declined.push(Declined {
                change: ChangeRef {
                    number,
                    branch: branch.to_owned(),
                },
                author: of(&pull["user"]["login"]),
                head: Revision(of(&pull["head"]["sha"])),
            });
        }
        Ok(declined)
    }

    async fn pushers(&self, change: &ChangeRef) -> Result<Option<Vec<String>>, Error> {
        self.pushed_to(&change.branch, None).await
    }

    async fn has_branch(&self, branch: &str) -> Result<bool, Error> {
        self.workdir().await?.remote_has(branch)
    }

    async fn delete_branch(&self, branch: &str) -> Result<(), Error> {
        self.workdir().await?.delete_remote(branch)
    }

    async fn open_changes(&self, under: &RecordPath) -> Result<Vec<ChangeStatus>, Error> {
        let mut open = self.all_open_changes().await?;
        open.retain(|status| status.paths.iter().any(|p| is_under(p, under)));
        Ok(open)
    }

    async fn all_open_changes(&self) -> Result<Vec<ChangeStatus>, Error> {
        let pulls = self
            .every_page(&format!("{}/pulls?state=open", self.base()))
            .await?;
        let mut open = Vec::new();
        for pull in pulls.as_array().into_iter().flatten() {
            if let Some(number) = pull["number"].as_u64() {
                open.push(self.status(number).await?);
            }
        }
        Ok(open)
    }

    /// Read through GraphQL, since GitHub's REST comment names no editor:
    /// each page of a hundred comments is one request that gives their
    /// bodies with who wrote them and who last edited them, read together.
    async fn comments(&self, change: &ChangeRef) -> Result<Vec<Comment>, Error> {
        let client = self.client().await?;
        let number = i64::try_from(change.number)
            .map_err(|_| Error::Host(format!("pull request #{} cannot be read", change.number)))?;
        let mut bodies = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let data: Value = client
                .graphql(&json!({
                    "query": COMMENTS,
                    "variables": {
                        "owner": self.config.owner,
                        "repo": self.config.repo,
                        "number": number,
                        "after": after,
                    },
                }))
                .await
                .map_err(host)?;
            let page = comments_page(&data, change.number)?;
            bodies.extend(page.comments);
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        Ok(bodies)
    }

    async fn merge(&self, change: &ChangeRef) -> Result<Revision, Error> {
        let status = self.status(change.number).await?;
        let refuse = |why: String| Error::NotMergeable {
            number: change.number,
            why,
        };
        match (&status.state, &status.gate) {
            (State::Open, Gate::Passed) => {}
            (State::Open, Gate::Failed { summary }) => {
                return Err(refuse(format!("the gate failed: {summary}")));
            }
            (State::Open, Gate::Pending) => {
                return Err(refuse("the gate has not passed yet".into()));
            }
            (state, _) => return Err(refuse(format!("it is {state:?}").to_lowercase())),
        }
        let body = json!({ "sha": status.head.0, "merge_method": "merge" });
        let merged: Value = self
            .client()
            .await?
            .put(
                format!("{}/pulls/{}/merge", self.base(), change.number),
                Some(&body),
            )
            .await
            .map_err(host)?;
        merged["sha"]
            .as_str()
            .map(|sha| Revision(sha.to_owned()))
            .ok_or_else(|| Error::Host("GitHub gave no merge commit".into()))
    }

    async fn close_change(&self, change: &ChangeRef) -> Result<(), Error> {
        let _: Value = self
            .client()
            .await?
            .patch(
                format!("{}/pulls/{}", self.base(), change.number),
                Some(&json!({ "state": "closed" })),
            )
            .await
            .map_err(host)?;
        Ok(())
    }

    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        let _: Value = self
            .client()
            .await?
            .post(
                format!("{}/issues/{}/comments", self.base(), change.number),
                Some(&json!({ "body": body })),
            )
            .await
            .map_err(host)?;
        Ok(())
    }

    /// Who put main at `revision` last, from the repository's activity. A
    /// push by hand is its pusher's, also when GitHub takes the commit for
    /// the merge of a pull request, since it may hold more than that one. A
    /// merge that GitHub made is the pull request's, with who opened it, who
    /// pushed to it and who approved its head, as the gate's workflow reads
    /// them. GitHub may tie a commit to its pull request only some time after
    /// the merge, so the pull requests closed last are read too. Who merged a
    /// pull request, which the activity says at once, is nobody the gate
    /// judges by, so a merge whose pull request is not found yet is `None`.
    /// So is a commit that main was forced to, and one that the activity does
    /// not have.
    async fn brought(&self, revision: &Revision) -> Result<Option<Brought>, Error> {
        let base = self.base();
        let Some(moved) = self.moved_main(revision).await? else {
            return Ok(None);
        };
        let from = moved["before"].as_str().map(str::to_owned);
        match moved["activity_type"].as_str() {
            Some("push") => {
                return Ok(moved["actor"]["login"].as_str().map(|actor| Brought {
                    actor: actor.to_owned(),
                    pushers: Some(vec![actor.to_owned()]),
                    approvals: Vec::new(),
                    at: moved["timestamp"]
                        .as_str()
                        .and_then(|at| Timestamp::parse(at).ok()),
                    change: None,
                    from,
                    made_on: None,
                }));
            }
            Some("pr_merge" | "merge_queue_merge") => {}
            _ => return Ok(None),
        }
        let pulls = self
            .get(format!("{base}/commits/{}/pulls", revision.0))
            .await?;
        let mut merged = merged_as(&pulls, revision);
        if merged.is_none() {
            let closed = self
                .get(format!(
                    "{base}/pulls?state=closed&base={MAIN}&sort=updated&direction=desc&per_page=100"
                ))
                .await?;
            merged = merged_as(&closed, revision);
        }
        let Some(pull) = merged else {
            return Ok(None);
        };
        let number = pull["number"].as_u64().unwrap_or_default();
        let head = pull["head"]["sha"].as_str().unwrap_or_default().to_owned();
        let at = pull["merged_at"]
            .as_str()
            .and_then(|at| Timestamp::parse(at).ok());
        let reviews = self
            .every_page(&format!("{base}/pulls/{number}/reviews"))
            .await?;
        // Everyone who pushed to its branch, up to its merge; a fork's pushes
        // are not in the activity.
        let same_repository = pull["head"]["repo"]["id"].as_u64().is_some()
            && pull["head"]["repo"]["id"] == pull["base"]["repo"]["id"];
        let mut pushers = None;
        if same_repository && let Some(branch) = pull["head"]["ref"].as_str() {
            pushers = self.pushed_to(branch, Some(&pull)).await?;
        }
        Ok(Some(Brought {
            actor: pull["user"]["login"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            pushers,
            approvals: approvals(&of_head(&reviews, &head)),
            at,
            change: Some(number),
            from,
            made_on: pull["base"]["sha"].as_str().map(str::to_owned),
        }))
    }

    /// Starts the gate's workflow from the main branch for one pull request,
    /// as `gh workflow run` does: the app's right on Actions allows it.
    async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
        self.ask_the_gate(Some(change.number)).await
    }

    async fn run_gate_for_all(&self) -> Result<(), Error> {
        self.ask_the_gate(None).await
    }

    async fn gate_run(&self, change: &ChangeStatus) -> Result<Option<GateRun>, Error> {
        let client = self.client().await?;
        let mut seen = self.runs.lock().await;
        Look {
            client: &client,
            base: &self.base(),
            workflow: &self.config.workflow,
            fresh: FRESH,
        }
        .at(
            &mut seen,
            change.change.number,
            &change.head.0,
            change.gate != Gate::Pending,
        )
        .await
    }
}

/// A file on the main branch, read with a person's own token; nothing when
/// it is not there.
pub async fn read_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, Error> {
    let client = Octocrab::builder()
        .base_uri(api)
        .map_err(host)?
        .personal_token(token.to_owned())
        .build()
        .map_err(host)?;
    let base = format!("/repos/{owner}/{repo}");
    let found = read_at(&client, &base, path, MAIN).await?;
    Ok(found.map(|(bytes, _)| bytes))
}

/// The files under `dir` on the main branch, read with a person's own
/// token.
pub async fn list_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    dir: &str,
) -> Result<Vec<String>, Error> {
    let client = Octocrab::builder()
        .base_uri(api)
        .map_err(host)?
        .personal_token(token.to_owned())
        .build()
        .map_err(host)?;
    let tree: Value = client
        .get(
            format!("/repos/{owner}/{repo}/git/trees/{MAIN}?recursive=1"),
            None::<&()>,
        )
        .await
        .map_err(host)?;
    Ok(tree["tree"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == "blob")
        .filter_map(|e| e["path"].as_str())
        .filter(|p| p.starts_with(dir))
        .map(str::to_owned)
        .collect())
}

/// GitHub's private address for a person: what their commits carry when
/// Tenir makes them in their name.
pub fn noreply(id: u64, login: &str) -> String {
    format!("{id}+{login}@users.noreply.github.com")
}

/// Whom a commit names when Tenir makes it in a person's name: the person,
/// at their private address rather than their own, so that no one's own
/// address lands in a record their team shares. A token that is no
/// person's, such as a workflow's, names nobody, and GitHub signs the
/// commit as it does for that token.
async fn signature(client: &Octocrab) -> Option<Value> {
    person(client).await.map(|(_, signature)| signature)
}

/// Whose token it is, with their [`signature`].
async fn person(client: &Octocrab) -> Option<(String, Value)> {
    let me: Value = client.get("/user", None::<&()>).await.ok()?;
    let (id, login) = (me["id"].as_u64()?, me["login"].as_str()?);
    let name = me["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(login);
    Some((
        login.to_owned(),
        json!({ "name": name, "email": noreply(id, login) }),
    ))
}

/// A body for GitHub's contents API, with whom its commit names.
fn signed(mut body: Value, signature: Option<&Value>) -> Value {
    if let Some(signature) = signature {
        body["author"] = signature.clone();
        body["committer"] = signature.clone();
    }
    body
}

/// Every comment of a pull request, oldest first, from GitHub's REST API.
async fn comments_of(client: &Octocrab, base: &str, number: u64) -> Result<Vec<Comment>, Error> {
    let mut comments = Vec::new();
    for page in 1.. {
        let found: Value = client
            .get(
                format!("{base}/issues/{number}/comments?per_page=100&page={page}"),
                None::<&()>,
            )
            .await
            .map_err(host)?;
        let found = found.as_array().map(Vec::as_slice).unwrap_or_default();
        comments.extend(found.iter().map(rest_comment));
        if found.len() < 100 {
            break;
        }
    }
    Ok(comments)
}

/// A comment of GitHub's REST API. REST names no editor, so where it is read,
/// as by `tenir accept` with the person's own sign-in, any edit makes the body
/// nobody's.
fn rest_comment(comment: &Value) -> Comment {
    let by = comment["user"]["login"].as_str().unwrap_or_default();
    let body = comment["body"].as_str().unwrap_or_default();
    if comment["updated_at"] == comment["created_at"] {
        return Comment::new(by, body);
    }
    Comment {
        author: String::new(),
        body: body.to_owned(),
        posted_by: Some(by.to_owned()),
    }
}

/// The GraphQL query for a page of a pull request's comments, oldest
/// first, with who wrote each and who last edited it.
const COMMENTS: &str = "query($owner: String!, $repo: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $repo) { pullRequest(number: $number) { comments(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { body lastEditedAt author { __typename login } editor { __typename login } } } } } }";

/// A page of comments, and the cursor of the next page when there is one.
struct CommentsPage {
    comments: Vec<Comment>,
    next: Option<String>,
}

/// The comments of a page of GitHub's answer to [`COMMENTS`], its `data`.
/// An answer that names an error fails in octocrab, and one that lacks the
/// page fails here: a mark read from part of the comments may be the wrong
/// one.
fn comments_page(data: &Value, number: u64) -> Result<CommentsPage, Error> {
    let connection = &data["repository"]["pullRequest"]["comments"];
    let nodes = connection["nodes"].as_array().ok_or_else(|| {
        Error::Host(format!(
            "GitHub gave no comments for pull request #{number}"
        ))
    })?;
    let comments = nodes
        .iter()
        .filter_map(|c| {
            let (by, posted_by) = (written_by(c), rest_login(&c["author"]));
            Some(Comment {
                body: c["body"].as_str()?.to_owned(),
                posted_by: posted_by.filter(|posted_by| *posted_by != by),
                author: by,
            })
        })
        .collect();
    let next = if connection["pageInfo"]["hasNextPage"].as_bool() == Some(true) {
        let cursor = connection["pageInfo"]["endCursor"]
            .as_str()
            .ok_or_else(|| {
                Error::Host(format!(
                    "GitHub named no next page of the comments of pull request #{number}"
                ))
            })?;
        Some(cursor.to_owned())
    } else {
        None
    };
    Ok(CommentsPage { comments, next })
}

/// Who wrote a comment's body as it stands, by GitHub's GraphQL comment:
/// its author while it was never edited, else its last editor, who may be
/// its author. A comment edited by an account GitHub no longer names has
/// nobody, and neither has one whose author is gone.
fn written_by(comment: &Value) -> String {
    let edited = !comment["lastEditedAt"].is_null() || !comment["editor"].is_null();
    let actor = if edited {
        &comment["editor"]
    } else {
        &comment["author"]
    };
    rest_login(actor).unwrap_or_default()
}

/// An actor's login as GitHub's REST API spells it, which is how Tenir
/// knows its bot: GraphQL names an app's bot without the `[bot]` that REST
/// adds.
fn rest_login(actor: &Value) -> Option<String> {
    let login = actor["login"].as_str().filter(|l| !l.is_empty())?;
    Some(
        if actor["__typename"].as_str() == Some("Bot") && !login.ends_with("[bot]") {
            format!("{login}[bot]")
        } else {
            login.to_owned()
        },
    )
}

/// The GraphQL call that merges a pull request with the merge commit
/// naming `authorEmail`, which GitHub's REST call cannot set.
const MERGE: &str = "mutation($id: ID!, $method: PullRequestMergeMethod!, $email: String, $head: GitObjectID) { mergePullRequest(input: { pullRequestId: $id, mergeMethod: $method, authorEmail: $email, expectedHeadOid: $head }) { pullRequest { number } } }";

/// Merges pull request `id`, a GraphQL node id, in the name of whoever
/// `signature` names, as `method` (`SQUASH` or `MERGE`), and only while its
/// head is `head` when one is given.
async fn merge_signed(
    client: &Octocrab,
    id: &str,
    method: &str,
    signature: Option<&Value>,
    head: Option<&str>,
) -> Result<(), octocrab::Error> {
    let _: Value = client
        .graphql(&json!({
            "query": MERGE,
            "variables": {
                "id": id,
                "method": method,
                "email": signature.map(|s| s["email"].clone()),
                "head": head,
            },
        }))
        .await?;
    Ok(())
}

/// Opens a pull request in a person's name, with their own token, through
/// the REST API alone: a branch from the main branch, each file as a commit
/// on it, and the pull request. The command line, Slack and the console all
/// open through here. Gives the pull request and its address.
///
/// A branch of that name that is there already is dealt with as
/// `person_branch` says: what is open is answered with
/// [`Error::AlreadyOpen`], what a pull request that is over left makes way,
/// and commits that are nowhere else are never deleted.
pub async fn open_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    change: &NewChange,
) -> Result<(ChangeRef, String), Error> {
    let client = person_s_client(api, token)?;
    let once = person_s_client_once(api, token)?;
    let (login, signature) = person(&client).await.unzip();
    let base = format!("/repos/{owner}/{repo}");
    let way = || person_branch::make_way(&client, &once, &base, owner, change, login.as_deref());
    let goes_on = match branch(&client, &once, &base, &change.branch).await {
        Ok(()) => false,
        Err(e) if person_branch::is_there_already(&e) => match way().await? {
            Start::New => {
                branch(&client, &once, &base, &change.branch)
                    .await
                    .map_err(host)?;
                false
            }
            Start::Made => false,
            Start::GoOn => true,
        },
        Err(e) => return Err(host(e)),
    };
    for (path, content) in &change.files {
        // A file that is there already is changed or deleted by its sha.
        let sha = client
            .get::<Value, _, _>(
                format!(
                    "{base}/contents/{}?ref={}",
                    url_path(path),
                    url_encoded(&change.branch)
                ),
                None::<&()>,
            )
            .await
            .ok()
            .and_then(|v| v["sha"].as_str().map(str::to_owned));
        if goes_on
            && let Some(bytes) = content
            && let Ok(Some((has, _))) = read_at(&client, &base, path, &change.branch).await
            && has == *bytes
        {
            // Committed the first time.
            continue;
        }
        match content {
            Some(bytes) => {
                let mut body = signed(
                    json!({
                        "message": change.title,
                        "content": STANDARD.encode(bytes),
                        "branch": change.branch,
                    }),
                    signature.as_ref(),
                );
                if let Some(sha) = &sha {
                    body["sha"] = json!(sha);
                }
                let _: Value = once
                    .put(format!("{base}/contents/{}", url_path(path)), Some(&body))
                    .await
                    .map_err(host)?;
            }
            None => {
                let Some(sha) = sha else {
                    continue;
                };
                let _: Value = once
                    .delete(
                        format!("{base}/contents/{}", url_path(path)),
                        Some(&signed(
                            json!({
                                "message": change.title,
                                "sha": sha,
                                "branch": change.branch,
                            }),
                            signature.as_ref(),
                        )),
                    )
                    .await
                    .map_err(host)?;
            }
        }
    }
    let pull: Result<Value, _> = once
        .post(
            format!("{base}/pulls"),
            Some(&json!({ "title": change.title, "head": change.branch, "base": MAIN, "body": change.body })),
        )
        .await;
    let pull = match pull {
        Ok(pull) => pull,
        // Asked twice at once: the other one opened it.
        Err(e) if person_branch::is_there_already(&e) => {
            way().await?;
            return Err(host(e));
        }
        Err(e) => return Err(host(e)),
    };
    let number = pull["number"]
        .as_u64()
        .ok_or_else(|| Error::Host("GitHub gave no pull request number".into()))?;
    Ok((
        ChangeRef {
            number,
            branch: change.branch.clone(),
        },
        pull["html_url"].as_str().unwrap_or_default().to_owned(),
    ))
}

/// Makes `name` from the main branch as it is.
async fn branch(
    client: &Octocrab,
    once: &Octocrab,
    base: &str,
    name: &str,
) -> Result<(), octocrab::Error> {
    let main: Value = client
        .get(format!("{base}/git/ref/heads/{MAIN}"), None::<&()>)
        .await?;
    let sha = main["object"]["sha"].as_str().unwrap_or_default();
    let _: Value = once
        .post(
            format!("{base}/git/refs"),
            Some(&json!({ "ref": format!("refs/heads/{name}"), "sha": sha })),
        )
        .await?;
    Ok(())
}

/// Makes way for `change` on its branch before it is opened, for a caller
/// that has long work to do before that: what [`open_as_person`] would
/// refuse is refused here.
pub async fn make_way_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    change: &NewChange,
) -> Result<(), Error> {
    let client = person_s_client(api, token)?;
    let once = person_s_client_once(api, token)?;
    let login = person(&client).await.map(|(login, _)| login);
    let base = format!("/repos/{owner}/{repo}");
    person_branch::make_way(&client, &once, &base, owner, change, login.as_deref())
        .await
        .map(drop)
}

/// A client with a person's token, each call having [`CALL_LIMIT`], for
/// what only reads: a call that got no answer is made again at once.
fn person_s_client(api: &str, token: &str) -> Result<Octocrab, Error> {
    person_s_client_with(api, token, RetryConfig::Simple(3))
}

/// The same for what changes something: each call is made once, since GitHub
/// may have done what it did not answer.
fn person_s_client_once(api: &str, token: &str) -> Result<Octocrab, Error> {
    person_s_client_with(api, token, RetryConfig::None)
}

fn person_s_client_with(api: &str, token: &str, again: RetryConfig) -> Result<Octocrab, Error> {
    Octocrab::builder()
        .base_uri(api)
        .map_err(host)?
        .personal_token(token.to_owned())
        .set_connect_timeout(Some(CALL_LIMIT))
        .set_read_timeout(Some(CALL_LIMIT))
        .set_write_timeout(Some(CALL_LIMIT))
        .add_retry_config(again)
        .build()
        .map_err(host)
}

/// A person's two clients: one for what only reads, and one for what changes
/// something.
struct Person {
    reads: Octocrab,
    once: Octocrab,
}

impl Person {
    fn new(api: &str, token: &str) -> Result<Self, Error> {
        Ok(Self {
            reads: person_s_client(api, token)?,
            once: person_s_client_once(api, token)?,
        })
    }
}

/// A pull request that waits for its verdict.
#[derive(Debug, Clone, Copy)]
pub struct Waiting<'a> {
    pub number: u64,
    pub head: &'a Revision,
    /// When the caller first saw that head, if it did before: that no run
    /// started for it is told only after a while.
    pub since: Option<Timestamp>,
}

/// How the gate's run on a pull request stands at its head, read with a
/// person's token, while the gate's `check` has said nothing there.
pub async fn gate_run_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    gate: &GateAt<'_>,
    waiting: Waiting<'_>,
) -> Result<Option<GateRun>, Error> {
    let Waiting {
        number,
        head,
        since,
    } = waiting;
    let client = person_s_client(api, token)?;
    let base = format!("/repos/{owner}/{repo}");
    let checks: Value = client
        .get(
            format!(
                "{base}/commits/{}/check-runs?check_name={}",
                head.0, gate.check
            ),
            None::<&()>,
        )
        .await
        .map_err(host)?;
    let judged = checks["check_runs"]
        .as_array()
        .is_some_and(|runs| runs.iter().any(|r| r["status"] == "completed"));
    if judged {
        return Ok(None);
    }
    let mut seen = Seen::default();
    if let Some(since) = since {
        seen.sees(&head.0, since);
    }
    Look {
        client: &client,
        base: &base,
        workflow: gate.workflow,
        fresh: FRESH,
    }
    .at(&mut seen, number, &head.0, false)
    .await
}

/// What keeps the gate from judging anything on the record now, read with a
/// person's token: its workflow is off, or its latest run never started.
/// `None` when nothing says so.
pub async fn gate_stands_still(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    gate: &GateAt<'_>,
) -> Result<Option<GateRun>, Error> {
    let client = person_s_client(api, token)?;
    Look {
        client: &client,
        base: &format!("/repos/{owner}/{repo}"),
        workflow: gate.workflow,
        fresh: FRESH,
    }
    .for_anyone(&mut Seen::default())
    .await
}

/// The gate, as the record's repository has it.
#[derive(Debug, Clone, Copy)]
pub struct GateAt<'a> {
    /// Its check, `tenir/verify`.
    pub check: &'a str,
    /// Its workflow's file, `tenir-verify.yml`.
    pub workflow: &'a str,
}

/// Approves a pull request in a person's name, with their token. Whether
/// GitHub took the approval: on their own pull request it takes none, and
/// nothing is done.
pub async fn approve_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    number: u64,
    body: &str,
) -> Result<bool, Error> {
    let once = person_s_client_once(api, token)?;
    let approved: Result<Value, _> = once
        .post(
            format!("/repos/{owner}/{repo}/pulls/{number}/reviews"),
            Some(&json!({ "event": "APPROVE", "body": body })),
        )
        .await;
    match approved {
        Ok(_) => Ok(true),
        Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 422 => {
            Ok(false)
        }
        Err(e) => Err(host(e)),
    }
}

/// Merges a pull request in a person's name, with their token, by
/// squashing it, the commit at their private address. GitHub refuses what
/// its rules hold back.
pub async fn merge_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    number: u64,
) -> Result<(), Error> {
    let client = person_s_client(api, token)?;
    let once = person_s_client_once(api, token)?;
    let signature = signature(&client).await;
    let pull: Value = client
        .get(format!("/repos/{owner}/{repo}/pulls/{number}"), None::<&()>)
        .await
        .map_err(host)?;
    let id = pull["node_id"]
        .as_str()
        .ok_or_else(|| Error::Host(format!("GitHub gave pull request #{number} no node id")))?;
    merge_signed(&once, id, "SQUASH", signature.as_ref(), None)
        .await
        .map_err(host)
}

/// The pull request that `tenir accept` merges: the declaration's own.
pub struct Acceptance<'a> {
    /// The workload's file, which the pull request must hold.
    pub path: &'a str,
    /// The charter's bot, whose latest card on the pull request holds
    /// Tenir's draft.
    pub bot: &'a str,
    /// The declaration's branch, `declare/<team>/<name>`.
    pub branch: &'a str,
    /// Its number, when the person names it. Otherwise the open pull request
    /// from `branch`.
    pub number: Option<u64>,
    /// Who may have opened it: the workload's team, as the charter names it.
    pub authors: &'a [String],
    /// The gate's check, `tenir/verify`.
    pub check: &'a str,
    /// The id of the app that posts the gate's check. Without it, the record
    /// repository's variable `TENIR_VERIFY_APP_ID` gives it, as
    /// `docs/guides/gate-setup.md` sets it.
    pub check_app: Option<u64>,
    /// Says again over main as it is what Tenir's card says that rests on
    /// other workloads, when main moved there alone since the
    /// card: the keeper makes the card again only where it no longer holds,
    /// so every acceptance asks the same.
    pub card_holds: crate::drafted::CardHolds<'a>,
}

/// Accepts a declaration in a person's name, with their token: commits to
/// its own pull request what Tenir's draft holds and the head lacks,
/// approves it, and merges it once the gate's app has passed its head.
/// Another pull request on the same file is left alone, and so is one that
/// someone outside the team opened. A pull request whose gate has not passed
/// stays approved and open: GitHub on the free plan would not refuse the
/// merge, so the check is read here.
pub async fn accept_as_person(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    acceptance: &Acceptance<'_>,
) -> Result<u64, Error> {
    let person = Person::new(api, token)?;
    let mut done = Done::default();
    let accepted = accept_now(&person, owner, repo, acceptance, &mut done).await;
    accepted.map_err(|e| done.so_far(e))
}

async fn accept_now(
    person: &Person,
    owner: &str,
    repo: &str,
    acceptance: &Acceptance<'_>,
    done: &mut Done,
) -> Result<u64, Error> {
    let client = &person.reads;
    let signature = signature(client).await;
    let base = format!("/repos/{owner}/{repo}");
    let prepared = prepare(person, &base, owner, acceptance, signature.as_ref(), done).await?;
    let number = prepared.number;
    let checks = check_runs(
        client,
        &base,
        &prepared.head,
        acceptance.check,
        prepared.app,
    )
    .await
    .map_err(host)?;
    match gate(&checks, prepared.app) {
        Gate::Passed => {}
        Gate::Pending => {
            return Err(Error::Waits {
                number,
                why: format!(
                    "{}it is approved, and waits on the gate: run tenir accept again once the gate has passed",
                    committed(&prepared)
                ),
            });
        }
        Gate::Failed { summary } => {
            return Err(Error::NotMergeable {
                number,
                why: format!("it is approved, and the gate failed: {summary}"),
            });
        }
    }
    merge_prepared(person, &base, &prepared, acceptance, signature.as_ref()).await?;
    Ok(number)
}

/// How [`accept_as_person_waiting`] waits for the gate's verdict.
pub struct Wait<'a> {
    /// The gate's workflow, `tenir-verify.yml`. When its verdict may be from
    /// before the approval just given, it is asked to run once more.
    pub workflow: &'a str,
    /// How long to wait at most.
    pub within: Duration,
    /// How often to read the gate's check.
    pub every: Duration,
    /// Says, a line at a time, what the wait is on.
    pub say: &'a (dyn Fn(&str) + Sync),
}

/// What became of a declaration that [`accept_as_person_waiting`] waited on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// The gate passed its head, and it is merged.
    Merged(u64),
    /// The gate failed its head. The pull request stays open and approved.
    Failed {
        number: u64,
        /// The gate's report, as its check gives it.
        report: String,
    },
}

/// Accepts a declaration as [`accept_as_person`] does, then waits for the
/// gate's verdict on the head it leaves: it merges once the gate has passed
/// that head, and gives the gate's report when the gate failed it.
///
/// A commit of the draft starts a run of the gate; an approval starts none.
/// So when this call's approval was taken, a failing verdict may be from
/// before it: the gate is then asked once to run again, and only a later
/// verdict counts.
pub async fn accept_as_person_waiting(
    api: &str,
    owner: &str,
    repo: &str,
    token: &str,
    acceptance: &Acceptance<'_>,
    wait: &Wait<'_>,
) -> Result<Accepted, Error> {
    let person = Person::new(api, token)?;
    let mut done = Done::default();
    let accepted = accept_waiting(&person, owner, repo, acceptance, wait, &mut done).await;
    accepted.map_err(|e| done.so_far(e))
}

async fn accept_waiting(
    person: &Person,
    owner: &str,
    repo: &str,
    acceptance: &Acceptance<'_>,
    wait: &Wait<'_>,
    done: &mut Done,
) -> Result<Accepted, Error> {
    let Person {
        reads: client,
        once,
    } = person;
    let signature = signature(client).await;
    let base = format!("/repos/{owner}/{repo}");
    let prepared = prepare(person, &base, owner, acceptance, signature.as_ref(), done).await?;
    let number = prepared.number;
    if prepared.committed {
        (wait.say)(&format!(
            "committed Tenir's draft to pull request #{number} in your name"
        ));
    }
    let within = spoken(wait.within);
    (wait.say)(&format!(
        "waiting for the gate's verdict on pull request #{number}, for {within} at most"
    ));
    let until = tokio::time::Instant::now() + wait.within;
    // The failing verdict that the gate was asked to look past.
    let mut stale: Option<u64> = None;
    let mut outage = Outage::default();
    let mut runs = Seen::default();
    let look = Look {
        client,
        base: &base,
        workflow: wait.workflow,
        fresh: wait.every * 3,
    };
    // Whether a run that came to nothing was asked for again already, and
    // whether a wait that a person can end was said.
    let (mut again, mut told) = (false, false);
    loop {
        let began = tokio::time::Instant::now();
        let read = check_runs(
            client,
            &base,
            &prepared.head,
            acceptance.check,
            prepared.app,
        )
        .await;
        let checks = match read {
            Ok(checks) => {
                outage.answered();
                checks
            }
            // A drop of the network is no answer of GitHub's: the pull
            // request is approved, and this only reads, for as long as the
            // person was told that it waits.
            Err(e) if went_unanswered(&e) => match outage.missed(began, &unanswered(&e)) {
                Missed::Again { after, .. } if tokio::time::Instant::now() + after > until => {
                    return Err(host(e));
                }
                Missed::Again { after, line } => {
                    if let Some(line) = line {
                        (wait.say)(&line);
                    }
                    tokio::time::sleep(after).await;
                    continue;
                }
                Missed::GiveUp(why) => return Err(Error::GitHub { why, again: true }),
            },
            Err(e) => return Err(host(e)),
        };
        if let Some(run) = latest(&checks, prepared.app)
            && (stale.is_none() || run["id"].as_u64() != stale)
        {
            match verdict(run) {
                Gate::Passed => {
                    merge_prepared(person, &base, &prepared, acceptance, signature.as_ref())
                        .await?;
                    return Ok(Accepted::Merged(number));
                }
                Gate::Failed { .. } if prepared.approved && stale.is_none() => {
                    (wait.say)(
                        "the gate's verdict may be from before your approval, so the gate is asked to judge the pull request again",
                    );
                    match run_workflow(once, &base, wait.workflow, Some(number)).await {
                        Ok(asked) => runs.asked(Some(number), asked),
                        Err(e) => {
                            return Ok(Accepted::Failed {
                                number,
                                report: format!(
                                    "{}\n\nThe gate may have judged it before your approval, and asking it to run again failed: {e}",
                                    report(run)
                                ),
                            });
                        }
                    }
                    stale = Some(run["id"].as_u64().unwrap_or_default());
                }
                Gate::Failed { .. } => {
                    return Ok(Accepted::Failed {
                        number,
                        report: report(run),
                    });
                }
                Gate::Pending => {}
            }
        }
        // No verdict yet: whether one is coming, the gate's run says. That
        // it cannot be read stops no wait.
        if let Ok(Some(run)) = look
            .at(&mut runs, number, &prepared.head, stale.is_some())
            .await
            && run.is_worth_a_word(Timestamp::now())
        {
            if run.may_ask_again() && !again {
                (wait.say)(&format!(
                    "{}. The gate is asked for another run",
                    run.words()
                ));
                if let Ok(asked) = run_workflow(once, &base, wait.workflow, Some(number)).await {
                    runs.asked(Some(number), asked);
                }
                again = true;
            } else if matches!(run, GateRun::Queued { .. } | GateRun::AwaitsReview { .. }) {
                if !told {
                    (wait.say)(&format!("{}. {}", run.words(), run.next(None)));
                    told = true;
                }
            } else {
                let to_do = run
                    .to_do()
                    .map(|what| format!(". {what}"))
                    .unwrap_or_default();
                return Err(Error::Waits {
                    number,
                    why: format!(
                        "{}it is approved, and {}{to_do}. Run tenir accept again once the gate has passed",
                        committed(&prepared),
                        run.words(),
                    ),
                });
            }
        }
        if tokio::time::Instant::now() + wait.every > until {
            return Err(Error::Waits {
                number,
                why: format!(
                    "{}it is approved, and the gate gave no verdict on its head within {within}: run tenir accept again once the gate has passed",
                    committed(&prepared)
                ),
            });
        }
        tokio::time::sleep(wait.every).await;
    }
}

/// Whether a request got no answer of GitHub's to go by: none at all, or an
/// error of its servers.
fn went_unanswered(error: &octocrab::Error) -> bool {
    match error {
        octocrab::Error::GitHub { source, .. } => source.status_code.is_server_error(),
        octocrab::Error::Service { .. } | octocrab::Error::Hyper { .. } => true,
        _ => false,
    }
}

/// Why, in a few words: GitHub's own where it answered.
fn unanswered(error: &octocrab::Error) -> String {
    match error {
        octocrab::Error::GitHub { .. } => said(error),
        _ => why_unanswered(error),
    }
}

/// A wait, in words: in minutes from two minutes on, else in seconds.
fn spoken(wait: Duration) -> String {
    match wait.as_secs() {
        seconds @ 120.. => format!("{} minutes", seconds.div_ceil(60)),
        0 | 1 => "1 second".to_owned(),
        seconds => format!("{seconds} seconds"),
    }
}

/// What accepting a pull request has done to it so far.
#[derive(Default)]
struct Done {
    number: Option<u64>,
    /// Whether main was brought into it.
    main: bool,
    /// Whether GitHub took on to bring main into it, and was not seen to.
    updating: bool,
    committed: bool,
    approved: bool,
    /// Whether GitHub's answer to the approval was lost.
    approving: bool,
}

impl Done {
    /// An error of GitHub's in the middle of accepting, with what is done
    /// already and what to do now. Any other error says so itself.
    fn so_far(&self, error: Error) -> Error {
        let Error::GitHub { why, again } = error else {
            return error;
        };
        let done: Vec<&str> = [
            (self.main, "main is brought into it"),
            (
                self.updating && !self.main,
                "whether main is brought into it is not known",
            ),
            (
                self.committed,
                "Tenir's draft is committed to it in your name",
            ),
            (self.approved, "your approval is given"),
            (
                self.approving,
                "whether your approval is given is not known",
            ),
        ]
        .into_iter()
        .filter_map(|(done, words)| done.then_some(words))
        .collect();
        let done = match (self.number, done.as_slice()) {
            (Some(number), [.., _]) => format!(
                "On pull request #{number}, {}, and nothing is merged",
                done.join(", ")
            ),
            _ => "Nothing is committed, approved or merged".to_owned(),
        };
        let next = if again {
            "accept again, and it goes on from there"
        } else {
            "GitHub refuses it as it is, so put that right first, then accept again"
        };
        Error::GitHub {
            why: format!("{why}. {done}: {next}"),
            again,
        }
    }
}

/// A declaration's pull request once `tenir accept` has done its part:
/// Tenir's draft committed and the pull request approved.
struct Prepared {
    pull: Value,
    number: u64,
    /// The head it leaves: the draft's commit, or the head as it was.
    head: String,
    /// The card that a model is accepted on.
    model: Option<String>,
    /// The workload's file at the head, before the draft.
    file: Option<Vec<u8>>,
    /// Whether it committed the draft, which starts a run of the gate.
    committed: bool,
    /// Whether GitHub took the approval. It takes none on a person's own
    /// pull request.
    approved: bool,
    /// The gate's app.
    app: u64,
}

/// What a message about a pull request says first when the draft was
/// committed to it.
fn committed(prepared: &Prepared) -> &'static str {
    if prepared.committed {
        "Tenir's draft is committed to it in your name, "
    } else {
        ""
    }
}

/// Finds the declaration's pull request, commits to it what Tenir's draft
/// holds and its head lacks, approves it, and names the gate's app.
async fn prepare(
    person: &Person,
    base: &str,
    owner: &str,
    acceptance: &Acceptance<'_>,
    signature: Option<&Value>,
    done: &mut Done,
) -> Result<Prepared, Error> {
    let Person {
        reads: client,
        once,
    } = person;
    let pull: Value = match acceptance.number {
        Some(number) => client
            .get(format!("{base}/pulls/{number}"), None::<&()>)
            .await
            .map_err(host)?,
        None => {
            let pulls: Value = client
                .get(
                    format!(
                        "{base}/pulls?state=open&head={owner}:{}&per_page=100",
                        acceptance.branch
                    ),
                    None::<&()>,
                )
                .await
                .map_err(host)?;
            pulls
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["head"]["ref"].as_str() == Some(acceptance.branch))
                .cloned()
                .ok_or_else(|| {
                    Error::Host(format!("no open pull request from {}", acceptance.branch))
                })?
        }
    };
    let number = pull["number"]
        .as_u64()
        .ok_or_else(|| Error::Host("a pull request without a number".into()))?;
    done.number = Some(number);
    if pull["state"].as_str().is_some_and(|state| state != "open") {
        return Err(Error::Host(format!("pull request #{number} is not open")));
    }
    let author = pull["user"]["login"].as_str().unwrap_or_default();
    if !acceptance
        .authors
        .iter()
        .any(|a| a.eq_ignore_ascii_case(author))
    {
        return Err(Error::Host(format!(
            "pull request #{number} was opened by {author:?}, who is not on the workload's team"
        )));
    }
    let mut changed = Changed::default();
    for page in 1.. {
        let files: Value = client
            .get(
                format!("{base}/pulls/{number}/files?per_page=100&page={page}"),
                None::<&()>,
            )
            .await
            .map_err(host)?;
        let files = files.as_array().map(Vec::as_slice).unwrap_or_default();
        changed.add(files);
        if files.len() < 100 {
            break;
        }
    }
    // GitHub lists no more of them than this: past it, tenir accept cannot
    // tell which other workloads the pull request changes.
    const CHANGED_FILES_MAX: usize = 3000;
    if changed.paths.len() >= CHANGED_FILES_MAX {
        return Err(Error::Host(format!(
            "pull request #{number} changes {CHANGED_FILES_MAX} files or more, more than GitHub lists, so tenir accept cannot read it whole: split it"
        )));
    }
    let holds = changed.paths.iter().any(|path| path == acceptance.path);
    if !holds {
        return Err(Error::Host(format!(
            "pull request #{number} does not hold {}",
            acceptance.path
        )));
    }
    let mut head = pull["head"]["sha"].as_str().unwrap_or_default().to_owned();
    // Main may have moved since the declaration: main is brought into it
    // first, as the person's "Update branch" does, so that the gate judges
    // the declaration's own changes over main as it is, and not their
    // undoing. Whether it moved is read from the comparison with its base,
    // how far behind it is, since GitHub's own word for it is given only
    // where branch protection asks for it.
    let base_ref = pull["base"]["ref"].as_str().unwrap_or("main").to_owned();
    let compared: Value = client
        .get(
            format!("{base}/compare/{}...{head}", url_encoded(&base_ref)),
            None::<&()>,
        )
        .await
        .map_err(host)?;
    let behind = compared["behind_by"].as_u64().unwrap_or(0);
    let main = compared["base_commit"]["sha"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pull = if behind > 0 {
        let updated: Result<Value, _> = once
            .put(
                format!("{base}/pulls/{number}/update-branch"),
                Some(&serde_json::json!({ "expected_head_sha": head })),
            )
            .await;
        if let Err(e) = updated {
            let why = said(&e);
            if comes_back(&e) {
                return Err(Error::Host(format!(
                    "{why}, so whether main is brought into pull request #{number} is not known: accept again, and it goes on from there"
                )));
            }
            let from_fork = pull["head"]["repo"]["full_name"] != pull["base"]["repo"]["full_name"];
            return Err(Error::Host(
                if why.to_ascii_lowercase().contains("conflict") {
                    crate::local::conflict_words(number)
                } else if from_fork && pull["maintainer_can_modify"].as_bool() != Some(true) {
                    format!(
                        "main moved {behind} commits past pull request #{number}, which comes from a fork that does not allow edits by maintainers: its author brings main into it, then accept again"
                    )
                } else {
                    format!(
                        "main moved {behind} commits past pull request #{number}, and GitHub did not bring it in: {why}"
                    )
                },
            ));
        }
        done.updating = true;
        let mut updated = None;
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let now: Value = client
                .get(format!("{base}/pulls/{number}"), None::<&()>)
                .await
                .map_err(host)?;
            if now["head"]["sha"].as_str().is_some_and(|sha| sha != head) {
                done.main = true;
                updated = Some(now);
                break;
            }
        }
        let updated = updated.ok_or_else(|| {
            Error::Host(format!(
                "pull request #{number} is behind its base, and GitHub did not bring its base into it within a minute: update the branch, then accept again"
            ))
        })?;
        head = updated["head"]["sha"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let me: Value = client.get("/user", None::<&()>).await.map_err(host)?;
        let login = me["login"]
            .as_str()
            .unwrap_or("the person who accepts")
            .to_owned();
        let _: Value = once
            .post(
                format!("{base}/issues/{number}/comments"),
                Some(&serde_json::json!({ "body": crate::drafted::brought_main_words(&login) })),
            )
            .await
            .map_err(host)?;
        updated
    } else {
        pull
    };
    // What the card says was made on main as it was then: where main moved
    // since in what the card reads, Tenir posts a new card, and the person
    // accepts that one. The card is Tenir's latest that nobody edited, the
    // one the keeper reads and the draft is committed from.
    let comments = comments_of(client, base, number).await?;
    let answers = Answers {
        comments: &comments,
        bot: acceptance.bot,
    };
    let touched = touched(client, base, &pull, &head, &changed).await?;
    let folder = drafted::folder_of(acceptance.path).unwrap_or(acceptance.path);
    let file = touched.get(folder).and_then(File::now).map(<[u8]>::to_vec);
    let card = answers.card(folder, file.as_deref());
    let card_main = card.and_then(|c| crate::drafted::card_main(&c.body));
    if let Some(card_main) = card_main
        && !main.is_empty()
        && card_main.0 != main
    {
        let moved: Value = client
            .get(
                format!("{base}/compare/{}...{main}", card_main.0),
                None::<&()>,
            )
            .await
            .map_err(host)?;
        // GitHub lists at most this many files of a comparison: past it,
        // what moved cannot be read whole, and accepting stops.
        const COMPARED_FILES_MAX: usize = 300;
        let files = moved["files"].as_array().cloned().unwrap_or_default();
        if files.len() >= COMPARED_FILES_MAX {
            return Err(Error::Host(format!(
                "main moved since Tenir's card on pull request #{number} by {} files or more, more than GitHub lists of a comparison, so tenir accept cannot tell whether the charter or other workloads changed, and the card may no longer hold: wait for Tenir's next card, or check them and merge it yourself",
                COMPARED_FILES_MAX
            )));
        }
        let paths: Vec<String> = files
            .iter()
            .filter_map(|f| f["filename"].as_str())
            .filter(|p| crate::drafted::card_reads(p, acceptance.path))
            .map(str::to_owned)
            .collect();
        if crate::drafted::charter_moved(&paths) {
            return Err(Error::Host(crate::drafted::card_moved_words(
                number, &paths,
            )));
        }
        if !paths.is_empty() {
            let in_folder = |p: &str| p.starts_with(&format!("{folder}/"));
            let main_files = files_at(client, base, &main, record_part).await?;
            let head_files = files_at(client, base, &head, in_folder).await?;
            (acceptance.card_holds)(&crate::drafted::CardOnMain {
                card: card.map(|c| c.body.as_str()).unwrap_or_default(),
                main: &main_files,
                head: &head_files,
                folder,
                author: pull["user"]["login"].as_str().unwrap_or_default(),
                moved: &paths,
            })
            .map_err(|what| Error::Host(what.words(number, &paths)))?;
        }
    }
    let model = accepts_a_model(client, base, number, &head, answers, &touched, folder).await?;
    let app = match acceptance.check_app {
        Some(app) => app,
        None => {
            let variable: Value = client
                .get(
                    format!("{base}/actions/variables/TENIR_VERIFY_APP_ID"),
                    None::<&()>,
                )
                .await
                .map_err(|e| {
                    if comes_back(&e) {
                        return host(e);
                    }
                    Error::Host(format!(
                        "the record repository's variable TENIR_VERIFY_APP_ID cannot be read ({}): name the tenir-verify app's id with --verify-app",
                        said(&e)
                    ))
                })?;
            variable["value"]
                .as_str()
                .and_then(|v| v.trim().parse().ok())
                .ok_or_else(|| Error::Host("TENIR_VERIFY_APP_ID is not an app id".into()))?
        }
    };
    let edited = card.is_none()
        && comments
            .iter()
            .any(|c| c.is_edited_of(acceptance.bot) && drafted::is_card(&c.body));
    // Every card of Tenir's was edited after it was posted: none holds, and
    // the keeper posts a new one.
    if edited {
        return Err(Error::Host(format!(
            "Tenir's card on pull request #{number} was edited after Tenir posted it, and anyone who may write to the repository may edit a comment, so it holds nothing and tenir accept commits nothing: Tenir posts a new card by itself; read it, then accept again"
        )));
    }
    let at = format!("pull request #{number}");
    if let Some(why) = answers.of_another(&at, folder, file.as_deref()) {
        return Err(Error::Host(why));
    }
    let committed = match card {
        Some(card) => commit_draft(person, base, &pull, &head, card, folder, signature).await?,
        None => None,
    };
    done.committed = committed.is_some();
    if let Some(committed) = &committed {
        // GitHub moves the pull request a moment after its branch, and takes
        // no approval of the commit before. A read that fails says nothing
        // of that, and one after another means that GitHub is away.
        const FAILED_READS_MAX: u32 = 5;
        let mut failed = 0;
        let mut moved = false;
        for _ in 0..30 {
            match head_of(client, base, number).await {
                Ok(now) if now == head => failed = 0,
                Ok(_) => {
                    moved = true;
                    break;
                }
                Err(e) => {
                    failed += 1;
                    if failed == FAILED_READS_MAX {
                        return Err(e);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if !moved {
            return Err(Error::Host(format!(
                "Tenir's draft is committed to the branch of {at} in your name, and GitHub does not show it on the pull request yet, so nothing is approved or merged: accept again in a moment, and it goes on from there"
            )));
        }
        head.clone_from(committed);
    }
    let approved: Result<Value, _> = once
        .post(
            format!("{base}/pulls/{number}/reviews"),
            Some(&json!({ "commit_id": head, "event": "APPROVE",
                "body": "Accepted with tenir accept." })),
        )
        .await;
    done.approving = approved.as_ref().is_err_and(comes_back);
    // Where somebody pushed since, GitHub refuses it, or keeps it on the
    // commit that was read, where it counts for nothing.
    if !done.approving
        && head_of(client, base, number)
            .await
            .is_ok_and(|now| now != head)
    {
        return Err(Error::Host(drafted::head_moved_words(&at)));
    }
    let approved = match approved {
        Ok(_) => true,
        // A person's own pull request.
        Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 422 => false,
        Err(e) => return Err(host(e)),
    };
    done.approved = approved;
    Ok(Prepared {
        pull,
        number,
        head,
        model,
        file,
        committed: committed.is_some(),
        approved,
        app,
    })
}

/// The check runs of the gate's check that its app posted on a commit.
async fn check_runs(
    client: &Octocrab,
    base: &str,
    head: &str,
    check: &str,
    app: u64,
) -> Result<Value, octocrab::Error> {
    client
        .get(
            format!("{base}/commits/{head}/check-runs?check_name={check}&app_id={app}"),
            None::<&()>,
        )
        .await
}

/// Merges the prepared pull request, in the person's name, while its head
/// is still the one the gate passed.
///
/// A model is merged only on the card that it was accepted on: while the
/// gate judged it, Tenir may have found that it cannot be served.
async fn merge_prepared(
    person: &Person,
    base: &str,
    prepared: &Prepared,
    acceptance: &Acceptance<'_>,
    signature: Option<&Value>,
) -> Result<(), Error> {
    let client = &person.reads;
    let number = prepared.number;
    let at = format!("pull request #{number}");
    let stops = |why| Err(Error::NotMergeable { number, why });
    if let Some(card) = &prepared.model {
        let comments = comments_of(client, base, number).await?;
        let answers = Answers {
            comments: &comments,
            bot: acceptance.bot,
        };
        let folder = drafted::folder_of(acceptance.path).unwrap_or(acceptance.path);
        if answers.newest(folder, prepared.file.as_deref()) != Newest::Said(card) {
            return stops(drafted::answered_again_words(&at));
        }
        if head_of(client, base, number).await? != prepared.head {
            return stops(drafted::head_moved_words(&at));
        }
    }
    let id = prepared.pull["node_id"]
        .as_str()
        .ok_or_else(|| Error::Host(format!("GitHub gave pull request #{number} no node id")))?;
    let Err(e) = merge_signed(&person.once, id, "MERGE", signature, Some(&prepared.head)).await
    else {
        return Ok(());
    };
    // An answer that was lost may be of a merge that was made.
    let now = pull_now(client, base, number).await.ok();
    let there = now.as_ref().and_then(|now| now["head"]["sha"].as_str());
    let same = there == Some(&prepared.head);
    if same && now.as_ref().is_some_and(|now| now["merged"] == true) {
        return Ok(());
    }
    if comes_back(&e) {
        return Err(Error::Host(format!(
            "{}, so whether {at} is merged is not known: look at it there, and accept again if it is still open",
            said(&e)
        )));
    }
    if there.is_some() && !same {
        return stops(drafted::head_moved_words(&at));
    }
    stops(said(&e))
}

/// A pull request as it is now.
async fn pull_now(client: &Octocrab, base: &str, number: u64) -> Result<Value, Error> {
    let pull = client.get(format!("{base}/pulls/{number}"), None::<&()>);
    pull.await.map_err(host)
}

/// The commit that a pull request's branch is at now.
async fn head_of(client: &Octocrab, base: &str, number: u64) -> Result<String, Error> {
    let pull = pull_now(client, base, number).await?;
    Ok(pull["head"]["sha"].as_str().unwrap_or_default().to_owned())
}

/// Starts the gate's workflow from the main branch, for one pull request or
/// for every open one, as `gh workflow run` does. GitHub answers with the
/// run's id; one that does not, as GitHub did before, has its run found by
/// when it was asked for.
async fn run_workflow(
    client: &Octocrab,
    base: &str,
    workflow: &str,
    number: Option<u64>,
) -> Result<AskedRun, Error> {
    let inputs = number.map_or_else(|| json!({}), |n| json!({ "pr": n.to_string() }));
    let body = json!({ "ref": MAIN, "inputs": inputs });
    let at = Timestamp::now();
    let response = client
        ._post(
            format!("{base}/actions/workflows/{workflow}/dispatches"),
            Some(&body),
        )
        .await
        .map_err(host)?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Host(format!(
            "asking the gate's workflow to run: {status}"
        )));
    }
    let id = client
        .body_to_string(response)
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
        .and_then(|run| run["workflow_run_id"].as_u64());
    Ok(AskedRun { id, at })
}

/// Commits to the pull request, in the person's name, the files of the draft
/// on Tenir's `card` that its head lacks, and gives the new head when it made
/// a commit. A file the person changed after the card is theirs.
async fn commit_draft(
    person: &Person,
    base: &str,
    pull: &Value,
    head: &str,
    card: &Comment,
    dir: &str,
    signature: Option<&Value>,
) -> Result<Option<String>, Error> {
    let client = &person.reads;
    let number = pull["number"].as_u64().unwrap_or_default();
    // A card from before Tenir put its drafts in its cards holds none: the
    // draft is on the pull request already.
    let Some(draft) = Draft::read(&card.body) else {
        return Ok(None);
    };
    if !drafted::within(&draft, dir) {
        return Err(Error::Host(format!(
            "Tenir's card on pull request #{number} holds files outside {dir}/: nothing is committed"
        )));
    }
    let mut lacking = Vec::new();
    for (path, bytes) in &draft.files {
        let now = read_at(client, base, path, head).await?;
        let has = now.as_ref().map(|(b, _)| b.as_slice());
        let same = has == Some(bytes.as_slice());
        let then = if !same && drafted::is_revision(&draft.on.0) {
            read_at(client, base, path, &draft.on.0)
                .await
                .ok()
                .map(|found| found.map(|(b, _)| b))
        } else {
            None
        };
        if same {
            continue;
        }
        if drafted::lacks(bytes, has, then.as_ref().map(Option::as_deref)) {
            lacking.push((path.as_str(), bytes.as_slice()));
        } else if let Some((now, tried)) = has.and_then(|has| drafted::image_differs(bytes, has)) {
            // What is accepted is what the card tried.
            return Err(Error::Host(drafted::image_differs_words(
                &format!("pull request #{number}'s head"),
                &now,
                &tried,
            )));
        }
    }
    if lacking.is_empty() {
        return Ok(None);
    }
    let same = pull["head"]["repo"]["id"].as_u64().is_some()
        && pull["head"]["repo"]["id"] == pull["base"]["repo"]["id"];
    let from_here = pull["head"]["repo"]["full_name"]
        .as_str()
        .is_some_and(|name| {
            base.trim_start_matches("/repos/")
                .eq_ignore_ascii_case(name)
        });
    if !(same || from_here) {
        return Err(Error::Host(format!(
            "pull request #{number} comes from a fork, where tenir accept does not commit: commit Tenir's draft to it yourself"
        )));
    }
    let commit = commit_on(person, base, head, &lacking, dir, signature).await?;
    // The branch moves to it only from the head that was read: its parent is
    // that head, and GitHub refuses a move that would leave out a commit.
    // What was taken off the branch meanwhile would come back by it, so the
    // head is read once more first.
    let moved = || {
        Err(Error::Host(drafted::head_moved_words(&format!(
            "pull request #{number}"
        ))))
    };
    if head_of(client, base, number).await? != head {
        return moved();
    }
    let branch = pull["head"]["ref"].as_str().unwrap_or_default();
    let pushed: Result<Value, _> = person
        .once
        .patch(
            format!("{base}/git/refs/heads/{}", url_path(branch)),
            Some(&json!({ "sha": commit, "force": false })),
        )
        .await;
    match pushed {
        Ok(_) => Ok(Some(commit)),
        // An answer that was lost may be of a move that was made.
        Err(e) => match head_of(client, base, number).await {
            Ok(now) if now == commit => Ok(Some(commit)),
            Ok(now) if now != head => moved(),
            Ok(_) => Err(host(e)),
            Err(_) => Err(Error::Host(format!(
                "{}, so whether Tenir's draft is committed to pull request #{number} is not known: accept again, and it goes on from there",
                said(&e)
            ))),
        },
    }
}

/// Makes a commit of `files` on the commit `head`, on no branch yet, and gives
/// its id.
async fn commit_on(
    person: &Person,
    base: &str,
    head: &str,
    files: &[(&str, &[u8])],
    dir: &str,
    signature: Option<&Value>,
) -> Result<String, Error> {
    let made = |made: &Value| {
        let sha = made["sha"].as_str().map(str::to_owned);
        sha.ok_or_else(|| Error::Host("GitHub gave no commit for Tenir's draft".into()))
    };
    let on: Value = person
        .reads
        .get(format!("{base}/git/commits/{head}"), None::<&()>)
        .await
        .map_err(host)?;
    let files: Vec<Value> = files
        .iter()
        .map(|(path, bytes)| {
            json!({ "path": path, "mode": "100644", "type": "blob",
                "content": String::from_utf8_lossy(bytes) })
        })
        .collect();
    let tree: Value = person
        .once
        .post(
            format!("{base}/git/trees"),
            Some(&json!({ "base_tree": on["tree"]["sha"], "tree": files })),
        )
        .await
        .map_err(host)?;
    let commit = json!({
        "message": format!("Tenir's draft of {dir}, accepted with tenir accept"),
        "tree": made(&tree)?,
        "parents": [head],
    });
    let commit: Value = person
        .once
        .post(
            format!("{base}/git/commits"),
            Some(&signed(commit, signature)),
        )
        .await
        .map_err(host)?;
    made(&commit)
}

/// The workloads that a pull request touches, each by its folder.
async fn touched(
    client: &Octocrab,
    base: &str,
    pull: &Value,
    head: &str,
    changed: &Changed,
) -> Result<Touched, Error> {
    let main = pull["base"]["ref"].as_str().unwrap_or(MAIN);
    let mut touched = Touched::new();
    for folder in changed.folders() {
        let path = format!("{folder}/workload.yaml");
        let head = read_at(client, base, &path, head).await?;
        let main = read_at(client, base, &path, main).await?;
        let bytes = |found: Option<(Vec<u8>, String)>| found.map(|(bytes, _)| bytes);
        let file = File {
            head: bytes(head),
            main: bytes(main),
        };
        touched.insert(folder, file);
    }
    Ok(touched)
}

/// The card that the workload of `folder` is accepted on, when it is a model
/// that may be accepted now. `None` for a task and an agent, and an error that
/// says why for a model that may not be.
async fn accepts_a_model(
    client: &Octocrab,
    base: &str,
    number: u64,
    head: &str,
    answers: Answers<'_>,
    touched: &Touched,
    folder: &str,
) -> Result<Option<String>, Error> {
    let at = format!("pull request #{number}");
    if let Some(why) = drafted::together_words(&at, touched, answers) {
        return Err(Error::Host(why));
    }
    if !drafted::models(touched, answers).contains(&folder) {
        return Ok(None);
    }
    let newest = answers.newest(folder, touched.get(folder).and_then(File::now));
    let own = |path: &str| drafted::folder_of(path) == Some(folder);
    let now = files_at(client, base, head, own).await?;
    let draft = newest.said().and_then(Draft::read);
    let on = match draft.filter(|draft| drafted::is_revision(&draft.on.0)) {
        Some(draft) => {
            let on = files_at(client, base, &draft.on.0, own).await;
            Some(on.map_err(|e| {
                Error::Host(format!(
                    "what Tenir's card on {at} was made from cannot be read, so nothing is accepted on it: {e}"
                ))
            })?)
        }
        None => None,
    };
    match drafted::model_waits(&at, folder, newest, &now, on.as_ref()) {
        Some(why) => Err(Error::Host(why)),
        None => Ok(newest.said().map(str::to_owned)),
    }
}

/// Whether a path is of the record that the gate's dry run of a card reads:
/// the charter, the decisions, the workloads and each platform's file. Its
/// two sides are main as it is and main with the declaration's folder
/// replaced, so they differ in that folder alone. Beside the changes, the
/// gate reads only the charter, the workloads, the decisions a change names
/// and the platform file (a draft's expiry, whether a cluster is empty).
/// The changelog is read only for a first build, and patches, generated
/// trees, the gate's workflow and CODEOWNERS only as changes of their own:
/// none is a change here, so leaving them out of both sides changes no
/// verdict. The errors the gate finds in a platform file's settings do not
/// reach the dry run, which reads verdicts alone.
fn record_part(path: &str) -> bool {
    matches!(
        tenir_record::RecordPath::parse(path),
        Ok(tenir_record::RecordPath::Charter { .. }
            | tenir_record::RecordPath::Decision { .. }
            | tenir_record::RecordPath::Workload { .. }
            | tenir_record::RecordPath::Scenario { .. }
            | tenir_record::RecordPath::ScenarioFile { .. }
            | tenir_record::RecordPath::Platform { .. })
    )
}

/// The files at a revision whose paths `keep` takes, by path.
async fn files_at(
    client: &Octocrab,
    base: &str,
    revision: &str,
    keep: impl Fn(&str) -> bool,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, Error> {
    let tree: Value = client
        .get(
            format!("{base}/git/trees/{}?recursive=1", url_encoded(revision)),
            None::<&()>,
        )
        .await
        .map_err(host)?;
    if tree["truncated"].as_bool() == Some(true) {
        return Err(Error::Host(format!(
            "GitHub listed {revision} only in part, so tenir accept cannot read the record there whole"
        )));
    }
    let mut files = std::collections::BTreeMap::new();
    for entry in tree["tree"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == "blob")
    {
        let Some(path) = entry["path"].as_str().filter(|p| keep(p)) else {
            continue;
        };
        // A file left out, or one too large for the contents API, whose
        // content then comes back empty, would read as a record without
        // it: what is said of the card again would be of another record.
        let Some((bytes, _)) = read_at(client, base, path, revision).await? else {
            return Err(Error::Host(format!(
                "GitHub listed {path} at {revision} and did not give it, so tenir accept cannot read the record there whole"
            )));
        };
        if bytes.is_empty() && entry["size"].as_u64().is_some_and(|size| size > 0) {
            return Err(Error::Host(format!(
                "GitHub gave {path} at {revision} empty, though it holds {} bytes, so tenir accept cannot read the record there whole",
                entry["size"]
            )));
        }
        files.insert(path.to_owned(), bytes);
    }
    Ok(files)
}

/// A file at a revision, with its blob's sha, or `None` where the revision
/// does not have it.
pub(crate) async fn read_at(
    client: &Octocrab,
    base: &str,
    path: &str,
    revision: &str,
) -> Result<Option<(Vec<u8>, String)>, Error> {
    let found: Result<Value, _> = client
        .get(
            format!(
                "{base}/contents/{}?ref={}",
                url_path(path),
                url_encoded(revision)
            ),
            None::<&()>,
        )
        .await;
    let file = match found {
        Ok(file) => file,
        Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
            return Ok(None);
        }
        Err(e) => return Err(host(e)),
    };
    let content: String = file["content"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let bytes = STANDARD
        .decode(content)
        .map_err(|e| Error::Host(format!("{path} at {revision}: {e}")))?;
    let sha = file["sha"].as_str().unwrap_or_default().to_owned();
    Ok(Some((bytes, sha)))
}

/// The gate's result from the check runs of a commit: the latest run of the
/// check that the gate's app posted. The query asks GitHub for that app's
/// runs alone, and each run's app is checked again here.
fn gate(checks: &Value, app: u64) -> Gate {
    latest(checks, app).map_or(Gate::Pending, verdict)
}

/// The latest run of the gate's check that its app posted.
fn latest(checks: &Value, app: u64) -> Option<&Value> {
    checks["check_runs"]
        .as_array()?
        .iter()
        .find(|run| run["app"]["id"].as_u64() == Some(app))
}

/// What one run of the gate's check says.
fn verdict(run: &Value) -> Gate {
    match (run["status"].as_str(), run["conclusion"].as_str()) {
        (Some("completed"), Some("success")) => Gate::Passed,
        (Some("completed"), _) => Gate::Failed {
            summary: run["output"]["title"]
                .as_str()
                .or_else(|| run["output"]["summary"].as_str())
                .unwrap_or("tenir verify failed")
                .to_owned(),
        },
        _ => Gate::Pending,
    }
}

/// The report of one run of the gate's check: its summary, which the
/// gate's workflow writes as one block of `tenir verify`'s report, or else
/// its title.
fn report(run: &Value) -> String {
    let output = &run["output"];
    match output["summary"].as_str().map(str::trim) {
        Some(summary) if !summary.is_empty() => summary
            .strip_prefix("```")
            .and_then(|s| s.strip_suffix("```"))
            .unwrap_or(summary)
            .trim_matches('\n')
            .to_owned(),
        _ => output["title"]
            .as_str()
            .unwrap_or("tenir verify failed")
            .to_owned(),
    }
}

/// The pull request that was merged into main as `revision`, among `pulls`.
fn merged_as(pulls: &Value, revision: &Revision) -> Option<Value> {
    pulls
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| {
            p["merge_commit_sha"].as_str() == Some(revision.0.as_str())
                && p["merged_at"].is_string()
                && p["base"]["ref"].as_str() == Some(MAIN)
        })
        .cloned()
}

/// The logins that pushed to a branch, from its activity, newest first:
/// whatever moved it up to `until`, since it was created, a pull request
/// merged into it too. A creation after the pull request was `opened` begins
/// nothing anew, so who pushed before still counts; who restored the branch
/// as it was deleted pushed nothing. `None` when the activity does not reach
/// the creation, names an account GitHub no longer has, or does not have the
/// push of `head` yet. The gate's workflow reads the same by the same rules.
fn pushed(
    activity: &[Value],
    opened: Option<Timestamp>,
    until: Option<Timestamp>,
    head: Option<&str>,
) -> Option<Vec<String>> {
    let time = |entry: &Value| Timestamp::parse(entry["timestamp"].as_str()?).ok();
    let is_later = |entry: &Value| time(entry).zip(until).is_some_and(|(at, until)| at > until);
    let is = |entry: &Value, kind: &str| entry["activity_type"].as_str() == Some(kind);
    let mut entries = activity.iter().filter(|e| !is_later(e)).peekable();
    let mut wanted = head;
    let mut logins: Vec<String> = Vec::new();
    while let Some(entry) = entries.next() {
        if is(entry, "branch_deletion") {
            continue;
        }
        if let Some(head) = wanted.take()
            && entry["after"].as_str() != Some(head)
        {
            return None;
        }
        let is_creation = is(entry, "branch_creation");
        let since = |opened| time(entry).is_some_and(|at| at <= opened);
        let is_first = is_creation && opened.is_none_or(since);
        let is_restored = |was: &&Value| {
            is(was, "branch_deletion")
                && was["before"].is_string()
                && was["before"] == entry["after"]
        };
        if is_creation && !is_first && entries.peek().is_some_and(is_restored) {
            continue;
        }
        let login = entry["actor"]["login"].as_str()?;
        if !logins.iter().any(|l| l.eq_ignore_ascii_case(login)) {
            logins.push(login.to_owned());
        }
        if is_first || (is_creation && entries.peek().is_none()) {
            logins.sort();
            return Some(logins);
        }
    }
    None
}

/// `text` as one component of a URL's query.
fn url_encoded(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A path of the record, or a branch, as the parts of a URL.
fn url_path(path: &str) -> String {
    let parts: Vec<String> = path.split('/').map(url_encoded).collect();
    parts.join("/")
}

/// Those of `reviews` that were given on the commit `head`: the gate counts no
/// other, since GitHub keeps the reviews of an earlier head.
fn of_head(reviews: &Value, head: &str) -> Value {
    let reviews = reviews.as_array().into_iter().flatten();
    let of_head = reviews.filter(|r| r["commit_id"].as_str() == Some(head));
    Value::Array(of_head.cloned().collect())
}

/// The logins whose latest review approves.
fn approvals(reviews: &Value) -> Vec<String> {
    let mut latest: BTreeMap<String, String> = BTreeMap::new();
    for review in reviews.as_array().into_iter().flatten() {
        let (Some(login), Some(state)) =
            (review["user"]["login"].as_str(), review["state"].as_str())
        else {
            continue;
        };
        if state == "COMMENTED" {
            continue;
        }
        latest.insert(login.to_owned(), state.to_owned());
    }
    latest
        .into_iter()
        .filter(|(_, state)| state == "APPROVED")
        .map(|(login, _)| login)
        .collect()
}

/// The app's sign-in token: an RS256 JSON Web Token, valid nine minutes.
pub fn jwt(app: &App, now: SystemTime) -> Result<String, Error> {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map_err(|e| Error::Host(e.to_string()))?
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({ "iat": seconds - 60, "exp": seconds + 540, "iss": app.id })
            .to_string()
            .as_bytes(),
    );
    let message = format!("{header}.{claims}");
    let key = key(&app.private_key_pem)?;
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        message.as_bytes(),
        &mut signature,
    )
    .map_err(|_| Error::Host("signing the app's token failed".into()))?;
    Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// An RSA private key from PEM, PKCS#1 as GitHub hands it out, or PKCS#8.
fn key(pem: &str) -> Result<RsaKeyPair, Error> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .concat();
    let der = STANDARD
        .decode(body.trim())
        .map_err(|_| Error::Host("the app's private key is not PEM".into()))?;
    let parsed = if pem.contains("BEGIN RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der)
    };
    parsed.map_err(|e| Error::Host(format!("the app's private key: {e}")))
}

/// A call to GitHub that failed, in words.
pub(crate) fn host(error: octocrab::Error) -> Error {
    Error::GitHub {
        why: said(&error),
        again: comes_back(&error),
    }
}

/// Whether the same call may be answered the next time: GitHub gave no answer,
/// or one of a server that fails or is asked too much.
fn comes_back(error: &octocrab::Error) -> bool {
    use octocrab::Error as E;
    match error {
        E::GitHub { source, .. } => {
            let code = source.status_code;
            code.is_server_error() || matches!(code.as_u16(), 408 | 429) || out_of_calls(source)
        }
        E::Http { .. }
        | E::Service { .. }
        | E::Hyper { .. }
        | E::InvalidUtf8 { .. }
        | E::Serde { .. }
        | E::Json { .. } => true,
        _ => false,
    }
}

/// Whether GitHub refuses for its limit on how much is asked of it.
fn out_of_calls(error: &octocrab::GitHubError) -> bool {
    error.status_code.as_u16() == 403 && error.message.to_lowercase().contains("rate limit")
}

/// How the installation's requests are made again. Past GitHub's rate
/// limit, GitHub answers 403 or 429 and names when to ask again, in
/// `retry-after` or in `x-ratelimit-reset` with `x-ratelimit-remaining: 0`:
/// the request waits until then, says so in the log, and is made again,
/// as GitHub asks. A 403 that names no such time is a refusal and fails at
/// once, and a server's error or a broken connection is tried again at
/// once, as octocrab's default does.
fn waits_for_the_reset(rate_limit: &RateLimit) -> RetryConfig {
    RetryConfig::HandleRateLimits {
        metrics: std::sync::Arc::new(SaysItWaits(rate_limit.clone())),
        max_retries: 3,
        min_wait_seconds: 60,
        retry_on_forbidden: false,
    }
}

/// Writes each wait for GitHub's rate limit to the log, and keeps when it
/// ends.
struct SaysItWaits(RateLimit);

impl RateLimitMetrics for SaysItWaits {
    fn retry_after_error(&self, _: &http::Request<OctoBody>, _: http::StatusCode, _: usize) {}

    fn rate_limited(
        &self,
        request: &http::Request<OctoBody>,
        status: http::StatusCode,
        _: usize,
        waiting_seconds: u64,
    ) {
        self.0
            .waits_until(SystemTime::now() + Duration::from_secs(waiting_seconds));
        eprintln!(
            "tenir: GitHub answered {status} to {} {}: the rate limit of Tenir's app is reached, so the request waits {waiting_seconds}s, until GitHub's reset, and is made again",
            request.method(),
            request.uri().path()
        );
    }
}

/// What a call to GitHub that failed says: GitHub's status, its message and
/// the details it lists, which say why nothing was done, and where GitHub gave
/// no answer of its own, what happened.
fn said(error: &octocrab::Error) -> String {
    use octocrab::Error as E;
    match error {
        E::GitHub { source, .. } => {
            let details = source.errors.iter().flatten().filter_map(|detail| {
                let text = detail.get("message").or_else(|| detail.get("code"));
                text.and_then(Value::as_str)
            });
            let details: Vec<&str> = std::iter::once(source.message.as_str())
                .chain(details)
                .filter_map(in_a_line)
                .collect();
            let status = source.status_code;
            if details.is_empty() {
                format!("GitHub answered {status}")
            } else {
                format!("GitHub answered {status}: {}", details.join("; "))
            }
        }
        E::Graphql { source, .. } => {
            let said: Vec<&str> = source
                .0
                .iter()
                .filter_map(|e| in_a_line(&e.message))
                .collect();
            format!("GitHub refused it: {}", said.join("; "))
        }
        E::Uri { .. } | E::UriParse { .. } => {
            "GitHub was not asked: its address, or the address of what is read there, is no URL"
                .to_owned()
        }
        E::InvalidUtf8 { .. } | E::Serde { .. } | E::Json { .. } => {
            "GitHub gave an answer that does not read".to_owned()
        }
        _ => {
            let mut last: &dyn std::error::Error = error;
            while let Some(source) = last.source() {
                last = source;
            }
            match in_a_line(&last.to_string()) {
                Some(why) => format!("GitHub gave no answer: {why}"),
                None => "GitHub gave no answer".to_owned(),
            }
        }
    }
}

/// A message as it stands in a sentence: `None` where it is no message, as the
/// page that a server in front of GitHub answers with.
fn in_a_line(message: &str) -> Option<&str> {
    const LONGEST: usize = 300;
    let line = message.trim();
    let is_one = !line.starts_with(['<', '{', '[']) && !line.contains('\n');
    (is_one && !line.is_empty() && line.len() <= LONGEST).then_some(line)
}

#[cfg(test)]
mod tests {
    use ring::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;

    /// An entry of a branch's activity: what it was, when, by whom, and where
    /// the branch was before and after.
    fn moved(kind: &str, hour: u8, by: &str, before: &str, after: &str) -> Value {
        json!({
            "activity_type": kind, "timestamp": format!("2026-12-01T{hour:02}:00:00Z"),
            "actor": { "login": by }, "before": before, "after": after,
        })
    }

    #[test]
    fn who_pushed_is_read_up_to_the_merge_since_the_branch_was_created() {
        let activity = [
            moved("push", 10, "later", "4", "5"),
            moved("push", 8, "bob", "3", "4"),
            moved("pr_merge", 7, "carol", "2", "3"),
            moved("force_push", 6, "alice", "1", "2"),
            moved("branch_creation", 5, "alice", "0", "1"),
            moved("branch_deletion", 4, "before", "9", "0"),
            moved("push", 3, "before", "8", "9"),
        ];
        let merged = Timestamp::parse("2026-12-01T09:00:00Z").ok();
        let all = ["alice", "bob", "carol"].map(str::to_owned).to_vec();
        assert_eq!(
            pushed(&activity, None, merged, Some("4")),
            Some(all.clone())
        );
        assert_eq!(pushed(&activity, None, merged, None), Some(all));
        // Without the push of the head, without the branch's creation, or with
        // an account GitHub no longer names, who pushed is not known.
        assert_eq!(pushed(&activity, None, merged, Some("5")), None);
        assert_eq!(pushed(&activity[1..2], None, merged, None), None);
        let mut gone = activity[3..5].to_vec();
        gone[0]["actor"] = Value::Null;
        assert_eq!(pushed(&gone, None, merged, None), None);
    }

    /// Nothing that happens to a branch once its pull request is open takes
    /// away who pushed to it.
    #[test]
    fn a_branch_made_again_keeps_who_pushed_to_it() {
        let opened = Timestamp::parse("2026-12-01T05:30:00Z").ok();
        let names = |who: &[&str]| Some(who.iter().map(ToString::to_string).collect::<Vec<_>>());
        let first = [
            moved("push", 6, "mallory", "1", "2"),
            moved("branch_creation", 5, "tenir[bot]", "0", "1"),
            moved("branch_deletion", 4, "dave", "9", "0"),
            moved("push", 3, "erin", "8", "9"),
        ];
        let after = |newer: &[Value]| [newer, &first[..]].concat();
        // Restored as it was, which is no push.
        let restored = after(&[
            moved("branch_creation", 8, "alice", "0", "2"),
            moved("branch_deletion", 7, "mallory", "2", "0"),
        ]);
        let both = names(&["mallory", "tenir[bot]"]);
        assert_eq!(pushed(&restored, opened, None, Some("2")), both);
        // Made at another commit between, or with a commit on top.
        let detour = after(&[
            moved("branch_creation", 10, "alice", "0", "2"),
            moved("branch_deletion", 9, "carol", "7", "0"),
            moved("branch_creation", 8, "carol", "0", "7"),
            moved("branch_deletion", 7, "mallory", "2", "0"),
        ]);
        let all = names(&["alice", "carol", "mallory", "tenir[bot]"]);
        assert_eq!(pushed(&detour, opened, None, Some("2")), all);
        // A pull request opened since is about the branch as it was made last.
        let later = Timestamp::parse("2026-12-01T10:30:00Z").ok();
        assert_eq!(pushed(&detour, later, None, Some("2")), names(&["alice"]));
        // Whatever the clocks say, the first entry of all is its creation, and
        // a deletion before that says that more is missing.
        let early = Timestamp::parse("2026-12-01T04:59:59Z").ok();
        assert_eq!(pushed(&first[..2], early, None, Some("2")), both);
        assert_eq!(pushed(&first[..3], early, None, Some("2")), None);
    }

    #[test]
    fn a_branch_in_a_query_is_encoded() {
        assert_eq!(
            url_encoded("refs/heads/tenir/a b"),
            "refs%2Fheads%2Ftenir%2Fa%20b"
        );
    }

    /// A throwaway key made for the test, never written to the repository.
    fn test_key() -> Option<String> {
        let out = std::process::Command::new("openssl")
            .args(["genrsa", "2048"])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[test]
    fn the_app_token_is_signed_and_says_who_and_when() {
        let Some(pem) = test_key() else {
            eprintln!("no openssl: skipped");
            return;
        };
        let app = App {
            id: "123456".into(),
            installation: 7,
            private_key_pem: pem.clone(),
        };
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let token = jwt(&app, now).expect("a token");
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            claims,
            json!({ "iat": 1_799_999_940u64, "exp": 1_800_000_540u64, "iss": "123456" })
        );
        let public = key(&pem).unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public.public_key().as_ref())
            .verify(
                format!("{}.{}", parts[0], parts[1]).as_bytes(),
                &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
            )
            .expect("the signature verifies");
    }

    #[test]
    fn approvals_are_each_reviewer_s_latest_review() {
        let reviews = json!([
            { "user": { "login": "alice" }, "state": "APPROVED" },
            { "user": { "login": "alice" }, "state": "CHANGES_REQUESTED" },
            { "user": { "login": "avery" }, "state": "APPROVED" },
            { "user": { "login": "avery" }, "state": "COMMENTED" },
            { "user": { "login": "bob" }, "state": "DISMISSED" },
        ]);
        assert_eq!(approvals(&reviews), ["avery"]);
    }

    #[test]
    fn the_gate_is_the_latest_run_of_the_gate_s_app() {
        let app = json!({ "id": 424242, "slug": "tenir-verify" });
        let other = json!({ "id": 15368, "slug": "github-actions" });
        assert_eq!(gate(&json!({ "check_runs": [] }), 424242), Gate::Pending);
        assert_eq!(
            gate(
                &json!({ "check_runs": [{ "status": "in_progress", "conclusion": null, "app": app }] }),
                424242
            ),
            Gate::Pending
        );
        assert_eq!(
            gate(
                &json!({ "check_runs": [{ "status": "completed", "conclusion": "success", "app": app }] }),
                424242
            ),
            Gate::Passed
        );
        assert_eq!(
            gate(
                &json!({ "check_runs": [{ "status": "completed", "conclusion": "failure", "app": app,
                "output": { "title": "1 of 2 changes are not allowed yet" } }] }),
                424242
            ),
            Gate::Failed {
                summary: "1 of 2 changes are not allowed yet".into()
            }
        );
        // Another app's run of the same name counts for nothing, before or
        // after the gate's own.
        assert_eq!(
            gate(
                &json!({ "check_runs": [{ "status": "completed", "conclusion": "success", "app": other }] }),
                424242
            ),
            Gate::Pending
        );
        assert_eq!(
            gate(
                &json!({ "check_runs": [
                    { "status": "completed", "conclusion": "success", "app": other },
                    { "status": "completed", "conclusion": "failure", "app": app,
                      "output": { "title": "refused" } }] }),
                424242
            ),
            Gate::Failed {
                summary: "refused".into()
            }
        );
    }
}
