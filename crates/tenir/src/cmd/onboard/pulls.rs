// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The record repository as the person sees it with their own sign-in, for
//! the steps from the sample task to "kept": the open pull requests, the
//! gate's verdict on each, the files each changes and its approvals, an
//! approval in the person's name, and the parts of the record on `main`
//! that say how far the first build, the placement and the proof are.

use std::collections::BTreeMap;

use anyhow::Context as _;
use base64::Engine as _;
use reqwest::Method;
use serde_json::{Value, json};
use tenir_record::Snapshot;
use tenir_record::platform::Platform;

use super::gh::GitHub;

/// The gate's check.
pub const CHECK: &str = "tenir/verify";

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    /// The login that opened it.
    pub author: String,
    pub branch: String,
    pub head: String,
    pub url: String,
    pub body: String,
}

/// The gate's verdict on a head: the latest run of its check that the app
/// tenir-verify posted, the one the gate's ruleset requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No run yet, or one under way.
    Pending,
    Passed,
    /// Failed only because changes wait for approvals, ops' among them:
    /// what waits, in the gate's words.
    WaitsForOps {
        waiting: Vec<String>,
    },
    /// Failed for another reason, or waiting on others than ops: the
    /// gate's report.
    Failed {
        report: String,
    },
}

impl Verdict {
    /// From one run of the check, as `tenir-githost` reads it: the summary
    /// is one block of `tenir verify`'s report.
    fn of(run: &Value) -> Self {
        match (run["status"].as_str(), run["conclusion"].as_str()) {
            (Some("completed"), Some("success")) => Self::Passed,
            (Some("completed"), _) => {
                let report = report(run);
                let refused = report
                    .lines()
                    .any(|l| l.trim_start().starts_with("refused ") || l.trim() == "errors:");
                let waiting = waiting(&report);
                if !refused && !waiting.is_empty() && report.contains("approval from ops") {
                    Self::WaitsForOps { waiting }
                } else {
                    Self::Failed { report }
                }
            }
            _ => Self::Pending,
        }
    }
}

/// The report of a run of the check: its summary without the code fence
/// the gate's workflow puts around it, or else its title.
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

/// The changes the report says wait, each as the gate names it.
pub fn waiting(report: &str) -> Vec<String> {
    report
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("waiting "))
        .map(|l| l.trim().trim_end_matches(':').to_owned())
        .collect()
}

/// The record repository on GitHub, read and approved on with the person's
/// own sign-in.
pub struct Record<'a> {
    pub github: GitHub<'a>,
    /// `owner/name`.
    pub repository: String,
    /// The person.
    pub login: String,
    /// The app tenir-verify, whose check alone is the gate's.
    pub verify_app: u64,
    pub cluster: String,
}

impl Record<'_> {
    /// The open pull requests, oldest first.
    pub async fn open(&self) -> anyhow::Result<Vec<Pull>> {
        let mut pulls = Vec::new();
        for page in 1..=10 {
            let found = self
                .github
                .expect(
                    Method::GET,
                    &format!(
                        "/repos/{}/pulls?state=open&sort=created&direction=asc&per_page=100&page={page}",
                        self.repository
                    ),
                    None,
                    &[200],
                )
                .await?;
            let found = found.as_array().cloned().unwrap_or_default();
            let full = found.len() == 100;
            pulls.extend(found.iter().map(pull));
            if !full {
                break;
            }
        }
        Ok(pulls)
    }

    /// The gate's verdict on `head`.
    pub async fn verdict(&self, head: &str) -> anyhow::Result<Verdict> {
        let found = self
            .github
            .expect(
                Method::GET,
                &format!(
                    "/repos/{}/commits/{head}/check-runs?check_name={CHECK}&app_id={}&per_page=100",
                    self.repository, self.verify_app
                ),
                None,
                &[200],
            )
            .await?;
        // GitHub lists the latest run first; each run's app is checked
        // again here.
        Ok(found["check_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|run| run["app"]["id"].as_u64() == Some(self.verify_app) && run["name"] == CHECK)
            .map_or(Verdict::Pending, Verdict::of))
    }

    /// The files a pull request changes, by path.
    pub async fn files(&self, number: u64) -> anyhow::Result<Vec<String>> {
        let mut files = Vec::new();
        // GitHub lists 3000 files at most.
        for page in 1..=30 {
            let found = self
                .github
                .expect(
                    Method::GET,
                    &format!(
                        "/repos/{}/pulls/{number}/files?per_page=100&page={page}",
                        self.repository
                    ),
                    None,
                    &[200],
                )
                .await?;
            let found = found.as_array().cloned().unwrap_or_default();
            let full = found.len() == 100;
            files.extend(
                found
                    .iter()
                    .filter_map(|f| f["filename"].as_str().map(str::to_owned)),
            );
            if !full {
                break;
            }
        }
        Ok(files)
    }

    /// The files outside `platform/<cluster>/` and `changelog/<cluster>/`,
    /// the only ones a change of the platform may hold.
    pub fn outside<'a>(&self, files: &'a [String]) -> Vec<&'a str> {
        let platform = format!("platform/{}/", self.cluster);
        let changelog = format!("changelog/{}/", self.cluster);
        files
            .iter()
            .map(String::as_str)
            .filter(|f| !f.starts_with(&platform) && !f.starts_with(&changelog))
            .collect()
    }

    /// Whether the person has approved `head` already.
    pub async fn approved(&self, number: u64, head: &str) -> anyhow::Result<bool> {
        let found = self
            .github
            .expect(
                Method::GET,
                &format!(
                    "/repos/{}/pulls/{number}/reviews?per_page=100",
                    self.repository
                ),
                None,
                &[200],
            )
            .await?;
        Ok(found.as_array().into_iter().flatten().any(|r| {
            r["user"]["login"]
                .as_str()
                .is_some_and(|l| l.eq_ignore_ascii_case(&self.login))
                && r["commit_id"] == head
                && r["state"] == "APPROVED"
        }))
    }

    /// Approves `head` in the person's name. Naming the head keeps the
    /// approval to what was read: on a head that has moved since, GitHub
    /// keeps it on the older commit, where the gate does not count it.
    pub async fn approve(&self, number: u64, head: &str, body: &str) -> anyhow::Result<()> {
        self.github
            .expect(
                Method::POST,
                &format!("/repos/{}/pulls/{number}/reviews", self.repository),
                Some(&json!({ "event": "APPROVE", "commit_id": head, "body": body })),
                &[200],
            )
            .await
            .map(|_| ())
            .with_context(|| format!("approving pull request #{number}"))
    }

    /// The parts of the record on `main`, read at one commit, that the
    /// steps to "kept" judge by: the cluster's charter and platform, the
    /// decisions, the workload `team/name`, and the changelog's entries of
    /// the first build and of the workload's proofs. With `since`, an entry
    /// opened before then is left out: it is of an earlier cluster of the
    /// same name.
    pub async fn snapshot(
        &self,
        team: &str,
        name: &str,
        since: Option<jiff::Timestamp>,
    ) -> anyhow::Result<Snapshot> {
        let cluster = &self.cluster;
        let mut snapshot = self
            .read(|path| {
                path == format!("charter/{cluster}.yaml")
                    || path == format!("platform/{cluster}/platform.yaml")
                    || path.starts_with("decisions/")
                    || path.starts_with(&format!("workloads/{team}/{name}/"))
                    || path.starts_with(&format!("changelog/{cluster}/build-{cluster}-"))
                    || path.starts_with(&format!("changelog/{cluster}/prove-{team}-{name}-"))
            })
            .await?;
        if let Some(since) = since {
            snapshot
                .changelog
                .retain(|_, entry| entry.opened_at.as_jiff() >= since);
        }
        Ok(snapshot)
    }

    /// The cluster's platform on `main`: what is built, what a change under
    /// way moves, and which agents serve. `None` before anything is built.
    pub async fn platform(&self) -> anyhow::Result<Option<Platform>> {
        let file = format!("platform/{}/platform.yaml", self.cluster);
        let snapshot = self.read(|path| path == file).await?;
        Ok(snapshot.platforms.into_values().next())
    }

    /// The files of the record on `main` whose path is `wanted`, read at one
    /// commit.
    async fn read(&self, wanted: impl Fn(&str) -> bool) -> anyhow::Result<Snapshot> {
        let tree = self
            .github
            .expect(
                Method::GET,
                &format!("/repos/{}/git/trees/main?recursive=1", self.repository),
                None,
                &[200],
            )
            .await?;
        let mut files = BTreeMap::new();
        for entry in tree["tree"].as_array().into_iter().flatten() {
            let (Some(path), Some(sha)) = (entry["path"].as_str(), entry["sha"].as_str()) else {
                continue;
            };
            if entry["type"] != "blob" || !wanted(path) {
                continue;
            }
            let blob = self
                .github
                .expect(
                    Method::GET,
                    &format!("/repos/{}/git/blobs/{sha}", self.repository),
                    None,
                    &[200],
                )
                .await?;
            let content: String = blob["content"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(content)
                .with_context(|| format!("reading {path} on main"))?;
            files.insert(path.to_owned(), bytes);
        }
        let (snapshot, errors) = Snapshot::from_files(files);
        if !errors.is_empty() {
            let errors: Vec<String> = errors.iter().take(5).map(ToString::to_string).collect();
            anyhow::bail!(
                "the record on main does not read, and the keeper stops until it is fixed: {}",
                errors.join("; ")
            );
        }
        Ok(snapshot)
    }
}

fn pull(found: &Value) -> Pull {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Pull {
        number: found["number"].as_u64().unwrap_or_default(),
        title: text(&found["title"]),
        author: text(&found["user"]["login"]),
        branch: text(&found["head"]["ref"]),
        head: text(&found["head"]["sha"]),
        url: text(&found["html_url"]),
        body: text(&found["body"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(conclusion: &str, report: &str) -> Value {
        json!({
            "status": "completed",
            "conclusion": conclusion,
            "output": { "title": "Not every change is allowed yet", "summary": format!("```\n{report}\n```") },
        })
    }

    /// The report of a build that waits for ops, as `tenir verify` words it.
    const NEEDS_OPS: &str = "tenir verify: failed: 2 of 4 changes are not allowed yet\n\
        author: tenir[bot]; approvals: none\n\
        \n\
        changes:\n  \
          allowed  changelog lab/build-lab-0-6-2 added: Tenir writes the changelog\n  \
          waiting  component lab/ax installed at 28c414720e32 [platform-install, undo revert]:\n             \
                     approval from ops (avery): authority.platform-install is ask\n  \
          waiting  component lab/ax at step server of its install [platform-install, undo revert]:\n             \
                     approval from ops (avery): authority.platform-install is ask\n  \
          allowed  generated platform/lab/system/ax/server.yaml added: it is what its sources render to, which the gate checked\n";

    #[test]
    fn a_failure_for_want_of_ops_names_what_waits() {
        assert_eq!(
            Verdict::of(&run("failure", NEEDS_OPS)),
            Verdict::WaitsForOps {
                waiting: vec![
                    "component lab/ax installed at 28c414720e32 [platform-install, undo revert]"
                        .to_owned(),
                    "component lab/ax at step server of its install [platform-install, undo revert]"
                        .to_owned(),
                ]
            }
        );
        assert_eq!(Verdict::of(&run("success", "")), Verdict::Passed);
        assert_eq!(
            Verdict::of(&json!({ "status": "in_progress" })),
            Verdict::Pending
        );
    }

    #[test]
    fn a_refused_change_or_an_error_is_a_failure_an_approval_cannot_mend() {
        let refused = NEEDS_OPS.replace(
            "  allowed  changelog",
            "  refused  charter lab changed: only ops change the charter\n  allowed  changelog",
        );
        assert!(matches!(
            Verdict::of(&run("failure", &refused)),
            Verdict::Failed { .. }
        ));
        let errors = format!("{NEEDS_OPS}\nerrors:\n  abc123 platform/lab/platform.yaml: bad\n");
        assert!(matches!(
            Verdict::of(&run("failure", &errors)),
            Verdict::Failed { .. }
        ));
        let team = NEEDS_OPS.replace(
            "approval from ops (avery)",
            "approval from team growth (alice)",
        );
        assert!(matches!(
            Verdict::of(&run("failure", &team)),
            Verdict::Failed { .. }
        ));
    }

    #[test]
    fn a_platform_change_holds_files_under_the_cluster_s_platform_and_changelog_alone() {
        let record = Record {
            github: GitHub::new("http://127.0.0.1:9", "t").expect("client"),
            repository: "alice/record".into(),
            login: "alice".into(),
            verify_app: 1,
            cluster: "lab".into(),
        };
        let files: Vec<String> = [
            "platform/lab/platform.yaml",
            "changelog/lab/build-lab-0-6-2.yaml",
            "charter/lab.yaml",
            "platform/lab-2/platform.yaml",
            "decisions/build-lab-0-6-2-ax-server-check.yaml",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            record.outside(&files),
            [
                "charter/lab.yaml",
                "platform/lab-2/platform.yaml",
                "decisions/build-lab-0-6-2-ax-server-check.yaml"
            ]
        );
    }
}
