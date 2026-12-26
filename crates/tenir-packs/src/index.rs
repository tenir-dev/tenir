// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs a Tenir release carries, by name.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use tenir_charter::PackIndex;
use tenir_record::from_yaml;
use tenir_record::name::Name;
use tenir_record::parse::FieldError;
use tenir_record::platform::Phase;
use tenir_record::{ChangeClass, UndoKind};

use crate::model::{Pack, Step};
use crate::render::yaml::{self, Object};

/// Every file under `packs/` in this build, by its path below `packs/`.
const BUILTIN: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/packs.rs"));

/// What is wrong with one pack file, or with how the packs fit together.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{file}: {}", errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
pub struct IndexError {
    pub file: String,
    pub errors: Vec<FieldError>,
}

#[derive(Debug, Clone)]
pub struct Index {
    packs: BTreeMap<Name, Pack>,
    /// The other files of each pack, by pack and path below its directory.
    files: BTreeMap<(Name, String), Arc<PackFile>>,
}

/// One of a pack's files.
#[derive(Debug)]
struct PackFile {
    text: String,
    /// The objects of an upstream manifest, once they were asked for. The
    /// manifests are megabytes, and each render needs them all.
    objects: OnceLock<Result<Vec<Object>, String>>,
}

impl PartialEq for PackFile {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Index {
    /// The packs that ship inside this build.
    pub fn builtin() -> Result<Self, Vec<IndexError>> {
        Self::from_files(
            BUILTIN
                .iter()
                .map(|(path, text)| ((*path).to_owned(), (*text).to_owned())),
        )
    }

    /// The packs that ship inside this build, with some of their files
    /// replaced or added, as `(path below packs/, text)` pairs.
    pub fn builtin_with(
        files: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, Vec<IndexError>> {
        let mut all: BTreeMap<String, String> = BUILTIN
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect();
        all.extend(files);
        Self::from_files(all)
    }

    /// Every pack under `dir`, as `<dir>/<name>/pack.yaml` and its other files.
    pub fn load(dir: &Path) -> Result<Self, Vec<IndexError>> {
        let mut files = Vec::new();
        read_tree(dir, dir, &mut files).map_err(|(file, e)| {
            vec![IndexError {
                file,
                errors: vec![FieldError::new("", e.to_string())],
            }]
        })?;
        Self::from_files(files)
    }

    /// Packs from `(path below packs/, text)` pairs, such as
    /// `("ax/pack.yaml", …)` and `("ax/templates/server.yaml", …)`. A pack
    /// is its `pack.yaml`, `templates/` and `upstream/`; other files, and
    /// files beside the packs' directories, are not part of it.
    pub fn from_files(
        files: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, Vec<IndexError>> {
        let mut errors = Vec::new();
        let mut manifests = Vec::new();
        let mut others = Vec::new();
        for (path, text) in files {
            match path.split_once('/') {
                Some((dir, "pack.yaml")) => manifests.push((dir.to_owned(), text)),
                Some((dir, file))
                    if file.starts_with("templates/") || file.starts_with("upstream/") =>
                {
                    others.push((dir.to_owned(), file.to_owned(), text));
                }
                _ => {}
            }
        }
        let mut packs = BTreeMap::new();
        for (dir, text) in manifests {
            let file = format!("packs/{dir}/pack.yaml");
            match from_yaml::<Pack>(&text) {
                Err(found) => errors.push(IndexError {
                    file,
                    errors: found,
                }),
                Ok(pack) if pack.name.as_str() != dir => errors.push(IndexError {
                    file,
                    errors: vec![FieldError::new(
                        "name",
                        format!("{} differs from its directory, {dir}", pack.name),
                    )],
                }),
                Ok(pack) => {
                    packs.insert(pack.name.clone(), pack);
                }
            }
        }
        for pack in packs.values() {
            let unknown: Vec<FieldError> = pack
                .pin
                .needs
                .keys()
                .filter(|needed| !packs.contains_key(*needed))
                .map(|needed| {
                    FieldError::new(
                        format!("pin.needs.{needed}"),
                        "names no pack in this release",
                    )
                })
                .collect();
            if !unknown.is_empty() {
                errors.push(IndexError {
                    file: format!("packs/{}/pack.yaml", pack.name),
                    errors: unknown,
                });
            }
        }
        let mut files = BTreeMap::new();
        for (dir, file, text) in others {
            match packs.keys().find(|name| name.as_str() == dir) {
                Some(name) => {
                    let file_of_pack = PackFile {
                        text,
                        objects: OnceLock::new(),
                    };
                    files.insert((name.clone(), file), Arc::new(file_of_pack));
                }
                None => errors.push(IndexError {
                    file: format!("packs/{dir}/{file}"),
                    errors: vec![FieldError::new("", "its directory has no pack.yaml")],
                }),
            }
        }
        if errors.is_empty() {
            Ok(Self { packs, files })
        } else {
            Err(errors)
        }
    }

    pub fn get(&self, name: &str) -> Option<&Pack> {
        self.packs
            .iter()
            .find(|(n, _)| n.as_str() == name)
            .map(|(_, pack)| pack)
    }

    /// One of a pack's files, by its path below the pack's directory.
    pub fn file(&self, pack: &str, path: &str) -> Option<&str> {
        self.pack_file(pack, path).map(|file| file.text.as_str())
    }

    /// The objects of one of a pack's upstream manifests, which no template
    /// makes: they are read once, for every copy of this index.
    pub(crate) fn upstream(&self, pack: &str, path: &str) -> Option<&Result<Vec<Object>, String>> {
        let file = self.pack_file(pack, path)?;
        Some(file.objects.get_or_init(|| yaml::documents(&file.text)))
    }

    fn pack_file(&self, pack: &str, path: &str) -> Option<&PackFile> {
        self.files
            .iter()
            .find(|((name, file), _)| name.as_str() == pack && file == path)
            .map(|(_, file)| file.as_ref())
    }

    /// These packs but the ones named.
    pub fn without(&self, names: &[&str]) -> Self {
        let kept = |name: &Name| !names.contains(&name.as_str());
        Self {
            packs: self
                .packs
                .iter()
                .filter(|(name, _)| kept(name))
                .map(|(name, pack)| (name.clone(), pack.clone()))
                .collect(),
            files: self
                .files
                .iter()
                .filter(|((name, _), _)| kept(name))
                .map(|(file, text)| (file.clone(), text.clone()))
                .collect(),
        }
    }

    /// Every pack, by name.
    pub fn packs(&self) -> impl Iterator<Item = &Pack> {
        self.packs.values()
    }
}

/// The pack of the workers that the runs run on.
pub const WORKER_POOL: &str = "worker-pool";

/// A pack this release does not carry: ops decide, and nothing undoes it.
const UNKNOWN: (ChangeClass, UndoKind) = (ChangeClass::PlatformUpgrade, UndoKind::None);

impl PackIndex for Index {
    fn movement(&self, pack: &str, from: &str, to: &str) -> (ChangeClass, UndoKind) {
        self.get(pack).map_or(UNKNOWN, |p| {
            let rule = p.moves.of(from, to);
            (rule.class, rule.undo)
        })
    }

    fn install_undo(&self, pack: &str) -> UndoKind {
        self.get(pack).map_or(UNKNOWN.1, |p| {
            strictest(&p.steps.install).unwrap_or(UndoKind::Revert)
        })
    }

    fn removal_undo(&self, pack: &str) -> UndoKind {
        self.get(pack).map_or(UNKNOWN.1, |p| {
            strictest(&p.steps.remove).unwrap_or(UndoKind::None)
        })
    }

    fn step(&self, pack: &str, phase: Phase, step: &str) -> (ChangeClass, UndoKind) {
        self.get(pack).map_or(UNKNOWN, |p| {
            let steps = match phase {
                Phase::Install => &p.steps.install,
                Phase::Upgrade => &p.steps.upgrade,
                Phase::Remove => &p.steps.remove,
            };
            steps
                .iter()
                .find(|s| s.id.as_str() == step)
                .map_or(UNKNOWN, |s| (s.class, s.undo))
        })
    }

    fn steps(&self, pack: &str, phase: Phase) -> Vec<Name> {
        self.get(pack).map_or_else(Vec::new, |p| {
            let steps = match phase {
                Phase::Install => &p.steps.install,
                Phase::Upgrade => &p.steps.upgrade,
                Phase::Remove => &p.steps.remove,
            };
            steps.iter().map(|s| s.id.clone()).collect()
        })
    }

    fn settings_step(&self, pack: &str) -> Option<Name> {
        // The pool's workers run the tasks: a change of its settings that
        // restarts or removes them pauses the schedules first, as its
        // upgrade does (tenir-keeper's `plan::restarts`).
        (pack == WORKER_POOL)
            .then(|| self.get(pack))
            .flatten()
            .and_then(|p| p.steps.upgrade.first())
            .map(|s| s.id.clone())
    }

    fn reconfiguration(&self, pack: &str, parameter: &str) -> (ChangeClass, UndoKind) {
        self.get(pack).map_or(UNKNOWN, |p| {
            p.parameters
                .iter()
                .find(|x| x.name == parameter)
                .and_then(|x| x.change)
                .map_or(UNKNOWN, |c| (c.class, c.undo))
        })
    }
}

/// The hardest undo among the steps.
fn strictest(steps: &[Step]) -> Option<UndoKind> {
    steps.iter().map(|s| s.undo).max()
}

/// Every file below `dir`, by its path below `root` with `/` between parts.
fn read_tree(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(String, String)>,
) -> Result<(), (String, std::io::Error)> {
    let failed = |path: &Path| {
        let path = path.display().to_string();
        move |e| (path, e)
    };
    for entry in std::fs::read_dir(dir).map_err(failed(dir))? {
        let path = entry.map_err(failed(dir))?.path();
        if path.is_dir() {
            read_tree(root, &path, files)?;
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(failed(&path))?;
        let relative = path
            .strip_prefix(root)
            .expect("walked paths are under the root");
        let parts: Vec<String> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        files.push((parts.join("/"), text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(name: &str, needs: &str) -> (String, String) {
        (
            format!("{name}/pack.yaml"),
            format!("kind: Pack\nname: {name}\npin: {{ release: v1, needs: {{ {needs} }} }}\n"),
        )
    }

    #[test]
    fn the_packs_class_moves_installs_removals_and_parameters() {
        let index = Index::builtin().expect("builtin");
        assert_eq!(
            index.movement("agent-substrate", "v1.0.0", "v1.0.1"),
            (ChangeClass::PlatformPatch, UndoKind::Revert)
        );
        assert_eq!(
            index.movement("agent-substrate", "v1.0.3", "v1.1.0"),
            (ChangeClass::PlatformUpgrade, UndoKind::Restore)
        );
        assert_eq!(
            index.movement("ax", "68877621f9e2", "1a2b3c4d5e6f"),
            (ChangeClass::PlatformUpgrade, UndoKind::Restore),
            "a new AX may migrate its schema: a restore of the backup takes it back"
        );
        assert_eq!(
            index.movement("argo-cd", "v3.2.1", "v3.2.1-rc.1"),
            (ChangeClass::PlatformUpgrade, UndoKind::Restore)
        );
        assert_eq!(index.install_undo("ax"), UndoKind::Revert);
        assert_eq!(index.removal_undo("ax"), UndoKind::None);
        // The image AX's Jobs run decides what the cluster runs: ops are asked.
        assert_eq!(
            index.reconfiguration("ax", "tenirImage"),
            (ChangeClass::PlatformUpgrade, UndoKind::Revert)
        );
        assert_eq!(
            index.reconfiguration("agent-substrate", "rolloutTimeout"),
            (ChangeClass::PlatformPatch, UndoKind::Revert)
        );
    }

    #[test]
    fn a_pack_this_release_does_not_carry_goes_to_ops() {
        let index = Index::builtin().expect("builtin");
        assert_eq!(index.movement("kagent", "v1.0.0", "v1.0.1"), UNKNOWN);
        assert_eq!(index.install_undo("kagent"), UndoKind::None);
        assert_eq!(index.removal_undo("kagent"), UndoKind::None);
        assert_eq!(index.reconfiguration("kagent", "x"), UNKNOWN);
    }

    #[test]
    fn the_builtin_packs_load() {
        let index = Index::builtin().expect("the packs in packs/ are valid");
        let names: Vec<&str> = index.packs().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "agent-substrate",
                "argo-cd",
                "ax",
                "cert-manager",
                "door",
                "keda",
                "kserve",
                "model-door",
                "prometheus",
                "tenir",
                "worker-pool"
            ]
        );
        let ax = index.get("ax").expect("ax");
        let commit = ax.pin.version();
        assert!(
            commit.len() == 12 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "AX is pinned by a 12-digit commit, not {commit}"
        );
        assert!(ax.requires.iter().all(|r| !r.source.is_empty()));
    }

    #[test]
    fn an_index_without_some_packs_keeps_the_others_whole() {
        let index = Index::builtin().expect("builtin");
        let models = crate::needs::only_for_models(&index);
        let rest = index.without(&models);
        for name in &models {
            assert!(index.get(name).is_some(), "{name} is a pack");
            assert!(rest.get(name).is_none(), "{name} is left out");
        }
        assert_eq!(rest.packs.len() + models.len(), index.packs.len());
        assert_eq!(
            rest.file("argo-cd", "upstream/install.yaml"),
            index.file("argo-cd", "upstream/install.yaml")
        );
        assert_eq!(rest.file("kserve", "upstream/controller.yaml"), None);
        // None of the others needs one of these.
        for pack in rest.packs() {
            assert!(
                pack.pin
                    .needs
                    .keys()
                    .all(|n| rest.get(n.as_str()).is_some()),
                "{}",
                pack.name
            );
        }
    }

    #[test]
    fn the_build_carries_every_file_in_the_directory() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        let on_disk = Index::load(&dir).expect("packs/ loads");
        let builtin = Index::builtin().expect("builtin");
        let names = |index: &Index| {
            index
                .packs()
                .map(|p| p.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&on_disk), names(&builtin));
        assert_eq!(on_disk.files, builtin.files);
    }

    #[test]
    fn the_tenir_pack_is_this_release() {
        let index = Index::builtin().expect("builtin");
        let tenir = index.get("tenir").expect("the tenir pack");
        assert_eq!(
            tenir.pin.version(),
            format!("v{}", env!("CARGO_PKG_VERSION")),
            "move packs/tenir/pack.yaml's pin with the workspace version"
        );
    }

    #[test]
    fn a_pack_keeps_its_other_files() {
        let index = Index::from_files([
            pack("ax", ""),
            (
                "ax/templates/server.yaml".to_owned(),
                "kind: Service\n".to_owned(),
            ),
            ("README.md".to_owned(), "not a pack".to_owned()),
        ])
        .expect("valid");
        assert_eq!(
            index.file("ax", "templates/server.yaml"),
            Some("kind: Service\n")
        );
        assert_eq!(index.file("ax", "templates/other.yaml"), None);
        let errors = Index::from_files([("kagent/templates/x.yaml".to_owned(), String::new())])
            .expect_err("no pack.yaml");
        assert_eq!(
            errors[0].to_string(),
            "packs/kagent/templates/x.yaml: its directory has no pack.yaml"
        );
    }

    #[test]
    fn a_pack_needs_packs_of_the_same_release() {
        let errors =
            Index::from_files([pack("ax", "agent-substrate: v1.0.x")]).expect_err("unknown pack");
        assert_eq!(
            errors[0].to_string(),
            "packs/ax/pack.yaml: pin.needs.agent-substrate: names no pack in this release"
        );
        assert!(
            Index::from_files([
                pack("ax", "agent-substrate: v1.0.x"),
                pack("agent-substrate", "")
            ])
            .is_ok()
        );
    }

    #[test]
    fn the_name_matches_the_directory() {
        let errors = Index::from_files([("argo/pack.yaml".to_owned(), pack("ax", "").1)])
            .expect_err("mismatch");
        assert_eq!(
            errors[0].to_string(),
            "packs/argo/pack.yaml: name: ax differs from its directory, argo"
        );
    }

    #[test]
    fn an_invalid_file_names_itself() {
        let errors = Index::from_files([(
            "ax/pack.yaml".to_owned(),
            "kind: Pack\nname: ax\n".to_owned(),
        )])
        .expect_err("no pin");
        assert!(
            errors[0].to_string().starts_with("packs/ax/pack.yaml: "),
            "{}",
            errors[0]
        );
    }
}
