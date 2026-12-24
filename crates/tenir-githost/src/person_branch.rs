// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The branch a person's request opens from, when GitHub holds it already.
//!
//! `tenir declare`, `decide` and `retire` name the same branch for the same
//! request, so a person who asks a second time meets what the first time
//! left. One rule for all of them, wherever the person asks:
//!
//! - a pull request that is open answers them: nothing is opened beside it;
//! - a branch whose last commit a merged or closed pull request has holds
//!   nothing more, so it goes, and the request starts from main;
//! - a branch that holds nothing main lacks is taken as it is;
//! - what the person's own request left half made is finished;
//! - any other commit exists on that branch alone, so the branch stays, and
//!   the person is told.

use octocrab::Octocrab;
use serde_json::{Value, json};

use crate::github::host;
use crate::{AlreadyOpen, Error, Files, NewChange, Revision};

const MAIN: &str = "main";

/// Where a request's commits start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// No branch: it is made from main.
    New,
    /// The branch is there, and holds nothing main lacks.
    Made,
    /// The branch holds the person's own request, made in part.
    GoOn,
}

/// Whether GitHub refused to make a branch or a pull request because it is
/// there already.
pub(crate) fn is_there_already(error: &octocrab::Error) -> bool {
    let octocrab::Error::GitHub { source, .. } = error else {
        return false;
    };
    let says = |text: &str| text.to_ascii_lowercase().contains("already exists");
    source.status_code.as_u16() == 422
        && (says(&source.message)
            || source
                .errors
                .iter()
                .flatten()
                .any(|e| e["message"].as_str().is_some_and(says)))
}

/// Makes way for `change` on its branch by the rule above. `login` is who
/// asks, when GitHub names them. `client` reads, and `once` makes each
/// change once.
pub(crate) async fn make_way(
    client: &Octocrab,
    once: &Octocrab,
    base: &str,
    owner: &str,
    change: &NewChange,
    login: Option<&str>,
) -> Result<Start, Error> {
    // A branch that moves meanwhile, as when the same is asked twice at
    // once, is looked at again.
    for _ in 0..3 {
        if let Some(start) = try_way(client, once, base, owner, change, login).await? {
            return Ok(start);
        }
    }
    Err(Error::Host(format!(
        "the branch {} changes while it is read, so nothing was opened: ask again",
        change.branch
    )))
}

/// One try of [`make_way`], or `None` when the branch moved meanwhile.
async fn try_way(
    client: &Octocrab,
    once: &Octocrab,
    base: &str,
    owner: &str,
    change: &NewChange,
    login: Option<&str>,
) -> Result<Option<Start>, Error> {
    let branch = &change.branch;
    let pulls = pulls(client, base, owner, branch).await?;
    if let Some(open) = pulls.iter().find(|p| p["state"] == "open") {
        return Err(Error::AlreadyOpen(Box::new(
            already(client, base, open, change).await,
        )));
    }
    let Some(tip) = tip(client, base, branch).await? else {
        return Ok(Some(Start::New));
    };
    if let Some(over) = pulls
        .iter()
        .find(|p| p["head"]["sha"].as_str() == Some(tip.as_str()))
    {
        // The pull request keeps its commits, and offers to restore the
        // branch.
        let repository = over["base"]["repo"]["node_id"].as_str().unwrap_or_default();
        let deleted = delete_at(once, repository, branch, &tip).await;
        return match (deleted, self::tip(client, base, branch).await?) {
            // Gone, by this call or meanwhile.
            (_, None) => Ok(Some(Start::New)),
            (_, Some(now)) if now != tip => Ok(None),
            (Err(e), Some(_)) => Err(host(e)),
            (Ok(()), Some(_)) => Err(Error::Host(format!(
                "GitHub did not delete the branch {branch}, left from a pull request that is no longer open"
            ))),
        };
    }
    let compared: Value = client
        .get(format!("{base}/compare/{MAIN}...{tip}"), None::<&()>)
        .await
        .map_err(host)?;
    if compared["ahead_by"].as_u64() == Some(0) {
        if let Some(main) = compared["base_commit"]["sha"]
            .as_str()
            .filter(|main| *main != tip)
        {
            // Forward to main, which holds all that it has.
            let _: Value = once
                .patch(
                    format!("{base}/git/refs/heads/{branch}"),
                    Some(&json!({ "sha": main, "force": false })),
                )
                .await
                .map_err(host)?;
        }
        return Ok(Some(Start::Made));
    }
    if login.is_some_and(|login| is_half_made(&compared, change, login)) {
        return Ok(Some(Start::GoOn));
    }
    Err(Error::HoldsWork {
        branch: branch.clone(),
        url: compared["html_url"].as_str().map(str::to_owned),
    })
}

/// Deletes `branch` while its last commit is `tip`, and only then: GitHub
/// refuses when a commit reached it since it was read.
async fn delete_at(
    once: &Octocrab,
    repository: &str,
    branch: &str,
    tip: &str,
) -> Result<(), octocrab::Error> {
    const DELETE: &str = "mutation($repository: ID!, $name: GitRefname!, $tip: GitObjectID!, $gone: GitObjectID!) { updateRefs(input: { repositoryId: $repository, refUpdates: [{ name: $name, beforeOid: $tip, afterOid: $gone }] }) { clientMutationId } }";
    let _: Value = once
        .graphql(&json!({
            "query": DELETE,
            "variables": {
                "repository": repository,
                "name": format!("refs/heads/{branch}"),
                "tip": tip,
                "gone": "0".repeat(40),
            },
        }))
        .await?;
    Ok(())
}

/// What a request is about, from its title: "Decide 20261120-growth-memory"
/// of an answer, whichever option it takes.
fn about(title: &str) -> &str {
    let line = title.lines().next().unwrap_or_default();
    line.split_once(": ").map_or(line, |(about, _)| about)
}

/// Whether the branch's commits are `change` itself, stopped before its pull
/// request was opened: each made in the name of `login`, with the title the
/// request gives its commits, and none on a file it does not write.
fn is_half_made(compared: &Value, change: &NewChange, login: &str) -> bool {
    let commits = compared["commits"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let files = compared["files"].as_array().map_or(&[][..], Vec::as_slice);
    !commits.is_empty()
        && compared["ahead_by"].as_u64() == Some(commits.len() as u64)
        && commits.iter().all(|c| {
            c["author"]["login"]
                .as_str()
                .is_some_and(|by| by.eq_ignore_ascii_case(login))
                && c["commit"]["message"]
                    .as_str()
                    .is_some_and(|message| about(message) == about(&change.title))
        })
        && files.iter().all(|f| {
            f["filename"]
                .as_str()
                .is_some_and(|file| change.files.contains_key(file))
        })
}

/// The pull requests from `branch`, the latest first.
async fn pulls(
    client: &Octocrab,
    base: &str,
    owner: &str,
    branch: &str,
) -> Result<Vec<Value>, Error> {
    let found: Value = client
        .get(
            format!("{base}/pulls?state=all&head={owner}:{branch}&per_page=100"),
            None::<&()>,
        )
        .await
        .map_err(host)?;
    Ok(found
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["head"]["ref"].as_str() == Some(branch))
        .cloned()
        .collect())
}

/// The branch's last commit, or `None` where there is no such branch.
async fn tip(client: &Octocrab, base: &str, branch: &str) -> Result<Option<String>, Error> {
    let found: Result<Value, _> = client
        .get(format!("{base}/git/ref/heads/{branch}"), None::<&()>)
        .await;
    match found {
        Ok(found) => Ok(found["object"]["sha"].as_str().map(str::to_owned)),
        Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
            Ok(None)
        }
        Err(e) => Err(host(e)),
    }
}

/// The open pull request from the request's branch, with what the files the
/// request writes are there.
async fn already(client: &Octocrab, base: &str, pull: &Value, change: &NewChange) -> AlreadyOpen {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let head = text(&pull["head"]["sha"]);
    let mut files = Files::new();
    for path in change.files.keys() {
        // One that cannot be read is left out: what it says is not known.
        if let Ok(found) = crate::github::read_at(client, base, path, &head).await {
            files.insert(path.clone(), found.map(|(bytes, _)| bytes));
        }
    }
    AlreadyOpen {
        number: pull["number"].as_u64().unwrap_or_default(),
        url: pull["html_url"].as_str().map(str::to_owned),
        title: text(&pull["title"]),
        author: text(&pull["user"]["login"]),
        head: Revision(head),
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change() -> NewChange {
        NewChange {
            branch: "decide/20261120-memory/alice".into(),
            title: "Decide 20261120-memory: raise".into(),
            body: String::new(),
            files: [("decisions/20261120-memory.yaml".to_owned(), None)].into(),
        }
    }

    fn compared(login: &str, message: &str, file: &str) -> Value {
        json!({
            "ahead_by": 1,
            "commits": [{ "author": { "login": login }, "commit": { "message": message } }],
            "files": [{ "filename": file }],
        })
    }

    #[test]
    fn only_the_person_s_own_request_is_gone_on_from() {
        const FILE: &str = "decisions/20261120-memory.yaml";
        let own = compared("Alice", "Decide 20261120-memory: keep-limit", FILE);
        assert!(is_half_made(&own, &change(), "alice"));
        for other in [
            compared("bob", "Decide 20261120-memory: raise", FILE),
            compared("alice", "My notes", FILE),
            compared("alice", "Decide 20261120-memory: raise", "charter/lab.yaml"),
            json!({ "ahead_by": 0, "commits": [], "files": [] }),
            // GitHub lists only some of a long branch's commits.
            json!({ "ahead_by": 300, "commits": own["commits"], "files": own["files"] }),
        ] {
            assert!(!is_half_made(&other, &change(), "alice"), "{other}");
        }
    }
}
