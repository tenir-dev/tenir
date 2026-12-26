// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The renderer: one pure function from the record's sources and the packs to
//! the generated tree. The same record and packs give the same bytes.

pub mod agent;
pub mod argo;
pub mod door;
pub mod model;
pub mod model_door;
pub mod model_fetch;
pub mod model_proof;
pub mod model_scale;
mod patch;
mod rebuild;
pub mod service;
pub mod service_plan;
pub mod session_driver;
mod system;
mod waiting;
mod workload;
pub(crate) mod yaml;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Map, Value};
use tenir_record::changelog::Outcome;
use tenir_record::layout::Tree;
use tenir_record::{Name, RecordPath, Snapshot};

use crate::Index;
use crate::model::PackTree;

pub use argo::ArgoCd;
pub use workload::{CREDENTIAL_LABEL, TEMPLATE_PATH, TaskTemplate, runs_namespace, version_name};

/// The generated files of one cluster, by path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Generated {
    pub files: BTreeMap<RecordPath, Vec<u8>>,
}

impl Generated {
    /// Every file after a line with its path, for golden tests and reports.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (path, bytes) in &self.files {
            let _ = writeln!(out, "=== {path}");
            out.push_str(&String::from_utf8_lossy(bytes));
        }
        out
    }
}

/// What a GitOps engine needs on each object so that a sync on an empty
/// cluster applies the build's steps in order.
pub trait Marks {
    /// Marks an object with its step's wave. A higher wave applies later.
    fn mark(&self, object: &mut Map<String, Value>, wave: u32);
    /// Marks an object of a kind that a Job of the platform defines, so that
    /// a sync that starts before the Job has run does not refuse it.
    fn mark_defined_later(&self, _object: &mut Map<String, Value>) {}
}

/// No marks.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoMarks;

impl Marks for NoMarks {
    fn mark(&self, _object: &mut Map<String, Value>, _wave: u32) {}
}

/// Something that could not be rendered, at the file it comes from.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{at}: {message}")]
pub struct RenderError {
    pub at: String,
    pub message: String,
}

impl RenderError {
    fn new(at: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            message: message.into(),
        }
    }
}

/// A generated file that is not what its sources render to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    pub path: String,
    pub message: String,
}

/// Every generated file under the trees of a cluster's platform, and `REBUILD.md`,
/// that differs from the render of the record's sources, is missing, or has
/// no source; and everything that cannot be rendered. Empty when the
/// generated tree is exactly the render.
pub fn check(record: &Snapshot, packs: &Index, marks: &dyn Marks) -> Vec<Mismatch> {
    check_against(record, record, packs, marks)
}

/// As `check`, with the files an upgrade has not reached yet held to what
/// `committed` has.
fn check_against(
    record: &Snapshot,
    committed: &Snapshot,
    packs: &Index,
    marks: &dyn Marks,
) -> Vec<Mismatch> {
    let mut found: BTreeMap<RecordPath, &[u8]> = record
        .files
        .iter()
        .filter_map(|(path, bytes)| match RecordPath::parse(path) {
            Ok(parsed @ (RecordPath::Generated { .. } | RecordPath::Rebuild { .. })) => {
                Some((parsed, bytes.as_slice()))
            }
            _ => None,
        })
        .collect();
    let mut mismatches = Vec::new();
    let mut rendered: BTreeMap<RecordPath, Vec<u8>> = BTreeMap::new();
    for cluster in record.platforms.keys() {
        match render_with(record, committed, cluster, packs, marks) {
            Ok(tree) => rendered.extend(tree.files),
            Err(errors) => {
                for error in errors {
                    let (path, field) =
                        error.at.split_once(": ").unwrap_or((error.at.as_str(), ""));
                    let message = if field.is_empty() {
                        error.message.clone()
                    } else {
                        format!("{field}: {}", error.message)
                    };
                    mismatches.push(Mismatch {
                        path: path.to_owned(),
                        message: format!("cannot be rendered: {message}"),
                    });
                }
                // What could not be rendered cannot be compared either.
                found.retain(|path, _| path.cluster() != Some(cluster));
            }
        }
    }
    for (path, bytes) in &rendered {
        match found.remove(path) {
            None => mismatches.push(Mismatch {
                path: path.to_string(),
                message: "is missing: its sources render it".into(),
            }),
            Some(existing) if existing != bytes.as_slice() => mismatches.push(Mismatch {
                path: path.to_string(),
                message: "differs from what its sources render to; change the sources, or pin the component".into(),
            }),
            Some(_) => {}
        }
    }
    for path in found.keys() {
        mismatches.push(Mismatch {
            path: path.to_string(),
            message: "no source renders it; generated files come only from their sources".into(),
        });
    }
    mismatches.sort_by(|a, b| a.path.cmp(&b.path));
    mismatches
}

/// Whether the template `entry` of `pack` renders from the parameter
/// `parameter` through the renderer, which reads the parameter into values
/// of its own rather than the template reading `params.<name>`.
pub fn renders_from(pack: &str, entry: &str, parameter: &str) -> bool {
    match (pack, parameter) {
        ("door", door::ISSUER_PARAMETER) => door::ISSUER_RENDERS.contains(&entry),
        (model_door::PACK, door::ISSUER_PARAMETER) => model_door::ISSUER_RENDERS.contains(&entry),
        (crate::needs::ARGO_CD, system::SERVICES_PARAMETER) => {
            system::SERVICES_RENDERS.contains(&entry)
        }
        _ => false,
    }
}

/// The generated tree of `cluster`. A cluster without a platform file has
/// none yet.
pub fn render(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    marks: &dyn Marks,
) -> Result<Generated, Vec<RenderError>> {
    render_with(record, record, cluster, packs, marks)
}

/// As `render`, with the files an upgrade has not reached yet, those of the
/// components that wait for their own, and the policies of a service that
/// leaves, kept as `committed` has them: the record a change is judged
/// against.
pub fn render_with(
    record: &Snapshot,
    committed: &Snapshot,
    cluster: &Name,
    packs: &Index,
    marks: &dyn Marks,
) -> Result<Generated, Vec<RenderError>> {
    rendered(record, committed, cluster, packs, marks, None)
}

/// As `render`, for `tenir install`'s bootstrap manifests, before the record
/// has a charter: the keeper and Tenir's service accounts name the Secrets
/// of `registry`, the charter's to be, as the record renders them after.
pub fn render_bootstrap(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    marks: &dyn Marks,
    registry: Option<&tenir_record::charter::Registry>,
) -> Result<Generated, Vec<RenderError>> {
    rendered(record, record, cluster, packs, marks, registry)
}

fn rendered(
    record: &Snapshot,
    committed: &Snapshot,
    cluster: &Name,
    packs: &Index,
    marks: &dyn Marks,
    bootstrap: Option<&tenir_record::charter::Registry>,
) -> Result<Generated, Vec<RenderError>> {
    let Some(platform) = record.platforms.get(cluster) else {
        return Ok(Generated::default());
    };
    let patches: Vec<_> = record
        .patches
        .iter()
        .filter(|((c, _), _)| c == cluster)
        .map(|((_, file), patch)| (file, patch))
        .collect();
    let charter = record.charters.get(cluster);
    let registry = charter.and_then(|charter| charter.registry());
    let mirror = registry.and_then(|registry| registry.mirror());
    let webhooks: Vec<String> = charter
        .map(|c| {
            c.notify
                .ops
                .iter()
                .chain(c.notify.teams.values())
                .map(ToString::to_string)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .unwrap_or_default();
    let charted = system::Charted {
        webhooks,
        checkpoints_secret: charter
            .and_then(|c| c.checkpoints.as_ref()?.read_secret.as_ref())
            .map(ToString::to_string),
        slack: charter.is_some_and(|c| c.slack.is_some()),
        console: charter.and_then(|c| c.console.clone()),
        door: door::config_of(platform, packs),
        model_door: model_door::config_of(platform, packs),
        prometheus: model::numbers_namespace(platform, charter).map(str::to_owned),
        serving: serving_is_applied(record, cluster, platform, packs),
        registry: charter
            .and_then(|c| c.registry.clone())
            .or_else(|| bootstrap.cloned()),
    };
    let kept = |path: &RecordPath| committed.files.get(&path.to_string()).cloned();
    let waiting = waiting::waiting(record, committed, cluster, packs)?;
    let system = system::render(
        cluster, platform, &patches, mirror, &charted, packs, marks, &kept, &waiting,
    );
    let workloads = workload::render(cluster, platform, charter, packs, marks);
    let model_door = model_door::render(cluster, &charted.model_door, marks);
    let models = model::render(cluster, platform, charter, mirror, packs, marks);
    let services = service::render(cluster, platform, charter, packs, marks, &kept);
    let mut tree = match (system, workloads, model_door, models, services) {
        (Ok(mut tree), Ok(workloads), Ok(model_door), Ok(models), Ok(services)) => {
            tree.files.extend(workloads.files);
            tree.files.extend(model_door.files);
            tree.files.extend(models.files);
            tree.files.extend(services.files);
            tree
        }
        (system, workloads, model_door, models, services) => {
            return Err([
                system.err(),
                workloads.err(),
                model_door.err(),
                models.err(),
                services.err(),
            ]
            .into_iter()
            .flatten()
            .flatten()
            .collect());
        }
    };
    let notes_path = RecordPath::Rebuild {
        cluster: cluster.clone(),
    };
    let before = kept(&notes_path).unwrap_or_default();
    let before = String::from_utf8_lossy(&before);
    let notes = rebuild::rebuild(
        cluster,
        platform,
        charter,
        packs,
        &tree.files,
        &|component| waiting.contains_key(component).then_some(&*before),
    )?;
    tree.files.insert(notes_path, notes.into_bytes());
    Ok(tree)
}

/// Whether the GitOps engine has an application for `serving/`: while the
/// platform has a component there, and after the last one until a removal has
/// ended, which is once the engine has deleted all of it (`Pack::leaves_first`).
/// An install that was undone takes its component and its files out in one
/// commit. An application that went with them would leave on the cluster what
/// it had applied, so it stays, with nothing to apply, for the next install.
fn serving_is_applied(
    record: &Snapshot,
    cluster: &Name,
    platform: &tenir_record::Platform,
    packs: &Index,
) -> bool {
    let serving: Vec<&str> = packs
        .packs()
        .filter(|pack| pack.tree == PackTree::Serving)
        .map(|pack| pack.name.as_str())
        .collect();
    if platform
        .components
        .iter()
        .any(|c| serving.contains(&c.pack.as_str()))
    {
        return true;
    }
    // A change's entry is named after what it does, the component and its
    // version. One that ops declined at its first step brought nothing.
    let about = |entry: &str| {
        let component = ["install-", "upgrade-", "remove-"]
            .iter()
            .find_map(|verb| entry.strip_prefix(verb));
        component.is_some_and(|rest| {
            serving
                .iter()
                .any(|pack| rest.strip_prefix(pack).is_some_and(|v| v.starts_with('-')))
        })
    };
    record
        .changelog
        .iter()
        .filter(|((of, id), entry)| {
            of == cluster && about(id.as_str()) && entry.outcome != Some(Outcome::Declined)
        })
        .max_by_key(|(_, entry)| entry.opened_at)
        .is_some_and(|((_, id), entry)| {
            !(id.as_str().starts_with("remove-") && entry.outcome == Some(Outcome::Done))
        })
}

/// The mismatches a change brings: those of `head`, less those that `base`
/// has already and that the change leaves as they were. A generated file
/// edited on main outside the gate then holds back only the changes that
/// touch it, and not the decision about it.
pub fn check_change(
    base: &Snapshot,
    head: &Snapshot,
    packs: &Index,
    marks: &dyn Marks,
) -> Vec<Mismatch> {
    let before = check(base, packs, marks);
    let head = &under_base_charters(head, base);
    let mut mismatches: Vec<Mismatch> = check_against(head, base, packs, marks)
        .into_iter()
        .filter(|m| {
            !(before
                .iter()
                .any(|b| b.path == m.path && b.message == m.message)
                && base.files.get(&m.path) == head.files.get(&m.path))
        })
        .collect();
    // What cannot be rendered cannot be checked: in such a cluster every
    // generated file the change touches is a mismatch, even when the same
    // error stood on the base already.
    for cluster in head.platforms.keys() {
        if render_with(head, base, cluster, packs, marks).is_ok() {
            continue;
        }
        let touched: BTreeSet<&String> = base
            .files
            .keys()
            .chain(head.files.keys())
            .filter(|path| base.files.get(*path) != head.files.get(*path))
            .filter(|path| match RecordPath::parse(path) {
                Ok(parsed @ (RecordPath::Generated { .. } | RecordPath::Rebuild { .. })) => {
                    parsed.cluster() == Some(cluster)
                }
                _ => false,
            })
            .collect();
        for path in touched {
            if !mismatches.iter().any(|m| &m.path == path) {
                mismatches.push(Mismatch {
                    path: path.clone(),
                    message: "cannot be checked: this release cannot render its cluster, so it is not what its sources render to".into(),
                });
            }
        }
    }
    mismatches.sort_by(|a, b| a.path.cmp(&b.path));
    mismatches
}

/// `head` with the charter `base` has for each cluster it has one for. The
/// gate renders a change with the charter that judges it: a charter value
/// that files render from changes first, by ops, and the files after it, in
/// a change of Tenir's that renders them with the new value.
fn under_base_charters(head: &Snapshot, base: &Snapshot) -> Snapshot {
    let mut judged = head.clone();
    for (cluster, charter) in &base.charters {
        judged.charters.insert(cluster.clone(), charter.clone());
    }
    judged
}

/// As `check_change`, except that a change bringing a cluster's tree back
/// to the revision where a change under way on `base` began is a revert:
/// a release renders only its own versions, so the tree is judged by being
/// that revision's, byte for byte, as `earlier` reads it. The revision comes
/// from `base`, never from the change. Two changes can be under way, one of
/// them of what only models need, and either can go back.
pub fn check_change_reverting(
    base: &Snapshot,
    head: &Snapshot,
    packs: &Index,
    marks: &dyn Marks,
    earlier: &dyn Fn(&str) -> Option<Snapshot>,
) -> Vec<Mismatch> {
    let mut mismatches = check_change(base, head, packs, marks);
    for (cluster, platform) in &base.platforms {
        let began: BTreeSet<&str> = platform
            .components
            .iter()
            .filter_map(|c| c.change.as_ref()?.from.as_deref())
            .collect();
        let prefix = format!("platform/{cluster}/");
        let tree = |snapshot: &Snapshot| -> Vec<(String, Vec<u8>)> {
            snapshot
                .files
                .iter()
                .filter(|(path, _)| path.starts_with(&prefix))
                .map(|(path, bytes)| (path.clone(), bytes.clone()))
                .collect()
        };
        let goes_back = began
            .into_iter()
            .filter_map(earlier)
            .any(|to| tree(head) == tree(&to));
        if goes_back {
            mismatches.retain(|m| !m.path.starts_with(&prefix));
        }
    }
    mismatches
}

/// The first component of `platform` at a version this release's packs do
/// not pin, as `<name> <version>`. Its files are another release's, which
/// this release keeps and cannot render.
pub fn another_release(platform: &tenir_record::Platform, packs: &Index) -> Option<String> {
    platform.components.iter().find_map(|component| {
        let pack = packs.get(component.pack.as_str())?;
        let version = system::rendering_version(component, pack);
        (version != pack.pin.version()).then(|| format!("{} {version}", component.name))
    })
}

/// An object that a step renders, as its file holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepObject {
    pub api_version: String,
    pub kind: String,
    /// Empty for a cluster-wide object, and for one rendered without a
    /// namespace, which takes the GitOps engine's application's.
    pub namespace: String,
    pub name: String,
    /// Its sync wave, as Argo CD's marks write it.
    pub wave: Option<u32>,
    /// Its pack keeps it when the component goes (`Prune=false`).
    pub kept: bool,
}

/// The objects that `step` of `component` renders in `tree`: those of each
/// file the step's `renders` names, as the renderer writes them under
/// `system/<component>/` or `serving/<component>/`. A file with no object,
/// such as Tenir's Slack files with Slack off, gives none.
pub fn step_objects(
    tree: &Generated,
    cluster: &Name,
    component: &Name,
    step: &crate::model::Step,
) -> Vec<StepObject> {
    let mut objects = Vec::new();
    for entry in &step.renders {
        let name = entry.strip_prefix("upstream/").unwrap_or(entry);
        let Ok(file) = tenir_record::layout::RelPath::new(format!("{component}/{name}")) else {
            continue;
        };
        let at = |tree| RecordPath::Generated {
            cluster: cluster.clone(),
            tree,
            file: file.clone(),
        };
        // A component's files are in one tree, the one its pack names.
        let Some(bytes) = [Tree::System, Tree::Serving]
            .into_iter()
            .find_map(|in_tree| tree.files.get(&at(in_tree)))
        else {
            continue;
        };
        let Ok(documents) = serde_saphyr::from_multiple::<Value>(&String::from_utf8_lossy(bytes))
        else {
            continue;
        };
        for document in documents.iter().filter(|d| !d.is_null()) {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            objects.push(StepObject {
                api_version: text(&document["apiVersion"]),
                kind: text(&document["kind"]),
                namespace: text(&document["metadata"]["namespace"]),
                name: text(&document["metadata"]["name"]),
                wave: document["metadata"]["annotations"][argo::SYNC_WAVE]
                    .as_str()
                    .and_then(|w| w.parse().ok()),
                kept: document["metadata"]["annotations"][argo::SYNC_OPTIONS]
                    .as_str()
                    .is_some_and(|o| o.split(',').any(|o| o.trim() == "Prune=false")),
            });
        }
    }
    objects
}

/// A component's pack checks with their templates filled in, as its files are.
pub fn checks(
    cluster: &Name,
    component: &tenir_record::platform::Component,
    pack: &crate::model::Pack,
) -> Result<Vec<crate::model::PlatformCheck>, Vec<RenderError>> {
    system::checks(cluster, component, pack, None)
}
