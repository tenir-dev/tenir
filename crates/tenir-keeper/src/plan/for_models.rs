// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What models run on, in the plan: cert-manager, KServe, the door in front
//! of models and a Prometheus, and KEDA once a model may have more than one
//! copy.
//!
//! The plan installs only what the cluster lacks. A cert-manager, a KServe or a
//! KEDA that someone else brought is used as it is, and then it is no component
//! of the platform. Where one of the first four can neither be used nor installed,
//! none of the others is installed either, and the plan says why once: half
//! of them serve no model. KEDA holds none of them: without it a model is
//! served and keeps the copies that it has.
//!
//! They leave when no workload needs them. KServe is what deletes a model's
//! objects, so it stays until the last one is gone, and cert-manager stays
//! until Tenir's KServe and Tenir's door in front of models are gone. KEDA stays
//! until nothing in the models' namespaces is left for it to let go. Tenir
//! does not look for certificates that others have from it: the removal says
//! that nothing renews them any more ([`super::removal_words`]).

use std::collections::BTreeMap;

use tenir_cluster::for_models::{Seen, Served, There};
use tenir_packs::Index;
use tenir_packs::needs::{
    self, ARGO_CD, CERT_MANAGER, KEDA, KSERVE, MODEL_DOOR, Needs, PROMETHEUS, TENIR,
};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::model::{ModelVersion, scaling};
use tenir_record::platform::{Parameter, Platform};
use tenir_record::{Name, Snapshot};

use super::{DoorIssuer, Inputs, door_parameters, pin_of};

/// What the cluster has of what models run on, as the keeper read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForModels {
    Read(Box<Seen>),
    /// What was read before, and why the reads fail, for so long now that ops
    /// should know.
    Old(Box<Seen>, String),
    /// Why it could not be read: the keeper has not read it once since it
    /// started.
    Unread(String),
}

impl ForModels {
    fn seen(&self) -> Option<&Seen> {
        match self {
            Self::Read(seen) | Self::Old(seen, _) => Some(seen),
            Self::Unread(_) => None,
        }
    }
}

/// Argo CD's applications for models: the one that applies what models run
/// on, and the one that applies what a model is served with.
pub const APPLICATIONS: [&str; 2] = ["tenir-serving", "tenir-models"];

/// One component that the plan wants: its pack, why, and its parameters.
type Component = (&'static str, &'static str, BTreeMap<String, Parameter>);

/// What the plan does for models.
#[derive(Debug, Default)]
pub(super) struct Planned {
    pub wanted: Vec<Component>,
    /// By pack, what the plan holds instead of installing it, and why.
    pub held: BTreeMap<String, String>,
    pub blocked: Vec<String>,
    /// Why no model may be placed, whatever is installed.
    pub no_model: Option<String>,
}

/// Whether the number of copies of a model of `cluster` follows its callers, or
/// can: one that serves, whose file and share have the GPUs for another number
/// than the least, and whose proof measured by what it would follow them. Only
/// then is there anything for KEDA to do, and the plan wants it.
pub(super) fn more_than_one_copy(record: &Snapshot, cluster: &Name) -> bool {
    let (Some(platform), Some(charter)) =
        (record.platforms.get(cluster), record.charters.get(cluster))
    else {
        return false;
    };
    platform.models.iter().any(|model| {
        let may = |version: &ModelVersion| {
            let may = scaling::may_hold(record, cluster, charter, model, version);
            let copies = scaling::copies(version.gpu.count, may);
            let measured = || scaling::measured(record, cluster, model, version);
            copies.is_some_and(|copies| copies.least < copies.most)
                && measured().and_then(scaling::calls_per_copy).is_some()
        };
        model.scaling.is_some() || model.answering().is_some_and(may)
    })
}

/// Whether a KEDA is there that can scale a model: Tenir's own, which is not
/// under change, or the cluster's.
pub(crate) fn has_keda(platform: &Platform, facts: Option<&ForModels>) -> bool {
    match platform.component(KEDA) {
        Some(own) => own.change.is_none(),
        None => facts
            .and_then(ForModels::seen)
            .is_some_and(|seen| matches!(seen.keda, There::Usable { .. })),
    }
}

/// Whether `pack` is one of those that models run on.
pub(crate) fn is_for_models(pack: &str) -> bool {
    needs::as_if_models_were_served(WorkloadType::Model).contains(&pack)
}

/// Whether `entry`, a changelog entry's id or a branch named after one, is of
/// a change of one of those packs.
pub(crate) fn of_models(entry: &str) -> bool {
    ["install-", "upgrade-", "remove-", super::SETTINGS]
        .iter()
        .filter_map(|verb| entry.strip_prefix(verb))
        .any(|of| {
            needs::as_if_models_were_served(WorkloadType::Model)
                .iter()
                .filter(|pack| is_for_models(pack))
                .any(|pack| of.strip_prefix(pack).is_some_and(|r| r.starts_with('-')))
        })
}

/// What `pack` is called in a sentence.
pub(crate) fn called(pack: &str) -> &str {
    match pack {
        KSERVE => "KServe",
        MODEL_DOOR => "the door in front of models",
        PROMETHEUS => "Tenir's Prometheus",
        KEDA => "KEDA",
        other => other,
    }
}

/// Whether the plan of `cluster` may want what models run on, or take it
/// away: the record has a model, accepted, declared or placed, or the
/// platform has one of those packs. The keeper reads what the cluster has of
/// them only then, so that a platform without models does what it always did.
pub fn may_want_models(record: &Snapshot, cluster: &Name) -> bool {
    record.platforms.get(cluster).is_some_and(|p| {
        !p.models.is_empty() || p.components.iter().any(|c| is_for_models(c.pack.as_str()))
    }) || record
        .workloads
        .values()
        .any(|dir| dir.workload.workload_type == WorkloadType::Model)
}

/// Why `pack`, which Tenir installs or has installed, does not come to the
/// version of this release, the only one that it serves models with: the
/// charter pins another, or ops said no. Nothing for one at that version.
fn refused(
    pack: &str,
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    charter: &Charter,
    inputs: &Inputs,
) -> Option<String> {
    let version = packs.get(pack)?.pin.version();
    let found = record
        .platforms
        .get(cluster)
        .and_then(|p| p.components.iter().find(|c| c.pack.as_str() == pack));
    if found.is_some_and(|c| c.version == version || c.change.is_some()) {
        return None;
    }
    let what = called(pack);
    if let Some(pin) = pin_of(charter, pack, inputs).filter(|pin| pin.version != version) {
        let until = pin
            .until
            .as_ref()
            .map(|until| format!(" until {}", until.as_str()))
            .unwrap_or_default();
        let because = pin
            .reason
            .as_ref()
            .map(|reason| format!(" ({reason})"))
            .unwrap_or_default();
        return Some(format!(
            "the charter pins {what} at {}{until}{because}, and this release of Tenir serves models with {version} alone. Models start once the pin is gone, or names {version}",
            pin.version
        ));
    }
    let verb = if found.is_some() {
        "upgrade"
    } else {
        "install"
    };
    // As `execute::stem` names it: these packs' components have their names.
    let stem = format!("{verb}-{pack}-{}", version.to_lowercase().replace('.', "-"));
    if let Some(id) = crate::execute::declined_as(record, cluster, &stem) {
        return Some(format!(
            "ops declined the {verb} of {what} {version}, as changelog/{cluster}/{id}.yaml holds. Models start once that is taken back, as the list of closed changes says"
        ));
    }
    crate::execute::left(record, cluster, pack, version).then(|| {
        format!(
            "the {verb} of {what} {version} failed, and ops answered leave, so Tenir does not try that version again. Models start with a release of Tenir that brings another one"
        )
    })
}

/// What the cluster has of `pack`, for the plan.
enum Pack {
    /// Tenir installs it, or keeps the one it installed.
    Wanted(Component),
    /// The cluster's own is used.
    Theirs,
    /// Neither, and why.
    Held(String),
}

/// What models need of `needs`, against what `platform` and the cluster
/// have.
pub(super) fn planned(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    charter: &Charter,
    inputs: &Inputs,
    needs: &Needs,
) -> Planned {
    let platform = record.platforms.get(cluster);
    let has =
        |pack: &str| platform.is_some_and(|p| p.components.iter().any(|c| c.pack.as_str() == pack));
    let facts = inputs.for_models.as_ref();
    let mut planned = Planned::default();
    let mut found: Vec<(&'static str, Pack)> = Vec::new();
    for pack in needs::as_if_models_were_served(WorkloadType::Model) {
        if needs.contains(pack) {
            found.push((
                pack,
                one(
                    pack,
                    has(pack),
                    platform,
                    packs,
                    facts,
                    inputs,
                    &mut planned,
                ),
            ));
        }
    }
    if found.is_empty() {
        return planned;
    }
    let mut parameters = reaches_prometheus(platform, facts, needs);
    for (pack, found) in &mut found {
        if let (PROMETHEUS, Pack::Wanted((_, _, its))) = (*pack, found) {
            its.append(&mut parameters);
        }
    }
    let application = no_application(record, cluster, packs, charter, inputs);
    let mut why: Vec<String> = Vec::new();
    // Why KEDA is not installed: it holds nothing but itself.
    let mut no_keda: Option<String> = None;
    // What ops declined stays in the plan, which is where the status finds
    // how to take the decline back.
    let mut asked: Vec<&str> = Vec::new();
    for (pack, found) in &found {
        let reason = match found {
            Pack::Held(why) => Some(why.clone()),
            Pack::Theirs => None,
            Pack::Wanted(_) => refused(pack, record, cluster, packs, charter, inputs),
        };
        if let Some(reason) = reason {
            if matches!(found, Pack::Wanted(_)) && pin_free(pack, packs, charter, inputs) {
                asked.push(pack);
            }
            if *pack == KEDA {
                no_keda = Some(sentences(&[reason]));
            } else if !why.contains(&reason) {
                why.push(reason);
            }
        }
    }
    why.extend(application);
    let holds = !why.is_empty();
    let why = sentences(&why);
    for (pack, found) in found {
        let held = match &no_keda {
            Some(why) if pack == KEDA => Some(why),
            _ => holds.then_some(&why),
        };
        match found {
            Pack::Theirs => {}
            Pack::Wanted(component) if has(pack) || held.is_none() || asked.contains(&pack) => {
                planned.wanted.push(component);
            }
            Pack::Wanted(_) | Pack::Held(_) => {
                let why = held.cloned().unwrap_or_default();
                planned.held.insert(pack.to_owned(), why);
            }
        }
    }
    if let Some(why) = no_keda {
        planned.blocked.push(format!(
            "No model gets more copies or fewer as its load changes, since KEDA does that. {why}."
        ));
    }
    if holds {
        planned.blocked.push(format!(
            "No new model is placed, and nothing more is installed for one. {why}."
        ));
        planned.no_model = Some(why);
    }
    if let Some(ForModels::Old(_, failed)) = facts {
        planned.blocked.push(format!(
            "The keeper cannot read any more what the cluster has of what models run on ({failed}). It goes by its last answer, and removes nothing of it, until it can."
        ));
    }
    planned
}

/// The parameter with which Tenir's Prometheus lets in a KEDA that the cluster
/// has from someone else, while one scales models. It stays as it is while that
/// one is broken or could not be read. Tenir's own needs none: it is let in once
/// it is installed.
fn reaches_prometheus(
    platform: Option<&Platform>,
    facts: Option<&ForModels>,
    needs: &Needs,
) -> BTreeMap<String, Parameter> {
    let component = |pack: &str| {
        let components = platform.map_or(&[][..], |p| p.components.as_slice());
        components.iter().find(|c| c.pack.as_str() == pack)
    };
    if !needs.contains(KEDA) || component(KEDA).is_some() {
        return BTreeMap::new();
    }
    let namespace = match facts.and_then(ForModels::seen).map(|seen| &seen.keda) {
        Some(There::Usable { namespace, .. }) => Some(Parameter::Text(namespace.clone())),
        Some(There::Nothing | There::Tenirs) => None,
        Some(There::Unusable(_)) | None => {
            component(PROMETHEUS).and_then(|c| c.parameters.get(super::KEDA_NAMESPACE).cloned())
        }
    };
    namespace
        .map(|namespace| (super::KEDA_NAMESPACE.to_owned(), namespace))
        .into_iter()
        .collect()
}

/// Whether no pin holds `pack` at another version than this release's.
fn pin_free(pack: &str, packs: &Index, charter: &Charter, inputs: &Inputs) -> bool {
    let version = packs.get(pack).map(|p| p.pin.version());
    pin_of(charter, pack, inputs).is_none_or(|pin| Some(pin.version.as_str()) == version)
}

/// `reasons` as sentences, each with a capital, without the last full stop.
fn sentences(reasons: &[String]) -> String {
    reasons
        .iter()
        .map(|reason| {
            let mut letters = reason.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(". ")
}

fn one(
    pack: &'static str,
    has: bool,
    platform: Option<&Platform>,
    packs: &Index,
    facts: Option<&ForModels>,
    inputs: &Inputs,
    planned: &mut Planned,
) -> Pack {
    let wanted = |parameters: BTreeMap<String, Parameter>| {
        Pack::Wanted((
            pack,
            match pack {
                CERT_MANAGER => {
                    "KServe's webhook and the door in front of models take their certificates from it."
                }
                KSERVE => "Models are served by KServe.",
                MODEL_DOOR => "Models are called through this door.",
                KEDA => {
                    "A model may have more than one copy, and KEDA sets how many it has by its load."
                }
                _ => {
                    "Tenir judges a model by its numbers, and the charter names no Prometheus of the cluster."
                }
            },
            parameters,
        ))
    };
    // A namespace of one of these goes with everything in it when Tenir
    // removes the pack. One that the cluster's own is in is not Tenir's to
    // take: that one is used.
    let theirs = |seen: &Seen| match pack {
        KSERVE => matches!(seen.kserve, There::Usable { .. } | There::Unusable(_)),
        KEDA => matches!(seen.keda, There::Usable { .. } | There::Unusable(_)),
        _ => false,
    };
    if !has
        && let Some(ForModels::Read(seen) | ForModels::Old(seen, _)) = facts
        && !theirs(seen)
        && let Some(namespace) = has_its_namespace(pack, seen)
    {
        return Pack::Held(taken_namespace(pack, namespace));
    }
    if pack == MODEL_DOOR {
        let found = platform.and_then(|p| p.components.iter().find(|c| c.pack.as_str() == pack));
        return match door_parameters(packs, MODEL_DOOR, found, &inputs.issuer, None) {
            DoorIssuer::Set(parameters) | DoorIssuer::Kept(parameters, None) => wanted(parameters),
            DoorIssuer::Kept(parameters, Some(why)) => {
                planned.blocked.push(format!(
                    "The door in front of models keeps the issuer it trusts: {why}"
                ));
                wanted(parameters)
            }
            DoorIssuer::Held(why) => Pack::Held(why),
        };
    }
    if has {
        return wanted(BTreeMap::new());
    }
    let unread = |why: &str| {
        Pack::Held(format!(
            "the keeper could not read what the cluster already has of what models run on ({why}), and Tenir installs nothing over what is there. The keeper reads it again at each tick"
        ))
    };
    let seen = match facts {
        Some(ForModels::Read(seen) | ForModels::Old(seen, _)) => seen,
        Some(ForModels::Unread(why)) => return unread(why),
        None => return unread("it has not read it yet"),
    };
    let (there, what) = match pack {
        CERT_MANAGER => (&seen.cert_manager, "cert-manager"),
        KSERVE => (&seen.kserve, "KServe"),
        KEDA => (&seen.keda, "KEDA"),
        _ => {
            return match seen.default_storage_class {
                Some(_) => wanted(BTreeMap::new()),
                None => Pack::Held(NO_STORAGE_CLASS.to_owned()),
            };
        }
    };
    match there {
        There::Nothing if pack == KSERVE && !seen.router_kinds.is_empty() => {
            wanted(BTreeMap::from([(
                CRDS_IN_CLUSTER.to_owned(),
                Parameter::Text(seen.router_kinds.join(",")),
            )]))
        }
        There::Nothing => wanted(BTreeMap::new()),
        There::Usable { .. } => Pack::Theirs,
        There::Unusable(why) => Pack::Held(why.clone()),
        There::Tenirs => Pack::Held(format!(
            "Tenir's own {what}, which the record no longer has, is still on the cluster. Argo CD deletes it, and Tenir goes on once it is gone"
        )),
    }
}

/// The namespace that `pack` brings, and that goes with it.
fn namespace_of(pack: &str) -> Option<&'static str> {
    match pack {
        KSERVE => Some("kserve"),
        MODEL_DOOR => Some("tenir-models"),
        PROMETHEUS => Some("tenir-prometheus"),
        KEDA => Some("keda"),
        _ => None,
    }
}

/// Why `pack` is not installed into `namespace`, which someone else made.
pub fn taken_namespace(pack: &str, namespace: &str) -> String {
    format!(
        "the cluster has a namespace {namespace} that Tenir did not make, and a removal of {} would delete everything in it. Tenir installs nothing there: delete the namespace once nobody needs what is in it",
        called(pack)
    )
}

/// Whether the cluster has the namespace that `pack` brings from someone
/// else, and which.
pub(crate) fn has_its_namespace(pack: &str, seen: &Seen) -> Option<&'static str> {
    namespace_of(pack).filter(|namespace| seen.namespaces.iter().any(|n| n == namespace))
}

/// The `kserve` pack's parameter for the kinds that the cluster had.
const CRDS_IN_CLUSTER: &str = "crdsInCluster";

/// Why Tenir's Prometheus cannot be installed, and what ops can do.
pub const NO_STORAGE_CLASS: &str = "the cluster has no default StorageClass, and Tenir's Prometheus keeps its numbers on a volume of that class. Mark one as the default, or name a Prometheus of the cluster in the charter, as mustReuse.prometheus";

/// Why Argo CD cannot apply what models need: the cluster's own Argo CD,
/// which Tenir does not change, lacks an application or does not let the
/// keeper pin one, or Tenir's waits at another release, whose projects and
/// applications are not those of this one.
fn no_application(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    charter: &Charter,
    inputs: &Inputs,
) -> Option<String> {
    let own = record
        .platforms
        .get(cluster)
        .and_then(|p| p.components.iter().find(|c| c.pack.as_str() == ARGO_CD));
    let Some(own) = own else {
        let reused = inputs.gitops_present || charter.must_reuse.gitops.is_some();
        let seen = inputs.for_models.as_ref().and_then(ForModels::seen)?;
        if !reused {
            return None;
        }
        let (names, what) = match (seen.no_application.as_slice(), seen.unpinned.as_slice()) {
            ([], []) => return None,
            ([], names) => (names, "Tenir may not pin Argo CD's"),
            (names, _) => (names, "Argo CD has no"),
        };
        let (applications, those) = match names {
            [_] => ("application", "the project, the application"),
            _ => ("applications", "the projects, the applications"),
        };
        return Some(format!(
            "{what} {applications} {}, so no model can be placed. Run `tenir install --cluster {cluster} --repository {} --gitops argo-cd --charter charter/{cluster}.yaml` and apply {those} and the Role tenir-keeper-pin that it prints{}",
            names.join(" and "),
            inputs.record_repository,
            until_then(record, cluster)
        ));
    };
    let version = packs.get(ARGO_CD)?.pin.version();
    if own.version == version {
        return None;
    }
    let pinned = pin_of(charter, ARGO_CD, inputs)
        .map(|_| ", where the charter's pin holds it")
        .unwrap_or_default();
    Some(format!(
        "Argo CD waits at {}{pinned}, and only {version} brings the projects and the applications {} as this release needs them. Argo CD's upgrade comes first",
        own.version,
        APPLICATIONS.join(" and ")
    ))
}

/// What the models that are placed miss meanwhile.
fn until_then(record: &Snapshot, cluster: &Name) -> &'static str {
    let placed = record
        .platforms
        .get(cluster)
        .is_some_and(|p| !p.models.is_empty());
    if placed {
        ". Until then, no change of the models that are placed reaches the cluster"
    } else {
        ""
    }
}

/// Whether the record itself has `application` among what Argo CD applies.
pub(crate) fn brings_application(record: &Snapshot, cluster: &Name, application: &str) -> bool {
    let prefix = format!("platform/{cluster}/system/{ARGO_CD}/");
    let name = format!("name: {application}");
    record
        .files
        .iter()
        .filter(|(path, _)| path.starts_with(&prefix))
        .any(|(_, bytes)| {
            let text = String::from_utf8_lossy(bytes);
            text.split("\n---")
                .filter(|object| object.lines().any(|line| line == "kind: Application"))
                .any(|object| object.lines().any(|line| line.trim() == name))
        })
}

/// Why `pack`, which no workload needs any more, does not leave yet.
/// `None` when it goes now. The outer `Some` without words is what waits for
/// another removal of the same plan, which says enough.
pub(super) fn stays(pack: &str, platform: &Platform, inputs: &Inputs) -> Option<Option<String>> {
    let has = |pack: &str| platform.components.iter().any(|c| c.pack.as_str() == pack);
    let (what, only_tenirs) = match pack {
        CERT_MANAGER => return (has(KSERVE) || has(MODEL_DOOR)).then_some(None),
        KSERVE => ("KServe", false),
        // Someone else's models do not go through Tenir's door.
        MODEL_DOOR => ("the door in front of models", true),
        // Tenir's watches the models' namespaces alone, and holds no other
        // ScaledObject.
        KEDA => ("KEDA", true),
        _ => return None,
    };
    let last = if pack == KEDA {
        "ScaledObject of a model"
    } else {
        "model"
    };
    let unread = |why: &str| {
        Some(Some(format!(
            "The removal of {what} waits: the keeper could not read whether a {last} is still on the cluster ({why}), and it reads it again at each tick"
        )))
    };
    let models = match &inputs.for_models {
        Some(ForModels::Read(seen) | ForModels::Old(seen, _)) => match if pack == KEDA {
            &seen.scaled
        } else {
            &seen.served
        } {
            Served::Read(models) => models,
            Served::Unread(why) => return unread(why),
        },
        Some(ForModels::Unread(why)) => return unread(why),
        None => return unread("it has not read it yet"),
    };
    let (tenirs, others): (Vec<&String>, Vec<&String>) = models
        .iter()
        .partition(|name| name.starts_with(&format!("{TENIR}-models-")));
    let mut said = Vec::new();
    if !tenirs.is_empty() {
        said.push(format!(
            "until Argo CD has deleted the last {last}, and {} {} still there",
            listed(&tenirs),
            if tenirs.len() == 1 { "is" } else { "are" }
        ));
    }
    if !only_tenirs && !others.is_empty() {
        said.push(format!(
            "until {}, which {} not Tenir's, {} gone too: without KServe's controller nobody can delete {}. Whoever made {} deletes {}",
            listed(&others),
            if others.len() == 1 { "is" } else { "are" },
            if others.len() == 1 { "is" } else { "are" },
            if others.len() == 1 { "it" } else { "them" },
            if others.len() == 1 { "it" } else { "them" },
            if others.len() == 1 { "it" } else { "them" },
        ));
    }
    (!said.is_empty()).then(|| {
        Some(format!(
            "The removal of {what} waits {}",
            said.join(", and ")
        ))
    })
}

/// The first few names, and how many more there are.
fn listed(names: &[&String]) -> String {
    const MOST: usize = 3;
    let mut shown: Vec<String> = names.iter().take(MOST).map(ToString::to_string).collect();
    if names.len() > MOST {
        shown.push(format!("{} more", names.len() - MOST));
    }
    crate::build::and_list(&shown)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::plan::{Issuer, KEDA_NAMESPACE};

    fn lab() -> Name {
        Name::new("lab").unwrap()
    }

    /// A record with one accepted model, on a platform with nothing on it.
    fn accepted() -> Snapshot {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-accepted");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
            .workloads
            .retain(|_, dir| dir.workload.workload_type == WorkloadType::Model);
        record
    }

    fn seen(keda: There) -> Seen {
        Seen {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            keda,
            router_kinds: Vec::new(),
            default_storage_class: Some("standard".into()),
            no_application: Vec::new(),
            unpinned: Vec::new(),
            namespaces: Vec::new(),
            served: Served::default(),
            scaled: Served::default(),
        }
    }

    fn usable() -> There {
        There::Usable {
            version: "2.17.2".into(),
            namespace: "scaling".into(),
        }
    }

    /// The plan of models of which one may have more than one copy.
    fn scaling(record: &Snapshot, facts: ForModels) -> Planned {
        let inputs = Inputs {
            keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
            keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
            record_repository: "https://github.com/acme/record.git".into(),
            default_storage_class: Some("standard".into()),
            gitops_present: false,
            today: None,
            also: Vec::new(),
            registry_endpoints: Vec::new(),
            registry_read: false,
            issuer: Issuer::default(),
            for_models: Some(facts),
        };
        let needs = Needs::by(needs::as_if_models_were_served, [WorkloadType::Model]);
        let packs = Index::builtin().unwrap();
        let charter = &record.charters[&lab()];
        planned(record, &lab(), &packs, charter, &inputs, &needs)
    }

    fn wanted(planned: &Planned) -> Vec<&str> {
        planned.wanted.iter().map(|(pack, _, _)| *pack).collect()
    }

    fn lets_in(planned: &Planned) -> Option<&Parameter> {
        let (_, _, parameters) = planned
            .wanted
            .iter()
            .find(|(pack, _, _)| *pack == PROMETHEUS)
            .expect("Tenir's Prometheus");
        parameters.get(KEDA_NAMESPACE)
    }

    const FOUR: [&str; 4] = [CERT_MANAGER, KSERVE, MODEL_DOOR, PROMETHEUS];

    /// A model that is accepted runs nothing yet. One that serves needs KEDA once
    /// its proof measured what one copy holds, or while its entry has a number
    /// for it, and never for the number of its copies alone.
    #[test]
    fn a_number_of_copies_alone_needs_no_keda() {
        let mut record = accepted();
        assert!(!more_than_one_copy(&record, &lab()));
        let model = serde_json::json!({
            "team": "growth", "name": "answers", "servedName": "answers",
            "volumeSize": "192Gi", "callers": ["pod:helpdesk/portal"],
            "classes": [{
                "name": "chat", "slo": { "ttft": "1s", "tpot": "50ms", "goodput": "99%" },
            }],
            "versions": [{
                "id": "5e4673b0",
                "source": "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                "gpu": { "type": "nvidia-h100-80gb", "count": 1 },
                "maxModelLen": 131072, "router": "blind", "replicas": 4, "weight": 100,
                "phase": "serving",
            }],
        });
        let platform = record.platforms.get_mut(&lab()).unwrap();
        platform.models = vec![serde_json::from_value(model).unwrap()];
        assert!(!more_than_one_copy(&record, &lab()));
        let platform = record.platforms.get_mut(&lab()).unwrap();
        platform.models[0].scaling = Some(tenir_record::model::Scaling {
            least: 2,
            calls_per_copy: 32,
        });
        assert!(more_than_one_copy(&record, &lab()));
    }

    #[test]
    fn a_model_that_may_have_more_copies_brings_keda_after_the_rest() {
        let planned = scaling(&accepted(), ForModels::Read(Box::new(seen(There::Nothing))));
        assert_eq!(wanted(&planned), [&FOUR[..], &[KEDA]].concat());
        // Tenir's own is let in by its install, and needs no parameter.
        assert_eq!(lets_in(&planned), None);
        assert!(planned.held.is_empty() && planned.blocked.is_empty());
    }

    #[test]
    fn the_cluster_s_keda_is_used_and_let_in() {
        let mut there = seen(usable());
        // Its own namespace may be the one that Tenir's would take.
        there.namespaces = vec!["keda".into()];
        let planned = scaling(&accepted(), ForModels::Read(Box::new(there)));
        assert_eq!(wanted(&planned), FOUR);
        assert_eq!(lets_in(&planned), Some(&Parameter::Text("scaling".into())));
        assert!(planned.held.is_empty() && planned.blocked.is_empty());
    }

    /// While it is broken or could not be read it stays let in, and one that is
    /// gone does not.
    #[test]
    fn a_keda_that_is_let_in_stays_so_until_it_is_gone() {
        let mut record = accepted();
        let version = Index::builtin().unwrap();
        let version = version.get(PROMETHEUS).unwrap().pin.version();
        let prometheus = serde_json::json!({
            "name": PROMETHEUS, "pack": PROMETHEUS, "version": version,
            "reason": "Models need it.", "parameters": { KEDA_NAMESPACE: "scaling" },
        });
        let platform = record.platforms.get_mut(&lab()).unwrap();
        platform.components = vec![serde_json::from_value(prometheus).unwrap()];
        let scaling_ns = Parameter::Text("scaling".into());
        for (facts, expected) in [
            (
                ForModels::Read(Box::new(seen(There::Unusable("it is down".into())))),
                Some(&scaling_ns),
            ),
            (ForModels::Unread("503".into()), Some(&scaling_ns)),
            (ForModels::Read(Box::new(seen(There::Nothing))), None),
        ] {
            assert_eq!(lets_in(&scaling(&record, facts)), expected);
        }
    }

    /// Without KEDA a model is served and keeps its copies: it holds nothing
    /// else, and says why it is not there.
    #[test]
    fn a_keda_that_cannot_come_holds_itself_alone() {
        let mut taken = seen(There::Nothing);
        taken.namespaces = vec!["keda".into()];
        for (seen, why) in [
            (
                seen(There::Unusable("another answers for it".into())),
                "Another answers for it",
            ),
            (
                taken,
                "The cluster has a namespace keda that Tenir did not make",
            ),
            (
                seen(There::Tenirs),
                "Tenir's own KEDA, which the record no longer has",
            ),
        ] {
            let planned = scaling(&accepted(), ForModels::Read(Box::new(seen)));
            assert_eq!(wanted(&planned), FOUR);
            assert_eq!(planned.held.keys().collect::<Vec<_>>(), [KEDA]);
            assert!(planned.held[KEDA].starts_with(why), "{:#?}", planned.held);
            assert_eq!(planned.no_model, None);
            let [line] = planned.blocked.as_slice() else {
                panic!("{:#?}", planned.blocked);
            };
            assert!(
                line.starts_with("No model gets more copies or fewer as its load changes")
                    && line.contains(why),
                "{line}"
            );
        }
        // Where the others are held, nothing of it comes either.
        let mut broken = seen(There::Nothing);
        broken.kserve = There::Unusable("the cluster's KServe is too old".into());
        let planned = scaling(&accepted(), ForModels::Read(Box::new(broken)));
        assert!(wanted(&planned).is_empty());
        assert_eq!(planned.held.len(), 5);
    }
}
