// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where each part of the record lives in a record repository.
//!
//! ```text
//! charter/<cluster>.yaml
//! workloads/<team>/<name>/workload.yaml
//! workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml
//! workloads/<team>/<name>/scenarios/<scenario>/files/<path>
//! decisions/<id>.yaml
//! changelog/<cluster>/<entry>.yaml
//! platform/<cluster>/platform.yaml
//! platform/<cluster>/patches/<path>
//! platform/<cluster>/{system,apps,ax,models,serving,services}/<path>
//! platform/<cluster>/REBUILD.md
//! .github/workflows/tenir-verify.yml
//! CODEOWNERS
//! README.md
//! ```

use std::fmt;

use crate::name::{Id, Name};

/// The top-level directories that belong to the record. A path under one of
/// them that is not a record path is invalid, not outside the record.
const RECORD_DIRS: [&str; 5] = ["charter", "workloads", "decisions", "changelog", "platform"];

/// A path inside a record repository, parsed into what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RecordPath {
    /// `charter/<cluster>.yaml`, written by ops.
    Charter { cluster: Name },
    /// `workloads/<team>/<name>/workload.yaml`, written by the AI crew.
    Workload { team: Name, name: Name },
    /// `workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml`.
    Scenario {
        team: Name,
        workload: Name,
        scenario: Name,
    },
    /// `workloads/<team>/<name>/scenarios/<scenario>/files/<path>`: a file
    /// that the scenario starts with.
    ScenarioFile {
        team: Name,
        workload: Name,
        scenario: Name,
        file: RelPath,
    },
    /// `decisions/<id>.yaml`, opened by Tenir and answered by one crew.
    Decision { id: Id },
    /// `changelog/<cluster>/<entry>.yaml`, written by Tenir.
    ChangelogEntry { cluster: Name, entry: Id },
    /// `platform/<cluster>/platform.yaml`: components, versions and pins.
    Platform { cluster: Name },
    /// `platform/<cluster>/patches/<path>`: a local patch that ops approved.
    Patch { cluster: Name, file: RelPath },
    /// `platform/<cluster>/{system,apps,ax,models,serving,services}/<path>`,
    /// rendered by Tenir.
    Generated {
        cluster: Name,
        tree: Tree,
        file: RelPath,
    },
    /// `platform/<cluster>/REBUILD.md`, rendered by Tenir.
    Rebuild { cluster: Name },
    /// `.github/workflows/tenir-verify.yml`: the gate.
    GateWorkflow,
    /// `CODEOWNERS`: who must approve changes to the charter and the gate.
    CodeOwners,
    /// `README.md`
    Readme,
}

/// The six generated trees of a cluster's platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tree {
    /// Shared components, applied by the GitOps engine with cluster-wide rights.
    System,
    /// The components that only models need, applied by the GitOps engine
    /// apart from `system`, so that no step of another component waits for them.
    Serving,
    /// Per-workload objects, namespaced only, applied by the GitOps engine.
    Apps,
    /// AX objects, applied by the keeper through AX's API.
    Ax,
    /// What serves the models, namespaced only, applied by the GitOps engine
    /// apart from `apps`, so that a model slow to start holds up no task.
    Models,
    /// What runs the services, namespaced only, applied by the GitOps engine
    /// apart from the others, so that no other tree may hold a Deployment of
    /// a team's code.
    Services,
}

impl Tree {
    pub fn dir(self) -> &'static str {
        match self {
            Tree::System => "system",
            Tree::Apps => "apps",
            Tree::Ax => "ax",
            Tree::Models => "models",
            Tree::Serving => "serving",
            Tree::Services => "services",
        }
    }
}

/// A relative path below a fixed record directory: no empty, `.` or `..`
/// components, no backslash and no control characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

impl RelPath {
    pub fn new(value: impl Into<String>) -> Result<Self, String> {
        let value = value.into();
        if value.is_empty() {
            return Err("the path is empty".into());
        }
        for part in value.split('/') {
            check_component(part)?;
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn yaml_stem(file: &str) -> Result<&str, String> {
    file.strip_suffix(".yaml")
        .ok_or_else(|| "the file must end in .yaml".to_owned())
}

fn check_component(part: &str) -> Result<(), String> {
    match part {
        "" => Err("the path has an empty component".into()),
        "." | ".." => Err(format!("the path has a {part:?} component")),
        _ if part.contains('\\') => Err("the path contains a backslash".into()),
        _ if part.chars().any(char::is_control) => {
            Err("the path contains a control character".into())
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The path is not part of the record at all.
    #[error("{0} is outside the record")]
    Outside(String),
    /// The path sits where the record lives but is not a record path.
    #[error("{path}: {reason}")]
    Invalid { path: String, reason: String },
}

impl RecordPath {
    /// Parses a path relative to the root of a record repository, with `/`
    /// as the separator, as Git writes it.
    pub fn parse(path: &str) -> Result<Self, PathError> {
        let invalid = |reason: String| PathError::Invalid {
            path: path.to_owned(),
            reason,
        };
        let parts: Vec<&str> = path.split('/').collect();
        for part in &parts {
            check_component(part).map_err(invalid)?;
        }
        let name = |s: &str| Name::new(s).map_err(|e| invalid(e.to_string()));
        let id = |s: &str| Id::new(s).map_err(|e| invalid(e.to_string()));
        let rel = |rest: &[&str]| RelPath::new(rest.join("/")).map_err(invalid);

        Ok(match parts.as_slice() {
            ["charter", file] => RecordPath::Charter {
                cluster: name(yaml_stem(file).map_err(invalid)?)?,
            },
            ["workloads", team, workload, "workload.yaml"] => RecordPath::Workload {
                team: name(team)?,
                name: name(workload)?,
            },
            [
                "workloads",
                team,
                workload,
                "scenarios",
                scenario,
                "scenario.yaml",
            ] => RecordPath::Scenario {
                team: name(team)?,
                workload: name(workload)?,
                scenario: name(scenario)?,
            },
            [
                "workloads",
                team,
                workload,
                "scenarios",
                scenario,
                "files",
                rest @ ..,
            ] if !rest.is_empty() => RecordPath::ScenarioFile {
                team: name(team)?,
                workload: name(workload)?,
                scenario: name(scenario)?,
                file: rel(rest)?,
            },
            ["decisions", file] => RecordPath::Decision {
                id: id(yaml_stem(file).map_err(invalid)?)?,
            },
            ["changelog", cluster, file] => RecordPath::ChangelogEntry {
                cluster: name(cluster)?,
                entry: id(yaml_stem(file).map_err(invalid)?)?,
            },
            ["platform", cluster, "platform.yaml"] => RecordPath::Platform {
                cluster: name(cluster)?,
            },
            ["platform", cluster, "REBUILD.md"] => RecordPath::Rebuild {
                cluster: name(cluster)?,
            },
            ["platform", cluster, "patches", rest @ ..] if !rest.is_empty() => RecordPath::Patch {
                cluster: name(cluster)?,
                file: rel(rest)?,
            },
            ["platform", cluster, tree, rest @ ..] if !rest.is_empty() => {
                let tree = match *tree {
                    "system" => Tree::System,
                    "apps" => Tree::Apps,
                    "ax" => Tree::Ax,
                    "models" => Tree::Models,
                    "serving" => Tree::Serving,
                    "services" => Tree::Services,
                    other => {
                        return Err(invalid(format!(
                            "{other:?} is not a platform directory; expected system, apps, ax, models, serving, services or patches"
                        )));
                    }
                };
                RecordPath::Generated {
                    cluster: name(cluster)?,
                    tree,
                    file: rel(rest)?,
                }
            }
            [".github", "workflows", "tenir-verify.yml"] => RecordPath::GateWorkflow,
            ["CODEOWNERS"] => RecordPath::CodeOwners,
            ["README.md"] => RecordPath::Readme,
            [top, ..] if RECORD_DIRS.contains(top) => {
                return Err(invalid(format!(
                    "not a path that the {top}/ directory holds"
                )));
            }
            _ => return Err(PathError::Outside(path.to_owned())),
        })
    }

    /// The cluster the path belongs to, for paths that belong to one.
    pub fn cluster(&self) -> Option<&Name> {
        match self {
            RecordPath::Charter { cluster }
            | RecordPath::ChangelogEntry { cluster, .. }
            | RecordPath::Platform { cluster }
            | RecordPath::Patch { cluster, .. }
            | RecordPath::Generated { cluster, .. }
            | RecordPath::Rebuild { cluster } => Some(cluster),
            _ => None,
        }
    }

    /// The team the path belongs to, for workload paths.
    pub fn team(&self) -> Option<&Name> {
        match self {
            RecordPath::Workload { team, .. }
            | RecordPath::Scenario { team, .. }
            | RecordPath::ScenarioFile { team, .. } => Some(team),
            _ => None,
        }
    }

    /// Whether Tenir renders the file. People change these through pins.
    pub fn is_generated(&self) -> bool {
        matches!(
            self,
            RecordPath::Generated { .. } | RecordPath::Rebuild { .. }
        )
    }
}

impl fmt::Display for RecordPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordPath::Charter { cluster } => write!(f, "charter/{cluster}.yaml"),
            RecordPath::Workload { team, name } => {
                write!(f, "workloads/{team}/{name}/workload.yaml")
            }
            RecordPath::Scenario {
                team,
                workload,
                scenario,
            } => write!(
                f,
                "workloads/{team}/{workload}/scenarios/{scenario}/scenario.yaml"
            ),
            RecordPath::ScenarioFile {
                team,
                workload,
                scenario,
                file,
            } => write!(
                f,
                "workloads/{team}/{workload}/scenarios/{scenario}/files/{file}"
            ),
            RecordPath::Decision { id } => write!(f, "decisions/{id}.yaml"),
            RecordPath::ChangelogEntry { cluster, entry } => {
                write!(f, "changelog/{cluster}/{entry}.yaml")
            }
            RecordPath::Platform { cluster } => write!(f, "platform/{cluster}/platform.yaml"),
            RecordPath::Patch { cluster, file } => write!(f, "platform/{cluster}/patches/{file}"),
            RecordPath::Generated {
                cluster,
                tree,
                file,
            } => write!(f, "platform/{cluster}/{}/{file}", tree.dir()),
            RecordPath::Rebuild { cluster } => write!(f, "platform/{cluster}/REBUILD.md"),
            RecordPath::GateWorkflow => f.write_str(".github/workflows/tenir-verify.yml"),
            RecordPath::CodeOwners => f.write_str("CODEOWNERS"),
            RecordPath::Readme => f.write_str("README.md"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Name {
        Name::new(s).unwrap()
    }

    fn r(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn every_kind_of_record_path_parses_and_prints_back() {
        let cases = [
            (
                "charter/lab.yaml",
                RecordPath::Charter { cluster: n("lab") },
            ),
            (
                "workloads/growth/release-notes/workload.yaml",
                RecordPath::Workload {
                    team: n("growth"),
                    name: n("release-notes"),
                },
            ),
            (
                "workloads/growth/release-notes/scenarios/weekly/scenario.yaml",
                RecordPath::Scenario {
                    team: n("growth"),
                    workload: n("release-notes"),
                    scenario: n("weekly"),
                },
            ),
            (
                "workloads/growth/release-notes/scenarios/weekly/files/repo/CHANGES.md",
                RecordPath::ScenarioFile {
                    team: n("growth"),
                    workload: n("release-notes"),
                    scenario: n("weekly"),
                    file: r("repo/CHANGES.md"),
                },
            ),
            (
                "decisions/20261120-growth-memory.yaml",
                RecordPath::Decision {
                    id: Id::new("20261120-growth-memory").unwrap(),
                },
            ),
            (
                "changelog/lab/20261120t070003-build.yaml",
                RecordPath::ChangelogEntry {
                    cluster: n("lab"),
                    entry: Id::new("20261120t070003-build").unwrap(),
                },
            ),
            (
                "platform/lab/platform.yaml",
                RecordPath::Platform { cluster: n("lab") },
            ),
            (
                "platform/lab/patches/ax-storage-class.yaml",
                RecordPath::Patch {
                    cluster: n("lab"),
                    file: r("ax-storage-class.yaml"),
                },
            ),
            (
                "platform/lab/system/ate-system/installer.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::System,
                    file: r("ate-system/installer.yaml"),
                },
            ),
            (
                "platform/lab/serving/kserve/install.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::Serving,
                    file: r("kserve/install.yaml"),
                },
            ),
            (
                "platform/lab/apps/growth/release-notes.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::Apps,
                    file: r("growth/release-notes.yaml"),
                },
            ),
            (
                "platform/lab/ax/gateways/growth-release-notes.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::Ax,
                    file: r("gateways/growth-release-notes.yaml"),
                },
            ),
            (
                "platform/lab/models/support/assistant/version.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::Models,
                    file: r("support/assistant/version.yaml"),
                },
            ),
            (
                "platform/lab/services/shop/checkout/deployment.yaml",
                RecordPath::Generated {
                    cluster: n("lab"),
                    tree: Tree::Services,
                    file: r("shop/checkout/deployment.yaml"),
                },
            ),
            (
                "platform/lab/REBUILD.md",
                RecordPath::Rebuild { cluster: n("lab") },
            ),
            (
                ".github/workflows/tenir-verify.yml",
                RecordPath::GateWorkflow,
            ),
            ("CODEOWNERS", RecordPath::CodeOwners),
            ("README.md", RecordPath::Readme),
        ];
        for (path, expected) in cases {
            let parsed = RecordPath::parse(path).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert_eq!(parsed, expected, "{path}");
            assert_eq!(parsed.to_string(), path, "{path} prints back");
        }
    }

    #[test]
    fn paths_outside_the_record_are_rejected_as_outside() {
        for path in [
            "src/main.rs",
            "docs/notes.md",
            ".github/workflows/ci.yml",
            ".github/CODEOWNERS",
            "Makefile",
            "readme.md",
            "charters/lab.yaml",
        ] {
            assert_eq!(
                RecordPath::parse(path),
                Err(PathError::Outside(path.to_owned())),
                "{path}"
            );
        }
    }

    #[test]
    fn malformed_paths_inside_the_record_are_invalid() {
        for path in [
            "charter/lab.yml",
            "charter/Lab.yaml",
            "charter/lab/extra.yaml",
            "charter",
            "workloads/growth/release-notes",
            "workloads/growth/release-notes/notes.txt",
            "workloads/growth/release-notes/scenarios/weekly/files",
            "workloads/Growth/release-notes/workload.yaml",
            "decisions/Open.yaml",
            "changelog/lab/entry.json",
            "platform/lab/other/x.yaml",
            "platform/lab/system",
            "platform/lab/models",
            "platform/lab_1/platform.yaml",
            "/charter/lab.yaml",
            "charter//lab.yaml",
            "charter/./lab.yaml",
            "workloads/growth/x/scenarios/s/files/../../../../charter/lab.yaml",
            "platform/lab/system/a\\b.yaml",
            "",
        ] {
            assert!(
                matches!(RecordPath::parse(path), Err(PathError::Invalid { .. })),
                "{path:?} should be invalid, got {:?}",
                RecordPath::parse(path)
            );
        }
    }

    #[test]
    fn helpers_name_cluster_team_and_generated() {
        for tree in ["system", "apps", "ax", "models", "serving"] {
            let generated = RecordPath::parse(&format!("platform/lab/{tree}/a.yaml")).unwrap();
            assert_eq!(generated.cluster(), Some(&n("lab")));
            assert!(generated.is_generated(), "{tree}");
        }
        assert!(
            RecordPath::parse("platform/lab/REBUILD.md")
                .unwrap()
                .is_generated()
        );
        assert!(
            !RecordPath::parse("platform/lab/patches/p.yaml")
                .unwrap()
                .is_generated()
        );
        let workload = RecordPath::parse("workloads/growth/w/workload.yaml").unwrap();
        assert_eq!(workload.team(), Some(&n("growth")));
        assert_eq!(workload.cluster(), None);
    }
}
