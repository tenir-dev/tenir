// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `system/` and `serving/`: each component's pack rendered with its
//! parameters into the tree that the pack names, with the
//! pack's own patches and the local patches applied, and the engine's marks
//! added.

use std::collections::BTreeSet;

use minijinja::value::Serde;
use minijinja::{AutoEscape, Environment, UndefinedBehavior};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::layout::{RecordPath, RelPath};
use tenir_record::model::PlacedModel;
use tenir_record::patch::{LocalPatch, PatchOp};
use tenir_record::platform::{Component, Parameter, Phase, Platform};

use tenir_record::values::{ImageRef, RegistryPath};

use super::model_door::models_namespace;
use super::waiting::Waiting;
use super::{Generated, Marks, RenderError, patch, yaml};
use crate::model::{Action, Pack, PlatformCheck, Shape, Step};
use crate::needs::{ARGO_CD, KSERVE, MODEL_DOOR};
use crate::{Index, mirror};

/// The waves of one level of needs: a pack's needs apply before it.
const WAVES_PER_LEVEL: u32 = 100;

/// One rendered file before patches and marks.
struct File {
    path: RecordPath,
    header: String,
    source: String,
    wave: u32,
    objects: Vec<Map<String, Value>>,
    /// A file an upgrade has not reached yet: its committed bytes, kept as
    /// they are. Its objects are read only to match patches.
    kept: Option<Vec<u8>>,
}

/// What the templates take from the charter and the rest of the record.
#[derive(Debug, Clone, Default)]
pub(super) struct Charted {
    /// The Secrets that hold the crews' webhook addresses, as the charter
    /// names them. The keeper reads these, the one below, and no other.
    pub webhooks: Vec<String>,
    /// The Secret with the token for the models whose files ask for a
    /// sign-in, when the charter names one.
    pub checkpoints_secret: Option<String>,
    /// Whether the charter puts Tenir in Slack, so that its Slack process
    /// and its agent run.
    pub slack: bool,
    /// The charter's console entry, so that the console and its agent run.
    pub console: Option<tenir_record::charter::Console>,
    /// The door's files and callers, from the accepted agents.
    pub door: super::door::Config,
    /// The files of the door in front of models.
    pub model_door: super::model_door::Config,
    /// The namespace of the Prometheus that reads the models' numbers and
    /// their door's.
    pub prometheus: Option<String>,
    /// The charter's `registry`, whose Secrets the keeper and its service
    /// accounts name. Without it, the Secrets of `mustReuse.registry`.
    pub registry: Option<tenir_record::charter::Registry>,
    /// Whether the GitOps engine applies `serving/`.
    pub serving: bool,
}

impl Charted {
    /// The registry's Secrets as the templates see them. `named` says that
    /// the charter named them, so that the keeper reads with its Secret and
    /// never without it.
    fn registry(&self) -> Value {
        use tenir_record::charter::RegistryUse;
        match &self.registry {
            Some(registry) => {
                let named = RegistryUse::Named(registry);
                json!({
                    "named": true,
                    "pushSecret": named.push_secret(),
                    "readSecret": named.read_secret(),
                    "pullSecret": named.pull_secret(),
                })
            }
            None => json!({
                "named": false,
                "pushSecret": RegistryUse::OLDER_PUSH_SECRET,
                "readSecret": RegistryUse::OLDER_READ_SECRET,
                "pullSecret": null,
            }),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render(
    cluster: &Name,
    platform: &Platform,
    patches: &[(&RelPath, &LocalPatch)],
    registry: Option<&RegistryPath>,
    charted: &Charted,
    packs: &Index,
    marks: &dyn Marks,
    committed: &dyn Fn(&RecordPath) -> Option<Vec<u8>>,
    waiting: &Waiting,
) -> Result<Generated, Vec<RenderError>> {
    let env = environment();
    let mut errors = Vec::new();
    let mut matched = BTreeSet::new();
    let mut generated = Generated::default();
    let on = OnPlatform::of(platform, packs);
    for component in &platform.components {
        let at = format!(
            "platform/{cluster}/platform.yaml: components.{}",
            component.name
        );
        let Some(pack) = packs.get(component.pack.as_str()) else {
            errors.push(RenderError::new(
                at,
                format!(
                    "names pack {}, which this release does not carry",
                    component.pack
                ),
            ));
            continue;
        };
        let its_patches = || {
            patches.iter().enumerate().filter_map(|(i, (_, local))| {
                let target = local.target()?;
                (target.component == component.name.as_str()).then_some(i)
            })
        };
        if let Some(files) = waiting.get(&component.name) {
            generated.files.extend(files.clone());
            // Its patches are in its committed bytes.
            matched.extend(its_patches());
            continue;
        }
        if pack.leaves_first(component) {
            // Its patches have no object left to change.
            matched.extend(its_patches());
            // It has no file to render, whatever its version is: a release
            // that pins another ends its removal all the same.
            if component.version != pack.pin.version() {
                continue;
            }
        }
        let mut files = match component_files(
            &env, cluster, component, pack, registry, charted, &on, packs, committed,
        ) {
            Ok(files) => files,
            Err(found) => {
                errors.extend(found.into_iter().map(|e| RenderError {
                    at: if e.at.is_empty() { at.clone() } else { e.at },
                    message: e.message,
                }));
                continue;
            }
        };
        if let Some(other) = &pack.rolls_with
            && let Some(release) = rolled_for(platform, packs, other)
        {
            for object in files
                .iter_mut()
                .filter(|f| f.kept.is_none())
                .flat_map(|f| f.objects.iter_mut())
            {
                mark_rolled(object, &format!("{other} {release}"));
            }
        }
        for (i, (file, local)) in patches.iter().enumerate() {
            let Some(target) = local.target() else {
                continue;
            };
            if target.component != component.name.as_str() {
                continue;
            }
            let at = format!("platform/{cluster}/patches/{file}");
            let targets = |o: &Map<String, Value>| {
                name_of(o) == Some(target.name)
                    && target.kind.is_none_or(|kind| kind_of(o) == Some(kind))
            };
            // A patch in a file the upgrade keeps is in its committed bytes.
            if files
                .iter()
                .filter(|f| f.kept.is_some())
                .flat_map(|f| f.objects.iter())
                .any(targets)
            {
                matched.insert(i);
                continue;
            }
            let mut hits: Vec<&mut Map<String, Value>> = files
                .iter_mut()
                .filter(|f| f.kept.is_none())
                .flat_map(|f| f.objects.iter_mut())
                .filter(|o| {
                    name_of(o) == Some(target.name)
                        && target.kind.is_none_or(|kind| kind_of(o) == Some(kind))
                })
                .collect();
            match hits.as_mut_slice() {
                [] => {}
                [object] => {
                    matched.insert(i);
                    if let Err(message) = patch::apply(object, &local.patch) {
                        errors.push(RenderError::new(at, message));
                    }
                }
                more => {
                    matched.insert(i);
                    let kinds: BTreeSet<&str> = more.iter().filter_map(|o| kind_of(o)).collect();
                    errors.push(RenderError::new(
                        at,
                        format!(
                            "target {} matches {} objects ({}): name the kind, as {}/<kind>/{}",
                            local.target,
                            more.len(),
                            kinds.into_iter().collect::<Vec<_>>().join(", "),
                            target.component,
                            target.name
                        ),
                    ));
                }
            }
        }
        // A step that runs again leaves its Jobs out, after the patches have
        // matched them, so that the GitOps engine deletes the ones that ran:
        // a Job whose manifest stays the same never runs again. The commit
        // that clears `rerun` brings them back as they were.
        let rerun = rerun_files(cluster, component, pack);
        for file in files
            .iter_mut()
            .filter(|f| f.kept.is_none() && rerun.contains(&f.path))
        {
            file.objects.retain(|o| kind_of(o) != Some("Job"));
        }
        files.retain(|f| f.kept.is_some() || !rerun.contains(&f.path) || !f.objects.is_empty());
        for mut file in files {
            if let Some(bytes) = file.kept.take() {
                generated.files.insert(file.path, bytes);
                continue;
            }
            for object in &mut file.objects {
                if on.defined.contains(&defined_kind(object)) {
                    marks.mark_defined_later(object);
                }
                marks.mark(object, file.wave);
            }
            match yaml::emit(&file.header, &file.objects) {
                Ok(bytes) => {
                    generated.files.insert(file.path, bytes);
                }
                Err(message) => errors.push(RenderError::new(file.source, message)),
            }
        }
    }
    for (i, (file, local)) in patches.iter().enumerate() {
        if !matched.contains(&i) {
            errors.push(RenderError::new(
                format!("platform/{cluster}/patches/{file}"),
                format!("target {} matches no generated object", local.target),
            ));
        }
    }
    if errors.is_empty() {
        Ok(generated)
    } else {
        Err(errors)
    }
}

/// Renders the files of one component's steps. An error with an empty `at`
/// is about the component's entry in the platform file.
#[allow(clippy::too_many_arguments)]
fn component_files(
    env: &Environment<'_>,
    cluster: &Name,
    component: &Component,
    pack: &Pack,
    registry: Option<&RegistryPath>,
    charted: &Charted,
    on: &OnPlatform<'_>,
    packs: &Index,
    committed: &dyn Fn(&RecordPath) -> Option<Vec<u8>>,
) -> Result<Vec<File>, Vec<RenderError>> {
    let version = rendering_version(component, pack);
    if version != pack.pin.version() {
        return Err(vec![RenderError::new(
            "",
            format!(
                "is at {version}, and this release's {} pack pins {}",
                pack.name,
                pack.pin.version()
            ),
        )]);
    }
    let (steps, keep) =
        steps(component, pack).map_err(|message| vec![RenderError::new("", message)])?;
    let context = minijinja::Value::from(Serde(context(
        cluster, component, pack, version, registry, charted, on,
    )?));
    let level = level(pack, packs, &on.packs, 0);
    let header = format!(
        "{}Change platform.yaml, or add a patch, instead of this file.\n",
        generated_by(pack.name.as_str(), version)
    );
    let mut errors = Vec::new();
    let mut files: Vec<File> = Vec::new();
    for (position, step) in steps {
        for entry in &step.renders {
            let (source, name) = match entry.strip_prefix("upstream/") {
                Some(name) => (entry.clone(), name),
                None => (format!("templates/{entry}"), entry.as_str()),
            };
            let source_path = format!("packs/{}/{source}", pack.name);
            let path = match RelPath::new(format!("{}/{name}", component.name)) {
                Ok(file) => RecordPath::Generated {
                    cluster: cluster.clone(),
                    tree: pack.tree.into(),
                    file,
                },
                Err(reason) => {
                    errors.push(RenderError::new(source_path, reason));
                    continue;
                }
            };
            if files.iter().any(|f| f.path == path) {
                continue;
            }
            if keep.contains(name) {
                if let Some(bytes) = committed(&path) {
                    let objects =
                        yaml::documents(&String::from_utf8_lossy(&bytes)).unwrap_or_default();
                    files.push(File {
                        path,
                        header: String::new(),
                        source: source_path,
                        wave: 0,
                        objects,
                        kept: Some(bytes),
                    });
                }
                continue;
            }
            let read = if source.starts_with("upstream/") {
                packs.upstream(pack.name.as_str(), &source).cloned()
            } else {
                packs.file(pack.name.as_str(), &source).map(|text| {
                    let text = env.render_named_str(&source_path, text, context.clone());
                    yaml::documents(&text.map_err(|e| e.to_string())?)
                })
            };
            let Some(read) = read else {
                errors.push(RenderError::new(source_path, "is missing"));
                continue;
            };
            let mut objects = match read {
                Ok(objects) => objects,
                Err(message) => {
                    errors.push(RenderError::new(source_path, message));
                    continue;
                }
            };
            if let Some(namespace) = &step.namespace {
                match env.render_str(namespace, context.clone()) {
                    Ok(namespace) => default_namespace(&mut objects, &namespace),
                    Err(e) => {
                        errors.push(RenderError::new(
                            format!("packs/{}/pack.yaml: steps", pack.name),
                            format!("{}.namespace: {e}", step.id),
                        ));
                        continue;
                    }
                }
            }
            for object in &mut objects {
                pin_images(object, pack, registry);
            }
            files.push(File {
                path,
                header: header.clone(),
                source: source_path,
                wave: level * WAVES_PER_LEVEL + position,
                objects,
                kept: None,
            });
        }
    }
    // While a change is under way, the files may not hold the object yet: an
    // install renders its steps so far, and an upgrade keeps some files at
    // their committed bytes. With none, every install step is rendered.
    let whole = component.change.is_none();
    for (i, change) in pack.patches.iter().enumerate() {
        let at = format!("packs/{}/pack.yaml", pack.name);
        let Some((kind, name)) = change.target() else {
            continue;
        };
        let is_target =
            |o: &Map<String, Value>| kind_of(o) == Some(kind) && name_of(o) == Some(name);
        // A file the upgrade keeps holds the patch in its committed bytes.
        if files
            .iter()
            .filter(|f| f.kept.is_some())
            .flat_map(|f| f.objects.iter())
            .any(is_target)
        {
            continue;
        }
        let ops = change
            .patch
            .iter()
            .map(|op| {
                let value = op
                    .value
                    .as_ref()
                    .map(|value| templated(env, value, &context))
                    .transpose()?;
                Ok(PatchOp {
                    value,
                    ..op.clone()
                })
            })
            .collect::<Result<Vec<_>, String>>();
        let ops = match ops {
            Ok(ops) => ops,
            Err(message) => {
                errors.push(RenderError::new(at, format!("patches[{i}]: {message}")));
                continue;
            }
        };
        let mut hits: Vec<&mut Map<String, Value>> = files
            .iter_mut()
            .filter(|f| f.kept.is_none())
            .flat_map(|f| f.objects.iter_mut())
            .filter(|o| is_target(o))
            .collect();
        match hits.as_mut_slice() {
            [object] => {
                if let Err(message) = patch::apply(object, &ops) {
                    errors.push(RenderError::new(at, format!("patches[{i}]: {message}")));
                }
            }
            [] if !whole => {}
            [] => errors.push(RenderError::new(
                at,
                format!(
                    "patches[{i}]: target {} matches no object the pack renders",
                    change.target
                ),
            )),
            hits => errors.push(RenderError::new(
                at,
                format!(
                    "patches[{i}]: target {} matches {} objects the pack renders, not one",
                    change.target,
                    hits.len()
                ),
            )),
        }
    }
    if errors.is_empty() {
        Ok(files)
    } else {
        Err(errors)
    }
}

/// The files of the step under way while it runs again, whose Jobs the tree
/// leaves out. Empty when no step of the component runs again.
fn rerun_files(cluster: &Name, component: &Component, pack: &Pack) -> BTreeSet<RecordPath> {
    if !component.change.as_ref().is_some_and(|c| c.rerun) {
        return BTreeSet::new();
    }
    let Ok((steps, _)) = steps(component, pack) else {
        return BTreeSet::new();
    };
    let Some((_, under_way)) = steps.last() else {
        return BTreeSet::new();
    };
    under_way
        .renders
        .iter()
        .filter_map(|entry| {
            let name = entry.strip_prefix("upstream/").unwrap_or(entry);
            let file = RelPath::new(format!("{}/{name}", component.name)).ok()?;
            Some(RecordPath::Generated {
                cluster: cluster.clone(),
                tree: pack.tree.into(),
                file,
            })
        })
        .collect()
}

/// A pack patch's value, each text in it rendered as a template.
fn templated(
    env: &Environment<'_>,
    value: &Value,
    context: &minijinja::Value,
) -> Result<Value, String> {
    Ok(match value {
        Value::String(text) => Value::String(
            env.render_str(text, context.clone())
                .map_err(|e| e.to_string())?,
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| templated(env, item, context))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(key, item)| Ok((key.clone(), templated(env, item, context)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => other.clone(),
    })
}

/// How every file of a component begins: the pack and the version it was
/// rendered from.
pub(super) fn generated_by(pack: &str, version: &str) -> String {
    format!("# Generated by Tenir from the {pack} pack at {version}. ")
}

/// The version a component renders at: an upgrade's target, except at a
/// step that the release it moves from renders.
pub(crate) fn rendering_version<'c>(component: &'c Component, pack: &Pack) -> &'c str {
    match &component.change {
        Some(change) if change.phase == Phase::Upgrade => {
            let by_current = pack
                .upgrade_steps(&component.version)
                .iter()
                .any(|s| s.id == change.step && s.by_current);
            if by_current {
                component.version.as_str()
            } else {
                change.target.as_deref().unwrap_or(&component.version)
            }
        }
        _ => component.version.as_str(),
    }
}

/// What a component's templates and waves take from the rest of its
/// platform. Its default is no platform: nothing installed, nothing built.
#[derive(Default)]
pub(super) struct OnPlatform<'a> {
    /// The packs of the components whose install is done (`installed`).
    installed: Vec<&'a str>,
    /// Whether the cluster can serve a model ([`serves_models`]).
    serves_models: bool,
    /// Whether the GitOps engine has an application for services
    /// ([`applies_services`]).
    serves_services: bool,
    /// Whether the cluster serves models or services, and has no task and no
    /// agent placed, so that nothing is rendered for `tenir-apps`.
    nothing_for_apps: bool,
    /// The packs of every component on the platform, installed or not.
    packs: BTreeSet<&'a str>,
    /// While the cluster is empty or its first build is under way: the
    /// platform holds nothing beyond Argo CD and Tenir as `tenir install`
    /// applied them, or has `build`.
    building: bool,
    /// The kinds, `<group>/<kind>`, that the Jobs of the platform's packs
    /// define, so that an object of one can come before its definition.
    defined: BTreeSet<String>,
    /// The keeper's namespace, for a pack that lets the keeper alone in.
    keeper: &'a str,
    /// The platform's models, for the pack that reads their numbers.
    models: &'a [PlacedModel],
}

impl<'a> OnPlatform<'a> {
    pub(super) fn of(platform: &'a Platform, packs: &'a Index) -> Self {
        let on: BTreeSet<&str> = platform
            .components
            .iter()
            .map(|c| c.pack.as_str())
            .collect();
        let defined = on
            .iter()
            .filter_map(|pack| packs.get(pack))
            .flat_map(|pack| pack.defines.iter().cloned())
            .collect();
        Self {
            installed: installed(platform, packs),
            serves_models: serves_models(platform, packs),
            serves_services: applies_services(platform),
            nothing_for_apps: (serves_models(platform, packs) || applies_services(platform))
                && platform.workloads.is_empty()
                && platform.agents.is_empty(),
            packs: on,
            building: platform.build.is_some() || tenir_charter::build::empty(Some(platform)),
            defined,
            keeper: keeper_namespace(platform, packs),
            models: &platform.models,
        }
    }

    /// The platform's models as a template reads them: the namespaces of their
    /// teams, each once, and every model's namespace, name and the name that
    /// callers send.
    fn models(&self) -> Value {
        let namespaces: BTreeSet<String> = self
            .models
            .iter()
            .map(|model| models_namespace(&model.team))
            .collect();
        let served: Vec<Value> = self
            .models
            .iter()
            .map(|model| {
                json!({
                    "namespace": models_namespace(&model.team),
                    "name": model.name.as_str(),
                    "servedName": model.served_name.as_str(),
                })
            })
            .collect();
        json!({ "namespaces": namespaces, "served": served })
    }
}

/// Where Tenir runs: its component's `namespace`, or its pack's own.
pub(super) fn keeper_namespace<'a>(platform: &'a Platform, packs: &'a Index) -> &'a str {
    let written = platform
        .components
        .iter()
        .find(|c| c.pack.as_str() == "tenir")
        .and_then(|c| match c.parameters.get("namespace") {
            Some(Parameter::Text(text)) => Some(text.as_str()),
            _ => None,
        });
    let own = || {
        packs
            .get("tenir")?
            .parameters
            .iter()
            .find(|p| p.name == "namespace")?
            .default
            .as_deref()
    };
    written.or_else(own).unwrap_or("tenir-system")
}

/// An object's kind as a pack's `defines` names it: `<group>/<kind>`, the
/// group of its `apiVersion` without the version.
fn defined_kind(object: &Map<String, Value>) -> String {
    let group = object
        .get("apiVersion")
        .and_then(Value::as_str)
        .and_then(|v| v.rsplit_once('/'))
        .map_or("", |(group, _)| group);
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("{group}/{kind}")
}

/// The packs of the platform's components whose install is done, for a
/// template whose objects need what such a component provides, such as the
/// keeper's certificate from Agent Substrate. A component that an upgrade or
/// a removal moves is installed until it leaves the platform, or until its
/// removal has taken its files.
fn installed<'a>(platform: &'a Platform, packs: &Index) -> Vec<&'a str> {
    platform
        .components
        .iter()
        .filter(|c| {
            c.change
                .as_ref()
                .is_none_or(|change| change.phase != Phase::Install)
                && !packs
                    .get(c.pack.as_str())
                    .is_some_and(|pack| pack.leaves_first(c))
        })
        .map(|c| c.pack.as_str())
        .collect()
}

/// Whether the platform can hold a model, so that Argo CD has the models'
/// project and application and the keeper may read their kinds. Tenir's own
/// KServe says so once it is installed. A KServe that the cluster had is no
/// component, so there the door in front of models says it, from its install
/// on: the check of that install reads what the application brings.
fn serves_models(platform: &Platform, packs: &Index) -> bool {
    installed(platform, packs).contains(&KSERVE)
        || platform
            .components
            .iter()
            .any(|c| c.pack.as_str() == MODEL_DOOR)
}

/// The parameter of the pack `argo-cd` that says that the charter allows
/// services, and the templates that the renderer reads it for.
pub(super) const SERVICES_PARAMETER: &str = "services";
pub(super) const SERVICES_RENDERS: [&str; 2] = ["projects.yaml", "applications.yaml"];

/// Whether Argo CD has the project and the application of services: while the
/// charter allows them, which Argo CD's component says, or one is placed. If
/// they went with the last service, one commit would take its files and the
/// application that prunes them, and its copies would go on running.
fn applies_services(platform: &Platform) -> bool {
    !platform.services.is_empty()
        || platform.components.iter().any(|c| {
            c.pack.as_str() == ARGO_CD
                && c.parameters.get(SERVICES_PARAMETER) == Some(&Parameter::Flag(true))
        })
}

/// The release that `other`'s upgrades last rolled pods for: the version it
/// is at, or, while an upgrade has not reached its step that rolls pools,
/// the version it moves from.
fn rolled_for(platform: &Platform, packs: &Index, other: &str) -> Option<String> {
    let component = platform
        .components
        .iter()
        .find(|c| c.pack.as_str() == other)?;
    let Some(change) = component
        .change
        .as_ref()
        .filter(|c| c.phase == Phase::Upgrade)
    else {
        return Some(component.version.clone());
    };
    let target = change
        .target
        .clone()
        .unwrap_or_else(|| component.version.clone());
    let Some(pack) = packs.get(other) else {
        return Some(target);
    };
    let steps = pack.upgrade_steps(&component.version);
    let at = steps.iter().position(|s| s.id == change.step);
    let rolls = steps
        .iter()
        .position(|s| s.action == Some(Action::RollPools));
    Some(match (at, rolls) {
        (Some(at), Some(rolls)) if at < rolls => component.version.clone(),
        _ => target,
    })
}

/// Puts the release on a pod template's annotations, so that a new one
/// rolls the pods. A WorkerPool's template holds its annotations itself, and
/// a Deployment's pod template holds them in its metadata.
fn mark_rolled(object: &mut Map<String, Value>, release: &str) {
    let pool = kind_of(object) == Some("WorkerPool");
    let Some(Value::Object(spec)) = object.get_mut("spec") else {
        return;
    };
    let Some(Value::Object(template)) = spec.get_mut("template") else {
        return;
    };
    let holder = if pool {
        template
    } else {
        let Value::Object(metadata) = template.entry("metadata").or_insert_with(|| json!({}))
        else {
            return;
        };
        metadata
    };
    if let Value::Object(annotations) = holder.entry("annotations").or_insert_with(|| json!({})) {
        annotations.insert("tenir.dev/rolled-for".into(), json!(release));
    }
}

/// Kinds that no namespace holds. A step's namespace goes on the others.
const CLUSTER_KINDS: &[&str] = &[
    "APIService",
    "CertificateSigningRequest",
    "ClusterIssuer",
    "ClusterRole",
    "ClusterRoleBinding",
    "ClusterStorageContainer",
    "ClusterTrustBundle",
    "CSIDriver",
    "CustomResourceDefinition",
    "FlowSchema",
    "IngressClass",
    "MutatingWebhookConfiguration",
    "Namespace",
    "PersistentVolume",
    "PriorityClass",
    "PriorityLevelConfiguration",
    "RuntimeClass",
    "StorageClass",
    "ValidatingAdmissionPolicy",
    "ValidatingAdmissionPolicyBinding",
    "ValidatingWebhookConfiguration",
];

fn default_namespace(objects: &mut [Map<String, Value>], namespace: &str) {
    for object in objects {
        if kind_of(object).is_some_and(|kind| CLUSTER_KINDS.contains(&kind)) {
            continue;
        }
        if let Some(Value::Object(metadata)) = object.get_mut("metadata") {
            metadata
                .entry("namespace")
                .or_insert_with(|| Value::String(namespace.to_owned()));
        }
    }
}

/// Points every text that names a pack image by its tag alone, as upstream
/// manifests do, at the pinned image, or at its copy in the charter's mirror:
/// an `image` field, an argument such as `--solver-image=<image>`, or JSON
/// inside a ConfigMap.
fn pin_images(object: &mut Map<String, Value>, pack: &Pack, registry: Option<&RegistryPath>) {
    let images: Vec<PinnedImage> = pack
        .images
        .values()
        .map(|image| PinnedImage::new(image, registry))
        .collect();
    pin_members(object, &images);
}

fn pin_members(members: &mut Map<String, Value>, images: &[PinnedImage]) {
    for (key, value) in members.iter_mut() {
        // A field that is an image and nothing else may leave the tag out.
        if key == "image"
            && let Value::String(text) = value
            && let Some(image) = images.iter().find(|i| i.untagged.contains(text))
        {
            text.clone_from(&image.pulled);
            continue;
        }
        pin_value(value, images);
    }
}

fn pin_value(value: &mut Value, images: &[PinnedImage]) {
    match value {
        Value::String(text) => {
            for image in images {
                if let Some(pinned) = image.pin(text) {
                    *text = pinned;
                }
            }
        }
        Value::Object(members) => pin_members(members, images),
        Value::Array(items) => items.iter_mut().for_each(|item| pin_value(item, images)),
        _ => {}
    }
}

/// A pack image, by the ways a manifest may name it.
struct PinnedImage {
    /// How the cluster pulls it.
    pulled: String,
    /// What a text may hold among others: `<name>:<tag>`, or, for an image
    /// pinned without a tag, `<name>@<digest>`. A name on Docker Hub also
    /// goes without its registry.
    mentions: Vec<String>,
    /// The digest a mention may give after its tag already.
    digest: String,
    /// The names alone, of an image pinned without a tag.
    untagged: Vec<String>,
}

impl PinnedImage {
    fn new(image: &ImageRef, registry: Option<&RegistryPath>) -> Self {
        let mut names = vec![image.name().to_owned()];
        if let Some(short) = image.name().strip_prefix("docker.io/") {
            names.push(short.to_owned());
            names.extend(short.strip_prefix("library/").map(str::to_owned));
        }
        let digest = image
            .digest()
            .map(|digest| format!("@{digest}"))
            .unwrap_or_default();
        let after = match image.tag() {
            Some(tag) => format!(":{tag}"),
            None => digest.clone(),
        };
        Self {
            pulled: mirror::pulled(image, registry),
            mentions: names.iter().map(|name| format!("{name}{after}")).collect(),
            digest,
            untagged: if image.tag().is_none() {
                names
            } else {
                Vec::new()
            },
        }
    }

    /// The text with every mention of the image pinned, or `None` when it has
    /// none. A mention stands alone: a longer name that ends with this one, a
    /// longer tag that starts with this one, and the same tag at another
    /// digest are other images.
    fn pin(&self, text: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        let mut before = None;
        while let Some((at, mention)) = self
            .mentions
            .iter()
            .filter_map(|mention| rest.find(mention.as_str()).map(|at| (at, mention)))
            .min_by_key(|(at, _)| *at)
        {
            let mut end = at + mention.len();
            if rest[end..].starts_with(&self.digest) {
                end += self.digest.len();
            }
            let starts = !rest[..at]
                .chars()
                .next_back()
                .or(before)
                .is_some_and(|c| c.is_ascii_alphanumeric() || "._-/:@".contains(c));
            let ends = !rest[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "._-@/".contains(c));
            out.push_str(&rest[..at]);
            if starts && ends {
                out.push_str(&self.pulled);
            } else {
                out.push_str(&rest[at..end]);
            }
            before = rest[..end].chars().next_back();
            rest = &rest[end..];
        }
        out.push_str(rest);
        (out != text).then_some(out)
    }
}

/// The steps whose files exist, with each step's position in the build.
/// Without a change, every install step. During an install, the install
/// steps up to the one under way. During an upgrade, every install step: the
/// pack knows only its own version, so every file is at the target. During
/// a removal, the install steps and the removal's steps up to the one under
/// way, so that a removal Job still has its account; or that phase's alone,
/// for a component whose files go first (`Pack::leaves_first`).
/// The steps whose templates a component renders, numbered for their sync
/// waves, and the templates an upgrade keeps as committed.
type StepsAndKept<'p> = (Vec<(u32, &'p Step)>, BTreeSet<String>);

fn steps<'p>(component: &Component, pack: &'p Pack) -> Result<StepsAndKept<'p>, String> {
    let numbered = |steps: &[&'p Step], from: usize| -> Vec<(u32, &'p Step)> {
        steps
            .iter()
            .enumerate()
            .map(|(i, s)| (u32::try_from(from + i).unwrap_or(u32::MAX), *s))
            .collect()
    };
    let install_steps: Vec<&'p Step> = pack.steps.install.iter().collect();
    let install = numbered(&install_steps, 0);
    let Some(change) = &component.change else {
        return Ok((install, BTreeSet::new()));
    };
    let (phase, steps): (&str, Vec<&'p Step>) = match change.phase {
        Phase::Install => ("install", install_steps.clone()),
        Phase::Upgrade => ("upgrade", pack.upgrade_steps(&component.version)),
        Phase::Remove => ("remove", pack.steps.remove.iter().collect()),
    };
    let Some(end) = steps.iter().position(|s| s.id == change.step) else {
        return Err(format!(
            "change.step: {} is not one of the {} pack's {phase} steps",
            change.step, pack.name
        ));
    };
    Ok(match change.phase {
        Phase::Install => (numbered(&steps[..=end], 0), BTreeSet::new()),
        // An upgrade moves each file at the step that renders it. Until
        // then the file stays as it was committed, since a release renders
        // only its own versions. A file no upgrade step names moves at the
        // first, and an upgrade step's own files join at that step.
        Phase::Upgrade => {
            let reached = |template: &str| {
                steps
                    .iter()
                    .position(|s| s.renders.iter().any(|r| r == template))
                    .is_none_or(|at| at <= end)
            };
            let keep = install_steps
                .iter()
                .flat_map(|s| s.renders.iter())
                .filter(|t| !reached(t))
                .map(|t| t.strip_prefix("upstream/").unwrap_or(t).to_owned())
                .collect();
            let mut all = install;
            all.extend(numbered(&steps[..=end], pack.steps.install.len()));
            (all, keep)
        }
        Phase::Remove => {
            let mut all = if pack.leaves_first(component) {
                Vec::new()
            } else {
                install
            };
            all.extend(numbered(&steps[..=end], pack.steps.install.len()));
            (all, BTreeSet::new())
        }
    })
}

/// What a template sees: the cluster, the component, the pack's images,
/// pulled from the charter's mirror when it names one, and the
/// parameters, the pack's defaults overlaid with the platform file's values.
/// `charted` is what the templates take from the charter, and `on` what they
/// take from the rest of the platform.
fn context(
    cluster: &Name,
    component: &Component,
    pack: &Pack,
    version: &str,
    registry: Option<&RegistryPath>,
    charted: &Charted,
    on: &OnPlatform<'_>,
) -> Result<Value, Vec<RenderError>> {
    let mut params = Map::new();
    for parameter in &pack.parameters {
        if parameter.shape.is_some_and(Shape::is_map) {
            params.insert(parameter.name.clone(), Value::Object(Map::new()));
        } else if let Some(default) = &parameter.default {
            params.insert(parameter.name.clone(), Value::String(default.clone()));
        }
    }
    let mut errors = Vec::new();
    for (name, value) in &component.parameters {
        let Some(declared) = pack.parameters.iter().find(|p| &p.name == name) else {
            errors.push(RenderError::new(
                "",
                format!(
                    "parameters.{name}: is not one of the {} pack's parameters",
                    pack.name
                ),
            ));
            continue;
        };
        // A map stands only where the pack takes one, and a template writes
        // it key by key: anywhere else it would write a YAML mapping. Each
        // shape's own rule holds too, so that no parameter names an
        // installer setting or a Secret that the pack does not mean.
        let shape = declared.shape;
        let refuse = |why: String| RenderError::new("", format!("parameters.{name}{why}"));
        let value = match (shape, value) {
            (Some(shape), Parameter::Map(entries)) if shape.is_map() => {
                let mut map = Map::new();
                let mut wrong = false;
                for (key, text) in entries {
                    let key_ok = match shape {
                        Shape::StorageSettings => tenir_record::values::is_storage_setting(key),
                        _ => tenir_record::values::is_environment_name(key),
                    };
                    let named = match shape {
                        Shape::Environment if key_ok => {
                            tenir_record::values::plugin_variable_problem(key)
                        }
                        _ => None,
                    };
                    if !key_ok {
                        errors.push(refuse(format!(
                            ".{key}: is not {}",
                            match shape {
                                Shape::StorageSettings => "one of Agent Substrate's storage settings, storage.<name> or gcp.projectID",
                                _ => "an environment variable's name",
                            }
                        )));
                        wrong = true;
                    } else if let Some(problem) = named {
                        errors.push(refuse(format!(".{key}: {problem}")));
                        wrong = true;
                    } else if !tenir_record::values::is_plain_quoted(text) {
                        errors.push(refuse(format!(
                            ".{key}: holds a line break or a character YAML reads as its own, which a parameter may not"
                        )));
                        wrong = true;
                    }
                    map.insert(key.clone(), Value::String(text.clone()));
                }
                if wrong {
                    continue;
                }
                Value::Object(map)
            }
            (Some(shape), _) if shape.is_map() => {
                errors.push(refuse(format!(": is a map in the {} pack", pack.name)));
                continue;
            }
            (_, Parameter::Map(_)) => {
                errors.push(refuse(format!(": is not a map in the {} pack", pack.name)));
                continue;
            }
            (Some(Shape::Name), Parameter::Text(text))
                if !text.is_empty() && tenir_record::Name::new(text.as_str()).is_err() =>
            {
                errors.push(refuse(format!(": {text:?} is not a name")));
                continue;
            }
            (Some(Shape::Name), Parameter::Flag(_) | Parameter::Number(_)) => {
                errors.push(refuse(": is not a name".to_owned()));
                continue;
            }
            (_, Parameter::Flag(flag)) => json!(flag),
            (_, Parameter::Number(number)) => json!(number),
            // No value writes YAML: a line break would let it write lines of
            // its own, and YAML's own characters would let it be more than
            // the value a template writes it as.
            (_, Parameter::Text(text)) if !plain(text) => {
                errors.push(refuse(
                    ": holds a line break or a character YAML reads as its own, which a parameter may not"
                        .to_owned(),
                ));
                continue;
            }
            (_, Parameter::Text(text)) => json!(text),
        };
        params.insert(name.clone(), value);
    }
    for parameter in &pack.parameters {
        if !params.contains_key(&parameter.name) {
            errors.push(RenderError::new(
                "",
                format!(
                    "parameters.{}: has no value, and the {} pack gives it no default",
                    parameter.name, pack.name
                ),
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let images: Map<String, Value> = pack
        .images
        .iter()
        .map(|(name, image)| (name.clone(), Value::String(mirror::pulled(image, registry))))
        .collect();
    Ok(json!({
        "cluster": cluster.as_str(),
        "component": {
            "name": component.name.as_str(),
            "pack": pack.name.as_str(),
            "version": version,
        },
        "images": images,
        "params": params,
        "installed": on.installed,
        "servesModels": on.serves_models,
        "servesServices": on.serves_services,
        "nothingForApps": on.nothing_for_apps,
        "building": on.building,
        "keeperNamespace": on.keeper,
        "models": on.models(),
        "webhooks": charted.webhooks,
        "checkpointsSecret": charted.checkpoints_secret,
        "slack": charted.slack,
        "console": charted.console.as_ref().map(|c| json!({
            "address": c.address.origin(),
            "actForPeople": c.act_for_people,
        })),
        "door": {
            "files": charted.door.files,
            "callers": charted.door.callers,
            "relay": charted.door.relay,
            "relayImage": charted.door.relay_image,
            "keeper": charted.door.keeper,
            "stop": super::door::stop_command(),
            "stopGrace": super::door::STOP_GRACE_SECONDS,
        },
        "modelDoor": {
            "files": charted.model_door.files,
            "digest": charted.model_door.digest,
            "relay": charted.model_door.relay,
            "relayImage": charted.model_door.relay_image,
            "keeper": charted.model_door.keeper,
            "prometheus": charted.prometheus,
            "stop": super::door::stop_command_within(super::model_door::STOP_MOST_SECONDS),
            "stopGrace": super::model_door::STOP_GRACE_SECONDS,
            "workloads": charted.model_door.workloads,
        },
        "registry": charted.registry(),
        "serving": charted.serving,
    }))
}

/// A component's pack checks, filled in as its templates are.
pub(super) fn checks(
    cluster: &Name,
    component: &Component,
    pack: &Pack,
    registry: Option<&RegistryPath>,
) -> Result<Vec<PlatformCheck>, Vec<RenderError>> {
    let context = minijinja::Value::from(Serde(context(
        cluster,
        component,
        pack,
        pack.pin.version(),
        registry,
        &Charted::default(),
        &OnPlatform::default(),
    )?));
    let env = environment();
    let invalid = |e: serde_json::Error| vec![RenderError::new("checks", e.to_string())];
    let mut value = serde_json::to_value(&pack.checks).map_err(invalid)?;
    let mut errors = Vec::new();
    fill(&env, &context, &mut value, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    serde_json::from_value(value).map_err(invalid)
}

fn fill(
    env: &Environment<'_>,
    context: &minijinja::Value,
    value: &mut Value,
    errors: &mut Vec<RenderError>,
) {
    match value {
        Value::String(text) if text.contains("{{") => match env.render_str(text, context) {
            Ok(filled) => *text = filled,
            Err(e) => errors.push(RenderError::new("checks", format!("{text}: {e}"))),
        },
        Value::Array(items) => items.iter_mut().for_each(|v| fill(env, context, v, errors)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|v| fill(env, context, v, errors)),
        _ => {}
    }
}

/// How many levels of needs are below a pack, counting a pack it comes
/// after when the platform has it, among the packs `on` the platform.
pub(super) fn level(pack: &Pack, packs: &Index, on: &BTreeSet<&str>, depth: u32) -> u32 {
    if depth > 16 {
        return depth;
    }
    pack.pin
        .needs
        .keys()
        .chain(
            pack.after
                .iter()
                .filter(|after| on.contains(after.as_str())),
        )
        .filter_map(|needed| packs.get(needed.as_str()))
        .map(|needed| 1 + level(needed, packs, on, depth + 1))
        .max()
        .unwrap_or(0)
}

/// The templates' environment. Besides minijinja's built-in filters,
/// `sha256` gives a text's hex digest, so that an object can change when
/// something it reads changes, such as a Job when its settings do.
fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    env.add_filter("sha256", |text: String| -> String {
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    });
    env
}

/// Whether a parameter's value can stand in YAML as it is, as a value and
/// nothing more: see [`tenir_record::values::is_plain`].
fn plain(text: &str) -> bool {
    tenir_record::values::is_plain(text)
}

fn name_of(object: &Map<String, Value>) -> Option<&str> {
    object.get("metadata")?.get("name")?.as_str()
}

fn kind_of(object: &Map<String, Value>) -> Option<&str> {
    object.get("kind")?.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

    fn pinned(image: &str, mirror: Option<&str>, value: Value) -> Value {
        let pack: Pack = tenir_record::from_yaml(&format!(
            "kind: Pack\nname: fake\npin: {{ release: v1 }}\nimages: {{ one: \"{image}@{DIGEST}\" }}\n"
        ))
        .expect("a pack");
        let mirror = mirror.map(|path| RegistryPath::parse(path).expect("a registry"));
        let Value::Object(mut object) = value else {
            unreachable!()
        };
        pin_images(&mut object, &pack, mirror.as_ref());
        Value::Object(object)
    }

    #[test]
    fn an_image_is_pinned_wherever_a_text_names_it() {
        let one = "quay.io/acme/one:v1.2";
        let settings =
            |image: &str| format!("{{\n  \"image\" : \"{image}\",\n  \"cpu\": \"1\"\n}}");
        let object = |image: &str| {
            json!({
                "image": image,
                "args": ["--v=2", format!("--solver-image={image}"), image],
                "data": { "settings": settings(image), "two": format!("{image},{image} {image}") },
            })
        };
        let whole = format!("{one}@{DIGEST}");
        assert_eq!(pinned(one, None, object(one)), object(&whole));
        assert_eq!(
            pinned(one, None, object(&whole)),
            object(&whole),
            "a text that gives the digest already stays"
        );
        let copy = format!("mirror.test/tenir/one:v1.2@{DIGEST}");
        for found in [one, &whole] {
            assert_eq!(
                pinned(one, Some("mirror.test/tenir"), object(found)),
                object(&copy)
            );
        }
    }

    #[test]
    fn another_image_is_left_alone() {
        let other = format!("quay.io/acme/one:v1.2@sha256:{}", "2".repeat(64));
        for text in [
            "quay.io/acme/one:v1.20",
            "quay.io/acme/one:v1.2-rc1",
            "quay.io/acme/one:v1.2.1",
            "mirror.test/quay.io/acme/one:v1.2",
            "xquay.io/acme/one:v1.2",
            "quay.io/acme/one",
            &other,
        ] {
            let object = json!({ "image": text, "args": [format!("--image={text}")] });
            assert_eq!(
                pinned("quay.io/acme/one:v1.2", None, object.clone()),
                object
            );
        }
        // One left alone does not hide the next.
        let object = |last: &str| json!({ "args": [format!("quay.io/acme/one:v1.20,{last}")] });
        assert_eq!(
            pinned(
                "quay.io/acme/one:v1.2",
                None,
                object("quay.io/acme/one:v1.2")
            ),
            object(&format!("quay.io/acme/one:v1.2@{DIGEST}"))
        );
    }

    #[test]
    fn docker_hub_s_images_go_without_their_registry() {
        for (image, short) in [
            ("docker.io/acme/one:v1", "acme/one:v1"),
            ("docker.io/library/one:v1", "one:v1"),
        ] {
            for text in [image, short] {
                let object = |image: &str| json!({ "data": { "one": format!("\"{image}\"") } });
                assert_eq!(
                    pinned(image, None, object(text)),
                    object(&format!("{image}@{DIGEST}"))
                );
            }
        }
    }

    #[test]
    fn a_name_alone_is_an_image_only_in_an_image_field() {
        let object = |image: &str| json!({ "image": image, "name": "docker.io/acme/one" });
        assert_eq!(
            pinned("docker.io/acme/one", None, object("acme/one")),
            object(&format!("docker.io/acme/one@{DIGEST}"))
        );
        // With its digest it is one anywhere.
        let whole = format!("docker.io/acme/one@{DIGEST}");
        assert_eq!(
            pinned(
                "docker.io/acme/one",
                Some("mirror.test/tenir"),
                json!({ "image": whole, "args": [format!("--image={whole}")] })
            ),
            json!({
                "image": format!("mirror.test/tenir/one@{DIGEST}"),
                "args": [format!("--image=mirror.test/tenir/one@{DIGEST}")],
            })
        );
    }

    #[test]
    fn a_cluster_wide_object_gets_no_namespace() {
        for (kind, namespace) in [
            ("ClusterIssuer", None),
            ("ClusterStorageContainer", None),
            ("CustomResourceDefinition", None),
            ("Issuer", Some("acme")),
            ("LLMInferenceServiceConfig", Some("acme")),
        ] {
            let Value::Object(object) = json!({ "kind": kind, "metadata": { "name": "one" } })
            else {
                unreachable!()
            };
            let mut objects = [object];
            default_namespace(&mut objects, "acme");
            assert_eq!(
                objects[0]["metadata"]
                    .get("namespace")
                    .and_then(Value::as_str),
                namespace,
                "{kind}"
            );
        }
    }
}
