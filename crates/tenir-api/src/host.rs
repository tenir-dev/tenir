// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a person's change goes: the record on GitHub, opened with their
//! own token, or Tenir's local Git host, as the suite keeps it, where the
//! change merges once its gate has passed.

use anyhow::{Context, bail};
use tenir_githost::local::LocalHost;
use tenir_githost::{Gate, GitHost, NewChange};
use tenir_record::Snapshot;

/// A change opened in a person's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub number: u64,
    /// Where to see it, on GitHub.
    pub url: Option<String>,
    /// Whether it merged, on the local host.
    pub merged: bool,
}

/// The record at the head of the local host's main branch.
pub async fn local_record(host: &LocalHost) -> anyhow::Result<Snapshot> {
    let head = host.head().await?;
    let (record, _) = Snapshot::from_git(host.repository(), &head.0)?;
    Ok(record)
}

/// Opens the change on the local host in the person's name, and merges it
/// once the gate has passed.
pub async fn open_local(
    host: &LocalHost,
    login: &str,
    change: NewChange,
) -> anyhow::Result<Opened> {
    let opened = host.open_change_as(change, login)?;
    let status = host.change(&opened).await?;
    if status.gate != Gate::Passed {
        bail!(
            "pull request #{} waits on the gate: {:?}",
            opened.number,
            status.gate
        );
    }
    host.merge(&opened).await?;
    Ok(Opened {
        number: opened.number,
        url: None,
        merged: true,
    })
}

/// What of Tenir's draft the head of a declaration's pull request on the
/// local host lacks, to commit in the person's name: the files on Tenir's
/// latest card, the one the charter's `bot` wrote, that `head` does not
/// have yet. A file the person changed after the card is theirs and is not
/// in it. `path` is the workload's file: the draft holds nothing outside
/// its directory.
pub fn draft_lacking(
    repository: &std::path::Path,
    comments: &[tenir_githost::Comment],
    bot: &str,
    head: &tenir_githost::Revision,
    path: &str,
) -> anyhow::Result<tenir_githost::Files> {
    use tenir_githost::drafted;
    let mut lacking = tenir_githost::Files::new();
    let newest = comments
        .iter()
        .rev()
        .find(|c| c.author.eq_ignore_ascii_case(bot) && drafted::is_answer(&c.body))
        .map(|c| c.body.as_str());
    let (now, _) = Snapshot::from_git(repository, &head.0)?;
    let at_head = |file: &str| now.files.get(file).map(Vec::as_slice);
    // A model is accepted only on the card of its file as it is.
    let model_waits = |drafted, drafted_on| {
        let file = drafted::Accepting {
            head: at_head(path),
            drafted,
            drafted_on,
        };
        match drafted::model_waits("the pull request", newest, file) {
            Some(why) => Err(anyhow::anyhow!(why)),
            None => Ok(()),
        }
    };
    let Some(draft) = drafted::latest(comments, bot).and_then(|c| drafted::Draft::read(&c.body))
    else {
        model_waits(None, None)?;
        return Ok(lacking);
    };
    let dir = path.rsplit_once('/').map_or(path, |(dir, _)| dir);
    if !drafted::within(&draft, dir) {
        bail!("Tenir's card holds files outside {dir}/: nothing is committed");
    }
    let then = drafted::is_revision(&draft.on.0)
        .then(|| Snapshot::from_git(repository, &draft.on.0).ok())
        .flatten()
        .map(|(snapshot, _)| snapshot);
    model_waits(
        draft.files.get(path).map(Vec::as_slice),
        then.as_ref()
            .map(|then| then.files.get(path).map(Vec::as_slice)),
    )?;
    for (file, bytes) in draft.files {
        let has = at_head(&file);
        let had = then
            .as_ref()
            .map(|then| then.files.get(&file).map(Vec::as_slice));
        if drafted::lacks(&bytes, has, had) {
            lacking.insert(file, Some(bytes));
        } else if let Some((now, tried)) = has.and_then(|has| drafted::image_differs(&bytes, has)) {
            // What is accepted is what the card tried.
            bail!(drafted::image_differs_words(
                "the pull request's head",
                &now,
                &tried
            ));
        }
    }
    Ok(lacking)
}

/// The record repository on GitHub, and the person's own token.
#[derive(Debug, Clone)]
pub struct GitHub {
    pub api: String,
    pub owner: String,
    pub repo: String,
    pub token: String,
}

impl GitHub {
    /// `owner/name`, with the token.
    pub fn new(api: &str, repository: &str, token: &str) -> anyhow::Result<Self> {
        let (owner, repo) = repository
            .split_once('/')
            .with_context(|| format!("{repository:?} is not owner/name"))?;
        Ok(Self {
            api: api.to_owned(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            token: token.to_owned(),
        })
    }

    /// A file on the main branch, read with the person's token.
    pub async fn read(&self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(tenir_githost::github::read_as_person(
            &self.api,
            &self.owner,
            &self.repo,
            &self.token,
            path,
        )
        .await?)
    }

    /// The files under a directory on the main branch.
    pub async fn list(&self, dir: &str) -> anyhow::Result<Vec<String>> {
        Ok(tenir_githost::github::list_as_person(
            &self.api,
            &self.owner,
            &self.repo,
            &self.token,
            dir,
        )
        .await?)
    }

    /// The parts of the record an action reads: the charter, the decisions
    /// and the workloads' files.
    pub async fn record(&self) -> anyhow::Result<Snapshot> {
        let mut files = std::collections::BTreeMap::new();
        for dir in ["charter/", "decisions/", "workloads/"] {
            for path in self.list(dir).await? {
                if let Some(bytes) = self.read(&path).await? {
                    files.insert(path, bytes);
                }
            }
        }
        let (record, _) = Snapshot::from_files(files);
        Ok(record)
    }

    /// Opens the change in the person's name. It waits for the gate, and the
    /// person merges it then: Tenir merges only its own pull requests.
    pub async fn open(&self, change: &NewChange) -> anyhow::Result<Opened> {
        let (opened, url) = tenir_githost::github::open_as_person(
            &self.api,
            &self.owner,
            &self.repo,
            &self.token,
            change,
        )
        .await?;
        Ok(Opened {
            number: opened.number,
            url: Some(url),
            merged: false,
        })
    }
}
