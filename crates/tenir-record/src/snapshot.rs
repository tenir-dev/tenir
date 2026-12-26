// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A whole record at one moment: every file of the repository, and the
//! record files among them as typed objects.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde::de::DeserializeOwned;

use crate::changelog::ChangelogEntry;
use crate::charter::Charter;
use crate::decision::Decision;
use crate::layout::{PathError, RecordPath, RelPath};
use crate::model::{name_problems, team_problem};
use crate::name::{Id, Name};
use crate::parse::{Validate, from_yaml};
use crate::patch::LocalPatch;
use crate::platform::Platform;
use crate::scenario::{Check, Scenario};
use crate::values::WorkloadRef;
use crate::workload::Workload;

/// The largest file a record may hold. A larger one is an error, so that a
/// pull request cannot stall the gate with a huge file.
pub const MAX_FILE_BYTES: usize = 16 << 20;

/// One thing wrong with a record, at the file and field it is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordError {
    pub path: String,
    pub field: String,
    pub message: String,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.field.as_str() {
            "" => write!(f, "{}: {}", self.path, self.message),
            field => write!(f, "{}: {field}: {}", self.path, self.message),
        }
    }
}

/// A workload directory: the workload and its scenarios.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadDir {
    pub workload: Workload,
    pub scenarios: BTreeMap<Name, Scenario>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub charters: BTreeMap<Name, Charter>,
    pub workloads: BTreeMap<WorkloadRef, WorkloadDir>,
    pub decisions: BTreeMap<Id, Decision>,
    pub changelog: BTreeMap<(Name, Id), ChangelogEntry>,
    pub platforms: BTreeMap<Name, Platform>,
    /// The local patches, by cluster and path below `patches/`.
    pub patches: BTreeMap<(Name, RelPath), LocalPatch>,
    /// Every file in the repository, record or not, by path.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// A repository that could not be read at all.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("reading {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("git {args}: {message}")]
    Git { args: String, message: String },
}

impl Snapshot {
    /// Builds a snapshot from every file of a repository. The snapshot holds
    /// what could be read; the errors say what could not, all of them.
    pub fn from_files(files: BTreeMap<String, Vec<u8>>) -> (Snapshot, Vec<RecordError>) {
        let mut loader = Loader::default();
        for (path, bytes) in &files {
            loader.file(path, bytes);
        }
        let (mut snapshot, mut errors) = loader.finish();
        snapshot.files = files;
        errors.sort();
        (snapshot, errors)
    }

    /// The working tree under `root`, without `.git`.
    pub fn from_dir(root: &Path) -> Result<(Snapshot, Vec<RecordError>), LoadError> {
        let mut files = BTreeMap::new();
        let mut links = Vec::new();
        walk(root, root, &mut files, &mut links)?;
        let (snapshot, mut errors) = Snapshot::from_files(files);
        errors.extend(links.into_iter().filter_map(link_error));
        errors.sort();
        Ok((snapshot, errors))
    }

    /// The tree of `rev` in the Git repository at `repo`, read with the
    /// `git` binary.
    pub fn from_git(repo: &Path, rev: &str) -> Result<(Snapshot, Vec<RecordError>), LoadError> {
        let entries = git_tree(repo, rev)?;
        let mut files = BTreeMap::new();
        let mut errors = Vec::new();
        // A blob over the limit is refused without being read, so that no
        // pull request can make a reader load a file of any size.
        for entry in entries
            .iter()
            .filter(|e| e.kind == "blob" && e.size.is_some_and(|s| s > MAX_FILE_BYTES))
        {
            errors.push(RecordError {
                path: entry.path.clone(),
                field: String::new(),
                message: format!("the file is larger than {} MiB", MAX_FILE_BYTES >> 20),
            });
        }
        let blobs: Vec<&TreeEntry> = entries
            .iter()
            .filter(|e| e.kind == "blob" && e.size.is_none_or(|s| s <= MAX_FILE_BYTES))
            .collect();
        let contents = git_blobs(repo, &blobs)?;
        for (entry, bytes) in blobs.into_iter().zip(contents) {
            if entry.mode == "120000" {
                errors.extend(link_error(entry.path.clone()));
                if matches!(RecordPath::parse(&entry.path), Err(PathError::Outside(_))) {
                    files.insert(entry.path.clone(), bytes);
                }
                continue;
            }
            files.insert(entry.path.clone(), bytes);
        }
        for entry in entries.iter().filter(|e| e.kind == "commit") {
            if matches!(RecordPath::parse(&entry.path), Err(PathError::Outside(_))) {
                files.insert(
                    entry.path.clone(),
                    format!("submodule {}", entry.id).into_bytes(),
                );
            } else {
                errors.push(RecordError {
                    path: entry.path.clone(),
                    field: String::new(),
                    message: "a submodule cannot be part of the record".into(),
                });
            }
        }
        let (snapshot, mut record_errors) = Snapshot::from_files(files);
        record_errors.extend(errors);
        record_errors.sort();
        Ok((snapshot, record_errors))
    }

    pub fn workload(&self, team: &str, name: &str) -> Option<&WorkloadDir> {
        self.workloads
            .iter()
            .find(|(r, _)| r.team.as_str() == team && r.name.as_str() == name)
            .map(|(_, w)| w)
    }
}

fn link_error(path: String) -> Option<RecordError> {
    match RecordPath::parse(&path) {
        Err(PathError::Outside(_)) => None,
        _ => Some(RecordError {
            path,
            field: String::new(),
            message: "a symbolic link cannot be part of the record".into(),
        }),
    }
}

/// Reads record files as they come and checks what spans files at the end.
#[derive(Default)]
struct Loader {
    snapshot: Snapshot,
    errors: Vec<RecordError>,
    /// Every workload.yaml seen, with its content when it parsed.
    workloads: BTreeMap<WorkloadRef, Option<Workload>>,
    /// Every scenario.yaml seen, with its content when it parsed.
    scenarios: BTreeMap<(WorkloadRef, Name), Option<Scenario>>,
    scenario_files: Vec<(WorkloadRef, Name, String)>,
}

impl Loader {
    fn error(&mut self, path: &str, field: &str, message: impl Into<String>) {
        self.errors.push(RecordError {
            path: path.to_owned(),
            field: field.to_owned(),
            message: message.into(),
        });
    }

    fn parse<T: DeserializeOwned + Validate>(&mut self, path: &str, bytes: &[u8]) -> Option<T> {
        let Ok(text) = std::str::from_utf8(bytes) else {
            self.error(path, "", "a record file must be UTF-8 text");
            return None;
        };
        match from_yaml::<T>(text) {
            Ok(value) => Some(value),
            Err(errors) => {
                for e in errors {
                    self.error(path, &e.field, e.message);
                }
                None
            }
        }
    }

    fn file(&mut self, path: &str, bytes: &[u8]) {
        let record_path = match RecordPath::parse(path) {
            Ok(p) => p,
            Err(PathError::Outside(_)) => return,
            Err(PathError::Invalid { reason, .. }) => return self.error(path, "", reason),
        };
        if bytes.len() > MAX_FILE_BYTES {
            let limit = MAX_FILE_BYTES >> 20;
            return self.error(path, "", format!("the file is larger than {limit} MiB"));
        }
        match record_path {
            RecordPath::Charter { cluster } => {
                if let Some(charter) = self.parse::<Charter>(path, bytes) {
                    if charter.cluster != cluster {
                        let named = &charter.cluster;
                        self.error(
                            path,
                            "cluster",
                            format!("the file is charter/{cluster}.yaml but names cluster {named}"),
                        );
                    }
                    self.snapshot.charters.insert(cluster, charter);
                }
            }
            RecordPath::Workload { team, name } => {
                let workload = self.parse::<Workload>(path, bytes);
                if let Some(w) = &workload
                    && w.team != team
                {
                    let named = &w.team;
                    self.error(
                        path,
                        "team",
                        format!("the file is under workloads/{team}/ but names team {named}"),
                    );
                }
                self.workloads.insert(WorkloadRef { team, name }, workload);
            }
            RecordPath::Scenario {
                team,
                workload,
                scenario,
            } => {
                let parsed = self.parse::<Scenario>(path, bytes);
                let key = (
                    WorkloadRef {
                        team,
                        name: workload,
                    },
                    scenario,
                );
                self.scenarios.insert(key, parsed);
            }
            RecordPath::ScenarioFile {
                team,
                workload,
                scenario,
                ..
            } => {
                let workload = WorkloadRef {
                    team,
                    name: workload,
                };
                self.scenario_files
                    .push((workload, scenario, path.to_owned()));
            }
            RecordPath::Decision { id } => {
                if let Some(decision) = self.parse::<Decision>(path, bytes) {
                    self.snapshot.decisions.insert(id, decision);
                }
            }
            RecordPath::ChangelogEntry { cluster, entry } => {
                if let Some(e) = self.parse::<ChangelogEntry>(path, bytes) {
                    self.snapshot.changelog.insert((cluster, entry), e);
                }
            }
            RecordPath::Platform { cluster } => {
                if let Some(platform) = self.parse::<Platform>(path, bytes) {
                    if platform.cluster != cluster {
                        let named = &platform.cluster;
                        self.error(
                            path,
                            "cluster",
                            format!(
                                "the file is under platform/{cluster}/ but names cluster {named}"
                            ),
                        );
                    }
                    self.snapshot.platforms.insert(cluster, platform);
                }
            }
            RecordPath::Patch { cluster, file } => {
                if let Some(patch) = self.parse::<LocalPatch>(path, bytes) {
                    self.snapshot.patches.insert((cluster, file), patch);
                }
            }
            RecordPath::Generated { .. }
            | RecordPath::Rebuild { .. }
            | RecordPath::GateWorkflow
            | RecordPath::CodeOwners
            | RecordPath::Readme => {}
        }
    }

    fn finish(mut self) -> (Snapshot, Vec<RecordError>) {
        let scenarios = std::mem::take(&mut self.scenarios);
        for (workload, scenario, path) in std::mem::take(&mut self.scenario_files) {
            if !scenarios.contains_key(&(workload, scenario.clone())) {
                self.error(
                    &path,
                    "",
                    format!("a starting file of scenario {scenario}, which has no scenario.yaml"),
                );
            }
        }
        let mut by_workload: BTreeMap<WorkloadRef, BTreeMap<Name, Scenario>> = BTreeMap::new();
        for ((workload, name), parsed) in scenarios {
            if !self.workloads.contains_key(&workload) {
                let path = format!("workloads/{workload}/scenarios/{name}/scenario.yaml");
                self.error(
                    &path,
                    "",
                    format!("a scenario of {workload}, which has no workload.yaml"),
                );
            } else if let Some(scenario) = parsed {
                by_workload
                    .entry(workload)
                    .or_default()
                    .insert(name, scenario);
            }
        }
        for (workload_ref, workload) in std::mem::take(&mut self.workloads) {
            if let Some(workload) = workload {
                let scenarios = by_workload.remove(&workload_ref).unwrap_or_default();
                if workload.model.is_some() {
                    self.model(&workload_ref, &scenarios);
                }
                if workload.service.is_some() {
                    self.service(&workload_ref, &workload, &scenarios);
                }
                self.snapshot.workloads.insert(
                    workload_ref,
                    WorkloadDir {
                        workload,
                        scenarios,
                    },
                );
            }
        }
        (self.snapshot, self.errors)
    }

    /// What is wrong with a service that its file alone does not tell: the
    /// name of its folder, too many scenarios, and scenarios that do not fit
    /// between two checks.
    fn service(
        &mut self,
        service: &WorkloadRef,
        workload: &Workload,
        scenarios: &BTreeMap<Name, Scenario>,
    ) {
        let path = format!("workloads/{service}/workload.yaml");
        for why in crate::service::name_problems(&service.name) {
            self.error(&path, "", format!("the name of its folder {why}"));
        }
        if let Some(why) = crate::service::scenarios_problem(scenarios.len()) {
            self.error(&path, "", why);
        }
        let Some(serve) = workload.service.as_ref().map(|s| &s.serve) else {
            return;
        };
        let checked = scenarios.values().filter(|s| s.during.is_none()).count();
        if let Some(answer) = &serve.answer_within
            && let Some(why) =
                crate::service::cadence_problem(checked, answer, &serve.check_every())
        {
            self.error(&path, "serve.checkEvery", why);
        }
    }

    /// What is wrong with a model that only its place in the repository
    /// tells: the names of its folders, which name what runs in the cluster,
    /// and a scenario that has the task of another team ask its questions.
    fn model(&mut self, model: &WorkloadRef, scenarios: &BTreeMap<Name, Scenario>) {
        let path = format!("workloads/{model}/workload.yaml");
        for why in name_problems(&model.name) {
            self.error(&path, "", format!("the name of its folder {why}"));
        }
        if let Some(why) = team_problem(&model.team) {
            self.error(&path, "team", why);
        }
        for (name, scenario) in scenarios {
            if let Some(Check::Task(task)) = &scenario.check
                && task.team != model.team
            {
                self.error(
                    &format!("workloads/{model}/scenarios/{name}/scenario.yaml"),
                    "check.task",
                    format!(
                        "{task} is a task of another team: name one of {}'s own",
                        model.team
                    ),
                );
            }
        }
    }
}

fn walk(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
    links: &mut Vec<String>,
) -> Result<(), LoadError> {
    let io = |path: &Path, source| LoadError::Io {
        path: path.display().to_string(),
        source,
    };
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| io(dir, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io(dir, e))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if dir == root && entry.file_name() == ".git" {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .expect("walked paths are under the root")
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let kind = entry.file_type().map_err(|e| io(&path, e))?;
        if kind.is_symlink() {
            links.push(relative);
        } else if kind.is_dir() {
            walk(root, &path, files, links)?;
        } else if kind.is_file() {
            let bytes = std::fs::read(&path).map_err(|e| io(&path, e))?;
            files.insert(relative, bytes);
        }
    }
    Ok(())
}

struct TreeEntry {
    mode: String,
    kind: String,
    id: String,
    path: String,
    /// The blob's size in bytes, as the tree lists it; none for a tree or a
    /// submodule.
    size: Option<usize>,
}

fn git(repo: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    command
}

fn git_error(args: &[&str], message: impl Into<String>) -> LoadError {
    LoadError::Git {
        args: args.join(" "),
        message: message.into(),
    }
}

fn git_tree(repo: &Path, rev: &str) -> Result<Vec<TreeEntry>, LoadError> {
    let args = ["ls-tree", "-r", "-l", "-z", "--full-tree", rev];
    let out = git(repo, &args)
        .output()
        .map_err(|e| git_error(&args, e.to_string()))?;
    if !out.status.success() {
        return Err(git_error(
            &args,
            String::from_utf8_lossy(&out.stderr).trim(),
        ));
    }
    out.stdout
        .split(|b| *b == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let text = String::from_utf8(record.to_vec())
                .map_err(|_| git_error(&args, "a path in the tree is not UTF-8"))?;
            let (meta, path) = text
                .split_once('\t')
                .ok_or_else(|| git_error(&args, format!("unexpected line {text:?}")))?;
            // With -l the size follows the id, padded with spaces.
            let mut parts = meta.split(' ').filter(|part| !part.is_empty());
            let (Some(mode), Some(kind), Some(id), Some(size)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(git_error(&args, format!("unexpected line {text:?}")));
            };
            Ok(TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                id: id.to_owned(),
                path: path.to_owned(),
                size: size.parse().ok(),
            })
        })
        .collect()
}

/// Reads blobs through one `git cat-file --batch`, in order.
fn git_blobs(repo: &Path, entries: &[&TreeEntry]) -> Result<Vec<Vec<u8>>, LoadError> {
    let args = ["cat-file", "--batch"];
    let mut child = git(repo, &args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| git_error(&args, e.to_string()))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for id in ids {
            writeln!(stdin, "{id}")?;
        }
        Ok(())
    });
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut blobs = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut header = String::new();
        stdout
            .read_line(&mut header)
            .map_err(|e| git_error(&args, e.to_string()))?;
        let size: usize = header
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                git_error(
                    &args,
                    format!("unexpected header {header:?} for {}", entry.path),
                )
            })?;
        let mut bytes = vec![0; size];
        stdout
            .read_exact(&mut bytes)
            .map_err(|e| git_error(&args, e.to_string()))?;
        let mut newline = [0u8; 1];
        stdout
            .read_exact(&mut newline)
            .map_err(|e| git_error(&args, e.to_string()))?;
        blobs.push(bytes);
    }
    writer
        .join()
        .expect("the writer thread does not panic")
        .map_err(|e| git_error(&args, e.to_string()))?;
    let status = child.wait().map_err(|e| git_error(&args, e.to_string()))?;
    if !status.success() {
        return Err(git_error(&args, format!("exited with {status}")));
    }
    Ok(blobs)
}
