// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `record`: the private record repository and its first commit,
//! with what the quickstart's step 4 makes by hand: what `tenir init` writes
//! from preflight's report on the kind cluster, with the team and its share
//! in the charter. On kind the commit also holds the gate's workflow as its
//! runner needs it, the two changes of the quickstart's step 5: the job runs
//! on the runner of this record alone, and `verify` reads the kind registry
//! from Docker's host network. The commit goes through GitHub's API, so the
//! person needs no `git`.

use std::path::Path;
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tenir_cluster::Reader;
use tenir_oci::registry::CredentialSource;

use super::gh::GitHub;
use super::kind;
use super::plan;
use crate::cmd::init::{self, Init};
use crate::cmd::preflight;

/// The quickstart's share for the first team, and for a draft.
const TEAM_SHARE: &str = "{ cpu: \"1\", memory: 1Gi, atOnce: 1 }";
const DRAFT_SHARE: &str = "{ cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }";

/// What the step made, kept in the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// `owner/name`.
    pub repository: String,
    pub default_branch: String,
    /// The first commit, once it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The label of the gate's runner, which the workflow runs on.
    pub runner_label: String,
}

pub struct Inputs<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub cluster: &'a str,
    pub team: &'a str,
    pub cluster_made: &'a kind::Made,
    /// The folder beside the state where the step keeps preflight's report.
    pub keep: &'a Path,
    pub say: &'a dyn Fn(&str),
}

/// The runner's label for a cluster's record.
pub fn runner_label(cluster: &str) -> String {
    format!("tenir-{cluster}")
}

/// The charter's `people` and `allocations` as the quickstart's step 4
/// has them written: the person as ops and as the team, and the shares.
pub fn charter_for(charter: &str, login: &str, team: &str) -> anyhow::Result<String> {
    let people = block(charter, "people:\n", "mayRun:\n")?;
    let allocations = block(
        charter,
        "allocations:\n",
        "# What each team's workloads may reach",
    )?;
    Ok(charter
        .replacen(
            &people,
            &format!("people:\n  ops: [{login}]\n  teams:\n    {team}: [{login}]\n"),
            1,
        )
        .replacen(
            &allocations,
            &format!("allocations:\n  {team}: {TEAM_SHARE}\n  draft: {DRAFT_SHARE}\n"),
            1,
        ))
}

/// The gate's workflow as the quickstart's step 5 changes it for kind.
pub fn workflow_for_kind(workflow: &str, label: &str) -> anyhow::Result<String> {
    const RUNS_ON: &str = "    runs-on: ubuntu-latest\n";
    const VERIFY: &str =
        "docker run --rm \"${record[@]}\" \\\n                -v \"${HOME}/.docker/config.json";
    if !workflow.contains(RUNS_ON) || !workflow.contains(VERIFY) {
        anyhow::bail!("the gate's workflow no longer has the lines that kind changes");
    }
    Ok(workflow.replacen(RUNS_ON, &format!("    runs-on: [self-hosted, {label}]\n"), 1).replacen(
        VERIFY,
        "docker run --rm --network host \"${record[@]}\" \\\n                -v \"${HOME}/.docker/config.json",
        1,
    ))
}

/// From `start` to just before `end`.
fn block(text: &str, start: &str, end: &str) -> anyhow::Result<String> {
    let from = text
        .find(start)
        .ok_or_else(|| anyhow::anyhow!("the charter has no {start:?}"))?;
    let to = text[from..]
        .find(end)
        .map(|i| from + i)
        .ok_or_else(|| anyhow::anyhow!("the charter has no {end:?} after {start:?}"))?;
    Ok(text[from..to].to_owned())
}

/// The record's files: `tenir init`'s from preflight's report, as the
/// quickstart's steps 4 and 5 change them for kind.
pub fn files(
    cluster: &str,
    login: &str,
    team: &str,
    owner: &str,
    report: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    let args = Init {
        repo: ".".into(),
        cluster: cluster.to_owned(),
        ops: vec![login.to_owned()],
        bot: format!("{}[bot]", plan::app_names(owner).tenir),
        from_preflight: None,
    };
    let mut files =
        init::files_with_report(&args, Some((report, "the cluster's preflight report")))?;
    for (path, content) in &mut files {
        if path.starts_with("charter/") {
            *content = charter_for(content, login, team)?;
        } else if path == ".github/workflows/tenir-verify.yml" {
            *content = workflow_for_kind(content, &runner_label(cluster))?;
        }
    }
    Ok(files)
}

/// The repository, made or found, with its first commit. `slot` holds what
/// is made from the moment the repository is there.
pub async fn make(
    github: &GitHub,
    inputs: &Inputs<'_>,
    slot: &mut Option<Made>,
) -> anyhow::Result<String> {
    let full = format!("{}/{}", inputs.owner, inputs.repository);
    let say = inputs.say;
    let user = github.expect(Method::GET, "/user", None, &[200]).await?;
    let login = user["login"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("GitHub names no login for gh's token"))?
        .to_owned();

    // The repository: there from a run before, or made now.
    let charter_path = format!("charter/{}.yaml", inputs.cluster);
    let answer = github.get(&format!("/repos/{full}")).await?;
    let repository = match answer.status {
        200 if slot.as_ref().is_some_and(|m| m.repository == full) => answer.body,
        // A record of this cluster that a state which was lost made.
        200 if github
            .get(&format!("/repos/{full}/contents/{charter_path}"))
            .await?
            .status
            == 200 =>
        {
            answer.body
        }
        200 => anyhow::bail!(
            "{full} is there already, and this onboarding did not make it: choose another name with --repository"
        ),
        404 => {
            let owner = github.get(&format!("/users/{}", inputs.owner)).await?;
            let path = if owner.body["type"].as_str() == Some("Organization") {
                format!("/orgs/{}/repos", inputs.owner)
            } else {
                "/user/repos".to_owned()
            };
            say(&format!("Creating the private repository {full}."));
            github
                .expect(
                    Method::POST,
                    &path,
                    Some(&json!({
                        "name": inputs.repository,
                        "private": true,
                        "auto_init": true,
                        "description": format!("The record of the cluster {}, kept by Tenir", inputs.cluster),
                    })),
                    &[201],
                )
                .await?
        }
        status => anyhow::bail!(
            "GET /repos/{full}: GitHub answered {status}: {}",
            answer.message()
        ),
    };
    if repository["private"].as_bool() != Some(true) {
        anyhow::bail!("{full} is not private, and the record must be");
    }
    let branch = repository["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_owned();
    *slot = Some(Made {
        repository: full.clone(),
        default_branch: branch.clone(),
        commit: slot.as_ref().and_then(|m| m.commit.clone()),
        runner_label: runner_label(inputs.cluster),
    });

    // The branch's head: the commit GitHub made the repository with.
    let mut head = None;
    for _ in 0..20 {
        let answer = github
            .get(&format!("/repos/{full}/git/ref/heads/{branch}"))
            .await?;
        if answer.status == 200 {
            head = answer.body["object"]["sha"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let head = head.ok_or_else(|| anyhow::anyhow!("{full} has no branch {branch} yet"))?;

    // Already committed: its charter is there.
    let charter = github
        .get(&format!(
            "/repos/{full}/contents/{charter_path}?ref={branch}"
        ))
        .await?;
    if charter.status == 200 {
        if let Some(made) = slot.as_mut() {
            made.commit = Some(head.clone());
        }
        return Ok(format!(
            "{full} holds the charter of {} already",
            inputs.cluster
        ));
    }

    // Preflight's report on the cluster, kept beside the state.
    let reader = Reader::from_default_kubeconfig(Some(&inputs.cluster_made.context))
        .await
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", inputs.cluster_made.context))?;
    let observed = preflight::collect(
        &reader,
        Some(&inputs.cluster_made.registry_path),
        CredentialSource::None,
        false,
    )
    .await?;
    let report = preflight::report_json(observed)?;
    // The keys' folder: the apps' keys go there next.
    super::state::private_dir(inputs.keep)?;
    std::fs::write(inputs.keep.join("preflight.json"), &report)?;

    let files = files(inputs.cluster, &login, inputs.team, inputs.owner, &report)?;
    say(&format!(
        "Committing {} files to {full}: {}.",
        files.len(),
        files
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let mut tree = Vec::new();
    for (path, content) in &files {
        let blob = github
            .expect(
                Method::POST,
                &format!("/repos/{full}/git/blobs"),
                Some(&json!({ "content": content, "encoding": "utf-8" })),
                &[201],
            )
            .await?;
        tree.push(json!({ "path": path, "mode": "100644", "type": "blob", "sha": blob["sha"] }));
    }
    let tree = github
        .expect(
            Method::POST,
            &format!("/repos/{full}/git/trees"),
            Some(&json!({ "tree": tree })),
            &[201],
        )
        .await?;
    let commit = github
        .expect(
            Method::POST,
            &format!("/repos/{full}/git/commits"),
            Some(&json!({
                "message": format!("The charter of {}", inputs.cluster),
                "tree": tree["sha"],
                "parents": [head],
            })),
            &[201],
        )
        .await?;
    let sha = commit["sha"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("GitHub gave the commit no sha"))?
        .to_owned();
    github
        .expect(
            Method::PATCH,
            &format!("/repos/{full}/git/refs/heads/{branch}"),
            Some(&json!({ "sha": sha, "force": false })),
            &[200],
        )
        .await?;
    if let Some(made) = slot.as_mut() {
        made.commit = Some(sha.clone());
    }
    Ok(format!(
        "{full}, first commit {}",
        &sha[..sha.len().min(12)]
    ))
}

/// Whether the record may have a ruleset: its plan allows one on a private
/// repository. `Ok(false)` with GitHub's 403 "Upgrade to GitHub Pro".
pub async fn rulesets_allowed(github: &GitHub, made: &Made) -> anyhow::Result<bool> {
    let answer = github
        .get(&format!(
            "/repos/{}/rules/branches/{}",
            made.repository, made.default_branch
        ))
        .await?;
    match answer.status {
        200 => Ok(true),
        403 if answer.message().contains("Upgrade to GitHub Pro") => Ok(false),
        status => anyhow::bail!(
            "GET /repos/{}/rules/branches/{}: GitHub answered {status}: {}",
            made.repository,
            made.default_branch,
            answer.message()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = include_str!("../../../assets/init/charter.yaml");
    const WORKFLOW: &str = include_str!("../../../assets/init/tenir-verify.yml");

    #[test]
    fn the_charter_reads_as_the_quickstart_has_it_written() {
        let charter = charter_for(TEMPLATE, "alice", "growth").expect("charter");
        assert!(
            charter.contains("people:\n  ops: [alice]\n  teams:\n    growth: [alice]\nmayRun:\n"),
            "{charter}"
        );
        assert!(
            charter.contains(
                "allocations:\n  growth: { cpu: \"1\", memory: 1Gi, atOnce: 1 }\n  draft: { cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }\n# What each team's workloads may reach"
            ),
            "{charter}"
        );
        assert!(!charter.contains("teams: {}"));
    }

    #[test]
    fn the_workflow_runs_on_the_record_s_runner_and_verify_on_the_host_network() {
        let workflow = workflow_for_kind(WORKFLOW, "tenir-lab").expect("workflow");
        assert!(workflow.contains("    runs-on: [self-hosted, tenir-lab]\n"));
        assert!(!workflow.contains("ubuntu-latest"));
        assert_eq!(
            workflow.matches("--network host").count(),
            1,
            "on verify's docker run alone"
        );
        let verify = workflow.find("--network host").expect("there");
        assert!(
            workflow[verify..]
                .trim_start()
                .contains("verify --repo /record")
        );
        assert!(workflow_for_kind("jobs: {}", "x").is_err());
    }
}
