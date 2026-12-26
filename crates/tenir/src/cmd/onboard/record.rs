// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `record`: the private record repository and its first commit,
//! with what the quickstart's step 4 makes by hand: what `tenir init` writes
//! from preflight's report on the person's cluster, read through their
//! context, with the team and its share in the charter. The gate's workflow
//! is `tenir init`'s as it is: it runs on GitHub's own runners. The commit
//! goes through GitHub's API, so the person needs no `git`.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use base64::Engine as _;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tenir_cluster::Reader;
use tenir_packs::Needs;
use tenir_packs::sizing::{self, PoolSize};
use tenir_record::charter::{
    Allocation, Charter, DatabaseVolume, ImageCredentialProvider, WorkloadType,
};

use super::gh::GitHub;
use super::plan;
use crate::cmd::for_models::{self, Models};
use crate::cmd::init::{self, Init};
use crate::cmd::preflight;
use tenir_record::charter::SnapshotSettings;

/// The quickstart's share for the first team, and for a draft.
const TEAM_SHARE: &str = "{ cpu: \"1\", memory: 1Gi, atOnce: 1 }";
const DRAFT_SHARE: &str = "{ cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }";

/// The worker pool that the charter's shares make room for, which
/// preflight counts in the room the platform needs.
pub fn worker_pool() -> PoolSize {
    let share = |text: &str| -> Allocation {
        serde_saphyr::from_str(text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
    };
    sizing::charter_pool([&share(TEAM_SHARE)], Some(&share(DRAFT_SHARE)))
}

/// What the workloads that the charter allows, tasks alone, need.
pub fn needs() -> Needs {
    Needs::of([WorkloadType::Task])
}

/// Why a repository that holds anything else is refused.
pub const NO_OTHER_FILES: &str =
    "onboarding writes a new record, never into a repository that holds other files";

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
}

pub struct Inputs<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub cluster: &'a str,
    pub team: &'a str,
    /// The context of the person's kubeconfig, and the kubeconfig when it
    /// is not the one `kubectl` uses.
    pub context: &'a str,
    pub kubeconfig: Option<&'a Path>,
    /// The registry Tenir pushes wrapped images to, and the mirror and
    /// Secrets that go with it, which the charter names.
    /// `None` on a cluster for models where none is named.
    pub registry: Option<&'a preflight::RegistryAsk>,
    /// Agent Substrate's storage settings for snapshots, which preflight
    /// judges and the charter passes on.
    pub snapshot: Option<&'a SnapshotSettings>,
    /// The nodes' image credential provider, which the charter names.
    pub image_credential_provider: Option<&'a ImageCredentialProvider>,
    /// The volume of Agent Substrate's database, which preflight judges
    /// and the charter names.
    pub database_volume: Option<&'a DatabaseVolume>,
    /// What the charter says of a cluster for models; `None` for tasks.
    pub models: Option<&'a Models>,
    /// The folder beside the state where the step keeps preflight's report.
    pub keep: &'a Path,
    /// Keeps in the state, at once, the repository the step just made, so
    /// that a run stopped before the first commit resumes.
    pub made: &'a (dyn Fn(&Made) -> anyhow::Result<()> + Sync),
    pub say: &'a dyn Fn(&str),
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

/// What the charter names besides its people: the settings for snapshots,
/// the nodes' image credential provider and Agent Substrate's database volume.
#[derive(Debug, Clone, Copy, Default)]
pub struct Named<'a> {
    pub snapshot: Option<&'a SnapshotSettings>,
    pub provider: Option<&'a ImageCredentialProvider>,
    pub volume: Option<&'a DatabaseVolume>,
    /// The cluster's GPUs and the models' files, on a cluster for models.
    pub models: Option<&'a Models>,
}

/// The record's files: `tenir init`'s from preflight's report, with the
/// charter as the quickstart's step 4 changes it, the settings for
/// snapshots in its `snapshotStorage`, the nodes' image credential provider in its
/// `imageCredentialProvider`, and the database volume in its
/// `databaseVolume`.
pub fn files(
    cluster: &str,
    login: &str,
    team: &str,
    owner: &str,
    report: &str,
    named: Named<'_>,
) -> anyhow::Result<Vec<(String, String)>> {
    let Named {
        snapshot,
        provider,
        volume,
        models,
    } = named;
    let args = Init {
        dir: ".".into(),
        cluster: cluster.to_owned(),
        ops: vec![login.to_owned()],
        bot: format!("{}[bot]", plan::app_names(owner).tenir),
        from_preflight: None,
    };
    let mut files =
        init::files_with_report(&args, Some((report, "the cluster's preflight report")))?;
    for (path, content) in &mut files {
        if path.starts_with("charter/") {
            let charter = charter_for(content, login, team)?;
            if let Some(models) = models {
                *content = for_models::charter(&charter, Some(models), Some(team))?;
                continue;
            }
            let charter = init::charter_with_storage(&charter, snapshot)?;
            let charter = init::charter_with_provider(&charter, provider)?;
            *content = init::charter_with_database_volume(&charter, volume)?;
        }
    }
    Ok(files)
}

/// What a new record says of itself on GitHub, and in GitHub's README.
fn description(cluster: &str) -> String {
    format!("The record of the cluster {cluster}, kept by Tenir")
}

/// Whether `branch` of `full` is as GitHub made the record for Tenir: one
/// commit, which holds GitHub's README alone, with nothing in it but the
/// repository's name and Tenir's description. Tenir's own files come in one
/// commit, so before it there is nothing else of Tenir's.
pub async fn holds_only_the_initial_commit(
    github: &GitHub<'_>,
    full: &str,
    branch: &str,
    cluster: &str,
) -> anyhow::Result<bool> {
    let get = |path: String| async move { github.expect(Method::GET, &path, None, &[200]).await };
    let commits = get(format!("/repos/{full}/commits?sha={branch}&per_page=2")).await?;
    let [commit] = commits.as_array().map(Vec::as_slice).unwrap_or_default() else {
        return Ok(false);
    };
    let sha = commit["sha"].as_str().context("the commit has no sha")?;
    let tree = get(format!("/repos/{full}/git/trees/{sha}")).await?;
    let [entry] = tree["tree"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        return Ok(false);
    };
    if entry["path"] != "README.md" || entry["type"] != "blob" {
        return Ok(false);
    }
    let readme = get(format!("/repos/{full}/contents/README.md?ref={sha}")).await?;
    let content: String = readme["content"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    let readme = base64::engine::general_purpose::STANDARD
        .decode(content)
        .with_context(|| format!("reading {full}'s README.md"))?;
    let title = format!("# {}", full.rsplit('/').next().unwrap_or(full));
    Ok(String::from_utf8_lossy(&readme)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .eq([title, description(cluster)]))
}

/// Why a charter that GitHub holds is not the one of this run, with what to do:
/// it allows no workload of the kind that the cluster is set up for. One that
/// this release cannot read is left to the gate.
fn of_the_other_purpose(file: &serde_json::Value, models: bool) -> Option<&'static str> {
    let content: String = file["content"].as_str()?.split_whitespace().collect();
    let text = base64::engine::general_purpose::STANDARD
        .decode(content)
        .ok()?;
    let text = String::from_utf8(text).ok()?;
    let charter = tenir_record::parse::from_yaml::<Charter>(&text).ok()?;
    let is_model = |kind: WorkloadType| kind == WorkloadType::Model;
    let fits = charter.may_run.iter().any(|m| is_model(m.kind) == models);
    if fits || charter.may_run.is_empty() {
        None
    } else if models {
        Some("for tasks: run again with --for tasks, or choose another name with --record")
    } else {
        Some("for models: run again with --for models, or choose another name with --record")
    }
}

/// The repository, made or found, with its first commit. `slot` holds what
/// is made from the moment the repository is there.
pub async fn make(
    github: &GitHub<'_>,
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
    let there = answer.status == 200;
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
            "{full} is there already, and this onboarding did not make it: choose another name with --record"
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
                        "description": description(inputs.cluster),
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
    let made = Made {
        repository: full.clone(),
        default_branch: branch.clone(),
        commit: slot.as_ref().and_then(|m| m.commit.clone()),
    };
    *slot = Some(made.clone());
    if !there {
        (inputs.made)(&made)?;
    }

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
        if let Some(why) = of_the_other_purpose(&charter.body, inputs.models.is_some()) {
            anyhow::bail!("{full} holds a charter of {} {why}", inputs.cluster);
        }
        if let Some(made) = slot.as_mut() {
            made.commit = Some(head.clone());
        }
        return Ok(format!(
            "{full} holds the charter of {} already",
            inputs.cluster
        ));
    }

    // The first commit replaces what is there, so never a person's files.
    // One pushed after `head` was read makes the commit below no
    // fast-forward, which GitHub refuses.
    if there && !holds_only_the_initial_commit(github, &full, &branch, inputs.cluster).await? {
        anyhow::bail!(
            "{full} is there and holds no charter of {}: choose another name with --record: {NO_OTHER_FILES}",
            inputs.cluster
        );
    }

    // Preflight's report on the cluster, kept beside the state.
    let reader = match inputs.kubeconfig {
        Some(path) => Reader::from_kubeconfig(path, Some(inputs.context)).await,
        None => Reader::from_default_kubeconfig(Some(inputs.context)).await,
    }
    .map_err(|e| anyhow::anyhow!("reading {}: {e}", inputs.context))?;
    let storage = inputs
        .snapshot
        .cloned()
        .map(tenir_record::charter::SnapshotStorage::Settings);
    let report = match inputs.models {
        Some(models) => {
            let observed = preflight::collect_for_models(&reader, inputs.registry).await?;
            let charter = models.judged_by(inputs.cluster, inputs.team)?;
            let needs = preflight::needs_of_models(&charter);
            let pool = preflight::pool_of(&charter, &needs);
            preflight::report_json(
                observed,
                preflight::judging_models(&charter, &needs, &pool, Default::default()),
            )?
        }
        None => {
            let observed = preflight::collect(&reader, inputs.registry, storage.as_ref()).await?;
            preflight::report_json(
                observed,
                preflight::Judging {
                    volume: inputs.database_volume,
                    pool: Some(&worker_pool()),
                    needs: Some(&needs()),
                    ..preflight::Judging::default()
                },
            )?
        }
    };
    // The keys' folder: the apps' keys go there next.
    super::state::private_dir(inputs.keep)?;
    std::fs::write(inputs.keep.join("preflight.json"), &report)?;

    let mut files = files(
        inputs.cluster,
        &login,
        inputs.team,
        inputs.owner,
        &report,
        Named {
            snapshot: inputs.snapshot,
            provider: inputs.image_credential_provider,
            volume: inputs.database_volume,
            models: inputs.models,
        },
    )?;
    // Where the owner's plan has no environments, the gate's workflow
    // names none: its key is a secret of the repository.
    let made = slot.clone().context("the repository is made")?;
    if !rulesets_allowed(github, &made).await? {
        for (path, content) in &mut files {
            if path == WORKFLOW_PATH {
                *content = without_environment(content);
            }
        }
    }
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

/// The gate's workflow, as `tenir init` writes it.
const WORKFLOW_PATH: &str = ".github/workflows/tenir-verify.yml";

/// The gate's workflow without its job's environment and the comment on
/// it, for a record whose owner's plan has no environments. GitHub makes an
/// environment, with no secret and no rule, for a job that names one that
/// is missing, where the plan lets none be configured.
pub fn without_environment(workflow: &str) -> String {
    let lines: Vec<&str> = workflow.lines().collect();
    let Some(at) = lines
        .iter()
        .position(|l| l.trim() == "environment: tenir-verify")
    else {
        return workflow.to_owned();
    };
    let mut from = at;
    while from > 0 && lines[from - 1].trim_start().starts_with('#') {
        from -= 1;
    }
    let mut out: Vec<&str> = lines[..from].to_vec();
    out.extend_from_slice(&lines[at + 1..]);
    let mut text = out.join("\n");
    if workflow.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Whether the record may have a ruleset: its plan allows one on a private
/// repository. `Ok(false)` with GitHub's 403 "Upgrade to GitHub Pro".
pub async fn rulesets_allowed(github: &GitHub<'_>, made: &Made) -> anyhow::Result<bool> {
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

    /// One worker for AX's canary, one for the team's run and one for the
    /// draft's, each a run as Tenir drafts it, with room for its sandbox.
    #[test]
    fn the_charter_s_shares_make_room_for_three_workers() {
        let pool = worker_pool();
        assert_eq!(
            (pool.replicas, pool.cpu.as_str(), pool.memory.as_str()),
            (3, "750m", "1Gi")
        );
    }

    #[test]
    fn preflight_judges_what_the_charter_s_one_type_needs() {
        assert!(TEMPLATE.contains("mayRun:\n  - { type: task, sandbox: gvisor }\nallocations:"));
        assert_eq!(needs(), Needs::of([WorkloadType::Task]));
    }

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
    fn the_charter_passes_the_settings_on_and_names_the_secret() {
        let observed = serde_json::from_str(include_str!(
            "../../../tests/fixtures/preflight/ax-e2e.json"
        ))
        .expect("recorded observations");
        let report =
            preflight::report_json(observed, preflight::Judging::default()).expect("report");
        let report = report.as_str();
        let storage = SnapshotSettings {
            settings: [
                ("storage.snapshotLocation", "s3://acme-snapshots/"),
                ("storage.bucketName", "acme-snapshots"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into(),
            plugin: [("ATE_STORAGE_BACKEND", "s3")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
            secret: Some(tenir_record::Name::new("acme-snapshot-keys").expect("a name")),
        };
        let charter = |snapshot: Option<&SnapshotSettings>| {
            files(
                "lab",
                "alice",
                "growth",
                "alice",
                report,
                Named {
                    snapshot,
                    ..Named::default()
                },
            )
            .expect("files")
            .into_iter()
            .find(|(path, _)| path.starts_with("charter/"))
            .expect("the charter")
            .1
        };
        let named = charter(Some(&storage));
        assert!(
            named.contains(
                "\nsnapshotStorage:\n  settings:\n    storage.bucketName: \"acme-snapshots\"\n    storage.snapshotLocation: \"s3://acme-snapshots/\"\n  plugin:\n    \"ATE_STORAGE_BACKEND\": \"s3\"\n  secret: acme-snapshot-keys\n"
            ),
            "{named}"
        );
        let parsed: tenir_record::charter::Charter =
            tenir_record::parse::from_yaml(&named).expect("a valid charter");
        assert_eq!(
            parsed.snapshot_storage,
            Some(tenir_record::charter::SnapshotStorage::Settings(
                storage.clone()
            ))
        );
        assert!(!charter(None).contains("\nsnapshotStorage:"));
    }

    #[test]
    fn the_charter_names_the_nodes_image_credential_provider() {
        let observed = serde_json::from_str(include_str!(
            "../../../tests/fixtures/preflight/ax-e2e.json"
        ))
        .expect("recorded observations");
        let report =
            preflight::report_json(observed, preflight::Judging::default()).expect("report");
        let provider =
            init::image_credential_provider(Some("/etc/kubelet/providers.yaml"), Some("/opt/bin"))
                .expect("two paths");
        let charter = |provider: Option<&ImageCredentialProvider>| {
            files(
                "lab",
                "alice",
                "growth",
                "alice",
                &report,
                Named {
                    provider,
                    ..Named::default()
                },
            )
            .expect("files")
            .into_iter()
            .find(|(path, _)| path.starts_with("charter/"))
            .expect("the charter")
            .1
        };
        let named = charter(provider.as_ref());
        assert!(
            named.contains(
                "\nimageCredentialProvider: { config: \"/etc/kubelet/providers.yaml\", binDir: \"/opt/bin\" }\n"
            ),
            "{named}"
        );
        assert!(!charter(None).contains("\nimageCredentialProvider:"));
    }

    #[test]
    fn the_charter_names_the_database_volume() {
        let observed = serde_json::from_str(include_str!(
            "../../../tests/fixtures/preflight/ax-e2e.json"
        ))
        .expect("recorded observations");
        let report =
            preflight::report_json(observed, preflight::Judging::default()).expect("report");
        let charter = |volume: Option<&DatabaseVolume>| {
            files(
                "lab",
                "alice",
                "growth",
                "alice",
                &report,
                Named {
                    volume,
                    ..Named::default()
                },
            )
            .expect("files")
            .into_iter()
            .find(|(path, _)| path.starts_with("charter/"))
            .expect("the charter")
            .1
        };
        let volume =
            init::database_volume(Some("100Gi"), Some("standard-rwo")).expect("a size and a class");
        let named = charter(volume.as_ref());
        assert!(
            named.contains(
                "\ndatabaseVolume: { size: \"100Gi\", storageClass: \"standard-rwo\" }\n"
            ),
            "{named}"
        );
        let charter_of: tenir_record::Charter = serde_saphyr::from_str(&named).expect("a charter");
        assert_eq!(charter_of.database_volume, volume);
        assert!(!charter(None).contains("\ndatabaseVolume:"));
    }

    #[test]
    fn without_environments_the_workflow_names_none_and_is_otherwise_the_same() {
        let without = without_environment(WORKFLOW);
        assert!(WORKFLOW.contains("    environment: tenir-verify\n"));
        assert!(!without.contains("environment: tenir-verify"), "{without}");
        assert!(!without.contains("The environment that holds the gate's key"));
        assert_eq!(WORKFLOW.lines().count() - 3, without.lines().count());
        assert!(
            without.contains("    timeout-minutes: 15\n    env:\n"),
            "{without}"
        );
        assert_eq!(without_environment(&without), without);
    }

    #[test]
    fn the_workflow_tenir_init_writes_runs_on_github_s_own_runners() {
        assert!(WORKFLOW.contains("    runs-on: ubuntu-latest\n"));
        assert!(!WORKFLOW.contains("self-hosted"));
    }
}
