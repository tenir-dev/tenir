// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What models run on, in the plan: cert-manager, KServe, the door in front
//! of models and a Prometheus.
//!
//! The plan installs only what the cluster lacks. A cert-manager or a KServe
//! that someone else brought is used as it is, and then it is no component
//! of the platform. Where one of the four can neither be used nor installed,
//! none of the others is installed either, and the plan says why once: half
//! of them serve no model.
//!
//! They leave when no workload needs them. KServe is what deletes a model's
//! objects, so it stays until the last one is gone, and cert-manager stays
//! until Tenir's KServe and Tenir's door in front of models are gone. Tenir
//! does not look for certificates that others have from it: the removal says
//! that nothing renews them any more ([`super::removal_words`]).

use std::collections::BTreeMap;

use tenir_cluster::for_models::{Seen, Served, There};
use tenir_packs::Index;
use tenir_packs::needs::{
    self, ARGO_CD, CERT_MANAGER, KSERVE, MODEL_DOOR, Needs, PROMETHEUS, TENIR,
};
use tenir_record::charter::{Charter, WorkloadType};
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
    let application = no_application(record, cluster, packs, charter, inputs);
    let mut why: Vec<String> = Vec::new();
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
            if !why.contains(&reason) {
                why.push(reason);
            }
        }
    }
    why.extend(application);
    let holds = !why.is_empty();
    let why = sentences(&why);
    for (pack, found) in found {
        match found {
            Pack::Wanted(component) if has(pack) || !holds || asked.contains(&pack) => {
                planned.wanted.push(component);
            }
            Pack::Theirs => {}
            Pack::Wanted(_) | Pack::Held(_) => {
                planned.held.insert(pack.to_owned(), why.clone());
            }
        }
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
                _ => {
                    "Tenir judges a model by its numbers, and the charter names no Prometheus of the cluster."
                }
            },
            parameters,
        ))
    };
    // A namespace of one of these goes with everything in it when Tenir
    // removes the pack.
    if !has
        && let Some(ForModels::Read(seen) | ForModels::Old(seen, _)) = facts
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
        _ => return None,
    };
    let unread = |why: &str| {
        Some(Some(format!(
            "The removal of {what} waits: the keeper could not read whether a model is still on the cluster ({why}), and it reads it again at each tick"
        )))
    };
    let models = match &inputs.for_models {
        Some(ForModels::Read(seen) | ForModels::Old(seen, _)) => match &seen.served {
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
            "until Argo CD has deleted the last model, and {} {} still there",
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
